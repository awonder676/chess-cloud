use crate::categories::{CategoryFilter, CategoryFlags};
use crate::format::{
    shard_for_hash, DbMeta, DirEntry, GameRecord, Posting, DIR_ENTRY_SIZE, GAME_RECORD_SIZE,
    NUM_SHARDS, POSTING_SIZE, RESULT_BLACK_WIN, RESULT_DRAW, RESULT_WHITE_WIN, STRING_IDX_SIZE,
};
use anyhow::{anyhow, Context, Result};
use gigachess::database::moves2_to_san_movetext;
use gigachess::fen::parse_fen;
use gigachess::san::move_to_san;
use gigachess::Move;
use memmap2::Mmap;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const START_FEN: &str = "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1";

/// Zero-allocation ASCII case-insensitive substring match (`needle_lower` must be lowercase ASCII).
#[inline]
fn contains_ascii_ignore_case(haystack: &str, needle_lower: &str) -> bool {
    let nb = needle_lower.as_bytes();
    if nb.is_empty() {
        return true;
    }
    let hb = haystack.as_bytes();
    if nb.len() > hb.len() {
        return false;
    }
    hb.windows(nb.len())
        .any(|w| w.iter().zip(nb.iter()).all(|(&a, &b)| a.to_ascii_lowercase() == b))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LookupMove {
    pub san: String,
    pub uci: String,
    pub games: u64,
    pub w: u8,
    pub d: u8,
    pub l: u8,
    pub elo: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LookupGame {
    pub id: u32,
    pub white: String,
    pub black: String,
    pub white_elo: u16,
    pub black_elo: u16,
    pub result: String,
    pub event: String,
    pub site: String,
    pub year: u16,
    pub eco: String,
    pub moves: u16,
    pub category: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowseResponse {
    pub total_games: u64,
    pub games: Vec<LookupGame>,
    pub elapsed_ms: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LookupResponse {
    pub total_games: u64,
    pub matched_games: u64,
    pub sampled: bool,
    pub elapsed_ms: f64,
    pub moves: Vec<LookupMove>,
    pub games: Vec<LookupGame>,
}

struct ShardMmap {
    dir: Mmap,
    post: Mmap,
}

/// Memory-mapped, thread-safe reader for sub-50ms position & opening-tree lookups across 17M+ games.
pub struct DbReader {
    dir: PathBuf,
    pub meta: DbMeta,
    games: Mmap,
    moves: Mmap,
    strings_bin: Mmap,
    strings_idx: Mmap,
    shards: Vec<OnceLock<Option<ShardMmap>>>,
}

impl DbReader {
    pub fn open(dir: &Path) -> Result<Self> {
        let meta = DbMeta::load(dir)?;
        let map_file = |name: &str| -> Result<Mmap> {
            let p = dir.join(name);
            let f = File::open(&p).with_context(|| format!("failed to open {}", p.display()))?;
            // Safety: index files are immutable while opened by DbReader.
            unsafe { Mmap::map(&f).with_context(|| format!("failed to mmap {}", p.display())) }
        };

        let games = map_file("games.bin")?;
        let moves = map_file("moves.bin")?;
        let strings_bin = map_file("strings.bin")?;
        let strings_idx = map_file("strings.idx")?;
        let shards = (0..NUM_SHARDS).map(|_| OnceLock::new()).collect();

        Ok(Self {
            dir: dir.to_path_buf(),
            meta,
            games,
            moves,
            strings_bin,
            strings_idx,
            shards,
        })
    }

    pub fn total_games(&self) -> u64 {
        (self.games.len() / GAME_RECORD_SIZE) as u64
    }

    #[inline]
    pub fn get_record(&self, game_id: u32) -> Option<GameRecord> {
        let off = (game_id as usize) * GAME_RECORD_SIZE;
        if off + GAME_RECORD_SIZE > self.games.len() {
            return None;
        }
        Some(GameRecord::from_bytes(&self.games[off..off + GAME_RECORD_SIZE]))
    }

    #[inline]
    pub fn get_string(&self, id: u32) -> &str {
        let off = (id as usize) * STRING_IDX_SIZE;
        if off + STRING_IDX_SIZE > self.strings_idx.len() {
            return "";
        }
        let s_off =
            u64::from_le_bytes(self.strings_idx[off..off + 8].try_into().unwrap()) as usize;
        let s_len =
            u32::from_le_bytes(self.strings_idx[off + 8..off + 12].try_into().unwrap()) as usize;
        if s_off + s_len <= self.strings_bin.len() {
            std::str::from_utf8(&self.strings_bin[s_off..s_off + s_len]).unwrap_or("")
        } else {
            ""
        }
    }

    fn get_shard(&self, shard_id: usize) -> Option<&ShardMmap> {
        self.shards[shard_id]
            .get_or_init(|| {
                let dp = self.dir.join("shards").join(format!("shard_{shard_id:02x}.dir"));
                let pp = self.dir.join("shards").join(format!("shard_{shard_id:02x}.post"));
                let df = File::open(dp).ok()?;
                let pf = File::open(pp).ok()?;
                if df.metadata().ok()?.len() == 0 || pf.metadata().ok()?.len() == 0 {
                    return None;
                }
                unsafe {
                    Some(ShardMmap {
                        dir: Mmap::map(&df).ok()?,
                        post: Mmap::map(&pf).ok()?,
                    })
                }
            })
            .as_ref()
    }

    fn binary_search_dir(dir_bytes: &[u8], target: u64) -> Option<DirEntry> {
        let n = dir_bytes.len() / DIR_ENTRY_SIZE;
        let mut lo = 0usize;
        let mut hi = n;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let off = mid * DIR_ENTRY_SIZE;
            let z = u64::from_le_bytes(dir_bytes[off..off + 8].try_into().unwrap());
            if z < target {
                lo = mid + 1;
            } else if z > target {
                hi = mid;
            } else {
                return Some(DirEntry::from_bytes(&dir_bytes[off..off + DIR_ENTRY_SIZE]));
            }
        }
        None
    }

    /// Look up a FEN position with instant category/Elo/year filtering.
    /// When a root position has > `max_scan` postings (e.g. startpos with 17M games),
    /// evenly strides across the posting list and scales counts proportionally to stay <20ms.
    pub fn lookup(
        &self,
        fen: &str,
        filter: &CategoryFilter,
        max_games: usize,
        max_scan: usize,
    ) -> Result<LookupResponse> {
        let t0 = std::time::Instant::now();
        let board = parse_fen(fen).map_err(|e| anyhow!("invalid FEN: {e}"))?;
        let zobrist = board.zobrist();

        let shard_id = shard_for_hash(zobrist);
        let Some(shard) = self.get_shard(shard_id) else {
            return Ok(LookupResponse {
                total_games: self.total_games(),
                matched_games: 0,
                sampled: false,
                elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
                moves: Vec::new(),
                games: Vec::new(),
            });
        };

        let Some(de) = Self::binary_search_dir(&shard.dir, zobrist) else {
            return Ok(LookupResponse {
                total_games: self.total_games(),
                matched_games: 0,
                sampled: false,
                elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
                moves: Vec::new(),
                games: Vec::new(),
            });
        };

        let count = de.count as usize;
        let stride = if max_scan > 0 && count > max_scan {
            (count / max_scan).max(1)
        } else {
            1
        };
        let sampled = stride > 1;

        #[derive(Default)]
        struct MoveAgg {
            games: u64,
            w: u64,
            d: u64,
            l: u64,
            elo_sum: u64,
            elo_cnt: u64,
        }

        let mut agg: HashMap<u16, MoveAgg> = HashMap::with_capacity(32);
        let mut matched_scanned: u64 = 0;

        // Keep top `max_games` by (avg_elo, year) using a small sorted Vec.
        let mut top_games: Vec<(u32, u32)> = Vec::with_capacity(max_games + 1); // (score, game_id)
        let mut min_top_score = 0u32;

        let base_off = de.postings_offset as usize;
        let mut idx = 0usize;
        while idx < count {
            let p_off = base_off + idx * POSTING_SIZE;
            if p_off + POSTING_SIZE > shard.post.len() {
                break;
            }
            let posting = Posting::from_bytes(&shard.post[p_off..p_off + POSTING_SIZE]);
            if let Some(rec) = self.get_record(posting.game_id) {
                if filter.matches(&rec) {
                    matched_scanned += 1;
                    let entry = agg.entry(posting.move_word).or_default();
                    entry.games += 1;
                    match rec.result {
                        RESULT_WHITE_WIN => entry.w += 1,
                        RESULT_DRAW => entry.d += 1,
                        RESULT_BLACK_WIN => entry.l += 1,
                        _ => {}
                    }
                    let elo = match (rec.white_elo, rec.black_elo) {
                        (w, b) if w > 0 && b > 0 => ((w as u32 + b as u32) / 2) as u64,
                        (w, 0) if w > 0 => w as u64,
                        (0, b) if b > 0 => b as u64,
                        _ => 0,
                    };
                    if elo > 0 {
                        entry.elo_sum += elo;
                        entry.elo_cnt += 1;
                    }

                    if max_games > 0 {
                        // Combined recency + strength relevance score:
                        // Recent strong games (e.g. 2025-2026 2700+) rank on top while still surfacing
                        // elite 2750+ classics cleanly.
                        let elo_term = (elo as u32).min(3150);
                        let recency_bonus = (rec.year.saturating_sub(1990) as u32).min(60) * 35;
                        let score = elo_term.saturating_add(recency_bonus);
                        if top_games.len() < max_games || score > min_top_score {
                            if !top_games.iter().any(|&(_, gid)| gid == posting.game_id) {
                                top_games.push((score, posting.game_id));
                                top_games.sort_unstable_by(|a, b| b.0.cmp(&a.0));
                                if top_games.len() > max_games {
                                    top_games.pop();
                                }
                                min_top_score = top_games.last().map(|x| x.0).unwrap_or(0);
                            }
                        }
                    }
                }
            }
            idx += stride;
        }

        let scale = stride as u64;
        let mut moves: Vec<LookupMove> = agg
            .into_iter()
            .filter_map(|(word, st)| {
                let mv = Move::from_word(word);
                let san = move_to_san(&board, mv)
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| mv.to_uci_string());
                let uci = mv.to_uci_string();
                let decided = st.w + st.d + st.l;
                let (w_pct, d_pct, l_pct) = if decided > 0 {
                    let w = ((st.w * 100) / decided) as u8;
                    let d = ((st.d * 100) / decided) as u8;
                    let l = 100u8.saturating_sub(w).saturating_sub(d);
                    (w, d, l)
                } else {
                    (33, 34, 33)
                };
                let avg_elo = if st.elo_cnt > 0 {
                    (st.elo_sum / st.elo_cnt) as u16
                } else {
                    0
                };
                Some(LookupMove {
                    san,
                    uci,
                    games: st.games * scale,
                    w: w_pct,
                    d: d_pct,
                    l: l_pct,
                    elo: avg_elo,
                })
            })
            .collect();

        moves.sort_unstable_by(|a, b| b.games.cmp(&a.games));

        let games: Vec<LookupGame> = top_games
            .into_iter()
            .filter_map(|(_, gid)| {
                let rec = self.get_record(gid)?;
                Some(LookupGame {
                    id: gid,
                    white: self.get_string(rec.white_id).to_string(),
                    black: self.get_string(rec.black_id).to_string(),
                    white_elo: rec.white_elo,
                    black_elo: rec.black_elo,
                    result: rec.result_str().to_string(),
                    event: self.get_string(rec.event_id).to_string(),
                    site: self.get_string(rec.site_id).to_string(),
                    year: rec.year,
                    eco: rec.eco_string(),
                    moves: (rec.moves_len + 1) / 2,
                    category: CategoryFlags::primary_label(rec.flags).to_string(),
                })
            })
            .collect();

        Ok(LookupResponse {
            total_games: self.total_games(),
            matched_games: matched_scanned * scale,
            sampled,
            elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
            moves,
            games,
        })
    }

    /// Look up a FEN position, with a 0-disk-cost smart continuation fallback past `max_ply` (move 20).
    /// When the Zobrist index has 0 hits (e.g. ply > 40) and `anchor_fen` is supplied (an earlier
    /// indexed position along the current line), scans the candidate games from `anchor_fen` in
    /// `moves.bin` to follow deep theory all the way to move 40-100+ in <5ms.
    pub fn lookup_with_continuation(
        &self,
        fen: &str,
        anchor_fen: Option<&str>,
        filter: &CategoryFilter,
        max_games: usize,
        max_scan: usize,
    ) -> Result<LookupResponse> {
        let resp = self.lookup(fen, filter, max_games, max_scan)?;
        if resp.matched_games > 0 {
            return Ok(resp);
        }
        let Some(anc) = anchor_fen.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(resp);
        };
        let t0 = std::time::Instant::now();
        let target_board = parse_fen(fen).map_err(|e| anyhow!("invalid FEN: {e}"))?;
        let target_z = target_board.zobrist();
        let Ok(anchor_board) = parse_fen(anc) else {
            return Ok(resp);
        };
        let anchor_z = anchor_board.zobrist();
        if anchor_z == target_z {
            return Ok(resp);
        }
        let Some(shard) = self.get_shard(shard_for_hash(anchor_z)) else {
            return Ok(resp);
        };
        let Some(de) = Self::binary_search_dir(&shard.dir, anchor_z) else {
            return Ok(resp);
        };

        // Cap candidate scan to 4,000 filtered games (at move 20 there are typically 5-200)
        const MAX_CANDIDATE_GAMES: usize = 4_000;
        let count = de.count as usize;
        let base_off = de.postings_offset as usize;

        #[derive(Default)]
        struct MoveAgg {
            games: u64,
            w: u64,
            d: u64,
            l: u64,
            elo_sum: u64,
            elo_cnt: u64,
        }
        let mut agg: HashMap<u16, MoveAgg> = HashMap::with_capacity(16);
        let mut seen_games: std::collections::HashSet<u32> = std::collections::HashSet::new();
        let mut top_games: Vec<(u32, u32)> = Vec::with_capacity(max_games + 1);
        let mut min_top_score = 0u32;
        let mut matched_total: u64 = 0;

        for idx in 0..count {
            if seen_games.len() >= MAX_CANDIDATE_GAMES {
                break;
            }
            let p_off = base_off + idx * POSTING_SIZE;
            if p_off + POSTING_SIZE > shard.post.len() {
                break;
            }
            let posting = Posting::from_bytes(&shard.post[p_off..p_off + POSTING_SIZE]);
            let Some(rec) = self.get_record(posting.game_id) else {
                continue;
            };
            if !filter.matches(&rec) || !seen_games.insert(posting.game_id) {
                continue;
            }
            let byte_start = rec.moves_offset as usize;
            let n_moves = rec.moves_len as usize;
            let byte_end = byte_start.saturating_add(n_moves * 2);
            if byte_end > self.moves.len() {
                continue;
            }
            let raw = &self.moves[byte_start..byte_end];
            let mut b = gigachess::Board::startpos();
            let mut found_next: Option<Option<u16>> = None;
            for ply in 0..n_moves {
                let word = u16::from_le_bytes([raw[ply * 2], raw[ply * 2 + 1]]);
                let mv = Move::from_word(word);
                if b.play(mv).is_err() {
                    break;
                }
                if b.zobrist() == target_z {
                    let next_word = if ply + 1 < n_moves {
                        Some(u16::from_le_bytes([
                            raw[(ply + 1) * 2],
                            raw[(ply + 1) * 2 + 1],
                        ]))
                    } else {
                        None
                    };
                    found_next = Some(next_word);
                    break;
                }
            }
            let Some(next_opt) = found_next else {
                continue;
            };
            matched_total += 1;
            let elo = match (rec.white_elo, rec.black_elo) {
                (w, b) if w > 0 && b > 0 => ((w as u32 + b as u32) / 2) as u64,
                (w, 0) if w > 0 => w as u64,
                (0, b) if b > 0 => b as u64,
                _ => 0,
            };
            if let Some(next_w) = next_opt {
                let entry = agg.entry(next_w).or_default();
                entry.games += 1;
                match rec.result {
                    RESULT_WHITE_WIN => entry.w += 1,
                    RESULT_DRAW => entry.d += 1,
                    RESULT_BLACK_WIN => entry.l += 1,
                    _ => {}
                }
                if elo > 0 {
                    entry.elo_sum += elo;
                    entry.elo_cnt += 1;
                }
            }
            if max_games > 0 {
                let score = (elo as u32)
                    .min(3150)
                    .saturating_add((rec.year.saturating_sub(1990) as u32).min(60) * 35);
                if top_games.len() < max_games || score > min_top_score {
                    top_games.push((score, posting.game_id));
                    top_games.sort_unstable_by(|a, b| b.0.cmp(&a.0));
                    if top_games.len() > max_games {
                        top_games.pop();
                    }
                    min_top_score = top_games.last().map(|x| x.0).unwrap_or(0);
                }
            }
        }

        let mut moves: Vec<LookupMove> = agg
            .into_iter()
            .map(|(word, st)| {
                let mv = Move::from_word(word);
                let san = move_to_san(&target_board, mv)
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| mv.to_uci_string());
                let uci = mv.to_uci_string();
                let decided = st.w + st.d + st.l;
                let (w_pct, d_pct, l_pct) = if decided > 0 {
                    let w = ((st.w * 100) / decided) as u8;
                    let d = ((st.d * 100) / decided) as u8;
                    let l = 100u8.saturating_sub(w).saturating_sub(d);
                    (w, d, l)
                } else {
                    (33, 34, 33)
                };
                let avg_elo = if st.elo_cnt > 0 {
                    (st.elo_sum / st.elo_cnt) as u16
                } else {
                    0
                };
                LookupMove {
                    san,
                    uci,
                    games: st.games,
                    w: w_pct,
                    d: d_pct,
                    l: l_pct,
                    elo: avg_elo,
                }
            })
            .collect();
        moves.sort_unstable_by(|a, b| b.games.cmp(&a.games));

        let games: Vec<LookupGame> = top_games
            .into_iter()
            .filter_map(|(_, gid)| {
                let rec = self.get_record(gid)?;
                Some(LookupGame {
                    id: gid,
                    white: self.get_string(rec.white_id).to_string(),
                    black: self.get_string(rec.black_id).to_string(),
                    white_elo: rec.white_elo,
                    black_elo: rec.black_elo,
                    result: rec.result_str().to_string(),
                    event: self.get_string(rec.event_id).to_string(),
                    site: self.get_string(rec.site_id).to_string(),
                    year: rec.year,
                    eco: rec.eco_string(),
                    moves: (rec.moves_len + 1) / 2,
                    category: CategoryFlags::primary_label(rec.flags).to_string(),
                })
            })
            .collect();

        Ok(LookupResponse {
            total_games: self.total_games(),
            matched_games: matched_total,
            sampled: false,
            elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
            moves,
            games,
        })
    }

    /// Browse games with optional player/white/black/event/eco/result filters and sorting.
    #[allow(clippy::too_many_arguments)]
    pub fn browse_games(
        &self,
        filter: &CategoryFilter,
        player_query: Option<&str>,
        white_query: Option<&str>,
        black_query: Option<&str>,
        event_query: Option<&str>,
        eco_query: Option<&str>,
        result_filter: Option<&str>,
        sort_by: Option<&str>,
        offset: usize,
        limit: usize,
    ) -> BrowseResponse {
        let t0 = std::time::Instant::now();
        let total = self.total_games() as usize;
        let pq = player_query.map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty());
        let wq = white_query.map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty());
        let bq = black_query.map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty());
        let eq = event_query.map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty());
        let ecoq = eco_query.map(|s| s.trim().to_ascii_uppercase()).filter(|s| !s.is_empty());
        let resq = result_filter.map(|s| s.trim()).filter(|s| !s.is_empty() && *s != "any");
        let sort = sort_by.unwrap_or("relevance");

        let has_text = pq.is_some() || wq.is_some() || bq.is_some() || eq.is_some() || ecoq.is_some();
        let max_scan = if has_text { 3_000_000 } else { 600_000 };
        let collect_cap = if sort == "newest" { offset + limit } else { (offset + limit).max(400) };

        let mut scored: Vec<(i64, u32)> = Vec::with_capacity(collect_cap.min(2000));
        let mut scanned = 0usize;

        let range_iter: Box<dyn Iterator<Item = usize>> = if sort == "oldest" {
            Box::new(0..total)
        } else {
            Box::new((0..total).rev())
        };

        for gid in range_iter {
            if scanned >= max_scan {
                break;
            }
            scanned += 1;
            let Some(rec) = self.get_record(gid as u32) else {
                continue;
            };
            if !filter.matches(&rec) {
                continue;
            }
            if let Some(rq) = resq {
                if rec.result_str() != rq {
                    continue;
                }
            }
            if let Some(ref eq_code) = ecoq {
                if !rec.eco_string().starts_with(eq_code.as_str()) {
                    continue;
                }
            }
            if pq.is_some() || wq.is_some() || bq.is_some() {
                let w = self.get_string(rec.white_id);
                let b = self.get_string(rec.black_id);
                if let Some(ref q) = pq {
                    if !contains_ascii_ignore_case(w, q) && !contains_ascii_ignore_case(b, q) {
                        continue;
                    }
                }
                if let Some(ref q) = wq {
                    if !contains_ascii_ignore_case(w, q) {
                        continue;
                    }
                }
                if let Some(ref q) = bq {
                    if !contains_ascii_ignore_case(b, q) {
                        continue;
                    }
                }
            }
            if let Some(ref q) = eq {
                let ev = self.get_string(rec.event_id);
                if !contains_ascii_ignore_case(ev, q) {
                    continue;
                }
            }

            let elo = match (rec.white_elo, rec.black_elo) {
                (w, b) if w > 0 && b > 0 => ((w as i64 + b as i64) / 2),
                (w, 0) => w as i64,
                (0, b) => b as i64,
                _ => 0,
            };
            let key = match sort {
                "elo" => elo * 10_000 + rec.year as i64,
                "newest" => (rec.year as i64) * 10_000 + elo,
                "oldest" => -((rec.year as i64) * 10_000 - elo),
                _ => elo.min(3150) + (rec.year.saturating_sub(1990) as i64).min(60) * 35,
            };
            scored.push((key, gid as u32));
            if (sort == "newest" || sort == "oldest") && scored.len() >= collect_cap {
                break;
            }
            if scored.len() >= 1500 {
                break;
            }
        }

        if sort != "newest" && sort != "oldest" {
            scored.sort_unstable_by(|a, b| b.0.cmp(&a.0));
        }

        let games = scored
            .into_iter()
            .skip(offset)
            .take(limit)
            .filter_map(|(_, gid)| {
                let rec = self.get_record(gid)?;
                Some(LookupGame {
                    id: gid,
                    white: self.get_string(rec.white_id).to_string(),
                    black: self.get_string(rec.black_id).to_string(),
                    white_elo: rec.white_elo,
                    black_elo: rec.black_elo,
                    result: rec.result_str().to_string(),
                    event: self.get_string(rec.event_id).to_string(),
                    site: self.get_string(rec.site_id).to_string(),
                    year: rec.year,
                    eco: rec.eco_string(),
                    moves: (rec.moves_len + 1) / 2,
                    category: CategoryFlags::primary_label(rec.flags).to_string(),
                })
            })
            .collect();

        BrowseResponse {
            total_games: total as u64,
            games,
            elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
        }
    }

    /// Reconstruct a full PGN document for any indexed game in <1ms.
    pub fn game_pgn(&self, game_id: u32) -> Result<String> {
        let rec = self
            .get_record(game_id)
            .ok_or_else(|| anyhow!("game {game_id} not found"))?;
        let byte_start = rec.moves_offset as usize;
        let byte_len = (rec.moves_len as usize) * 2;
        if byte_start + byte_len > self.moves.len() {
            return Err(anyhow!("game {game_id} move slice out of bounds"));
        }
        let moves2 = &self.moves[byte_start..byte_start + byte_len];
        let result = rec.result_str();
        let movetext = moves2_to_san_movetext(START_FEN, moves2, result)
            .map_err(|e| anyhow!("failed to decode moves for game {game_id}: {e}"))?;

        let date_str = match (rec.year, rec.month, rec.day) {
            (0, _, _) => "????.??.??".to_string(),
            (y, 0, _) => format!("{y:04}.??.??"),
            (y, m, 0) => format!("{y:04}.{m:02}.??"),
            (y, m, d) => format!("{y:04}.{m:02}.{d:02}"),
        };

        let mut pgn = String::with_capacity(movetext.len() + 256);
        pgn.push_str(&format!("[Event \"{}\"]\n", self.get_string(rec.event_id)));
        pgn.push_str(&format!("[Site \"{}\"]\n", self.get_string(rec.site_id)));
        pgn.push_str(&format!("[Date \"{date_str}\"]\n"));
        pgn.push_str(&format!("[White \"{}\"]\n", self.get_string(rec.white_id)));
        pgn.push_str(&format!("[Black \"{}\"]\n", self.get_string(rec.black_id)));
        pgn.push_str(&format!("[Result \"{result}\"]\n"));
        if rec.white_elo > 0 {
            pgn.push_str(&format!("[WhiteElo \"{}\"]\n", rec.white_elo));
        }
        if rec.black_elo > 0 {
            pgn.push_str(&format!("[BlackElo \"{}\"]\n", rec.black_elo));
        }
        let eco = rec.eco_string();
        if !eco.is_empty() {
            pgn.push_str(&format!("[ECO \"{eco}\"]\n"));
        }
        pgn.push('\n');
        pgn.push_str(&movetext);
        pgn.push('\n');
        Ok(pgn)
    }
}
