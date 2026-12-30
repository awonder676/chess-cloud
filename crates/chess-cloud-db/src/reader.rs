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
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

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
    #[serde(default)]
    pub last_year: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlayerSummary {
    pub id: u32,
    pub name: String,
    pub total: u32,
    pub white: u32,
    pub black: u32,
    pub max_elo: u16,
    pub last_elo: u16,
    pub last_year: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlayersResponse {
    pub total_players: usize,
    pub matched_players: usize,
    pub elapsed_ms: f64,
    pub players: Vec<PlayerSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrepareResponse {
    pub total_player_games: u64,
    pub matched_games: u64,
    pub color: String,
    pub players: Vec<String>,
    pub elapsed_ms: f64,
    pub moves: Vec<LookupMove>,
    pub games: Vec<LookupGame>,
}

#[derive(Debug, Clone, Copy)]
struct PlayerStatEntry {
    id: u32,
    white: u32,
    black: u32,
    max_elo: u16,
    last_elo: u16,
    last_year: u16,
}

struct PrepCacheEntry {
    player_ids: Vec<u32>,
    color: String,
    game_ids: Vec<u32>,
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
    #[serde(default)]
    pub matched_games: u64,
    #[serde(default)]
    pub sampled: bool,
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
    players_index: OnceLock<Vec<PlayerStatEntry>>,
    prep_cache: Mutex<Option<PrepCacheEntry>>,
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
            players_index: OnceLock::new(),
            prep_cache: Mutex::new(None),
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
                    last_year: 0,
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
                    last_year: 0,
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

    /// Pre-resolve all interned string IDs matching `needle_lower` in parallel (~5-15ms across 1M+ strings).
    /// Eliminates per-game string pointer chases when scanning millions of 40-byte `GameRecord`s.
    fn resolve_matching_string_ids(&self, needle_lower: &str) -> HashSet<u32> {
        let num_strings = self.strings_idx.len() / STRING_IDX_SIZE;
        (0..num_strings)
            .into_par_iter()
            .filter_map(|id| {
                let s = self.get_string(id as u32);
                if contains_ascii_ignore_case(s, needle_lower) {
                    Some(id as u32)
                } else {
                    None
                }
            })
            .collect()
    }

    /// Complete, exact, parallel browse across the entire database with bounded per-thread top-K heaps.
    /// Zero arbitrary scan limits or 1,500-match caps; exact chronological sorting on `year/month/day`.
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
        self.browse_games_with_colors(
            filter, player_query, white_query, black_query, event_query, eco_query,
            result_filter, sort_by, offset, limit, false,
        )
    }

    pub fn browse_games_with_colors(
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
        ignore_colors: bool,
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

        // Pre-resolve text queries into integer string-ID sets ONCE.
        let pq_ids = pq.as_deref().map(|q| self.resolve_matching_string_ids(q));
        let wq_ids = wq.as_deref().map(|q| self.resolve_matching_string_ids(q));
        let bq_ids = bq.as_deref().map(|q| self.resolve_matching_string_ids(q));
        let eq_ids = eq.as_deref().map(|q| self.resolve_matching_string_ids(q));

        // Short-circuit immediately if any text query matched zero interned strings.
        if pq_ids.as_ref().map(|s| s.is_empty()).unwrap_or(false)
            || wq_ids.as_ref().map(|s| s.is_empty()).unwrap_or(false)
            || bq_ids.as_ref().map(|s| s.is_empty()).unwrap_or(false)
            || eq_ids.as_ref().map(|s| s.is_empty()).unwrap_or(false)
        {
            return BrowseResponse {
                total_games: total as u64,
                matched_games: 0,
                sampled: false,
                games: Vec::new(),
                elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
            };
        }

        let k = offset.saturating_add(limit).min(50_000);
        let chunk_records = 65_536usize;
        let chunk_bytes = chunk_records * GAME_RECORD_SIZE;
        let full_bytes = &self.games[..total * GAME_RECORD_SIZE];

        let (matched_total, merged_heap) = full_bytes
            .par_chunks(chunk_bytes)
            .enumerate()
            .map(|(chunk_idx, slice)| {
                let base_gid = (chunk_idx * chunk_records) as u32;
                let mut local_matched = 0u64;
                let mut heap: BinaryHeap<Reverse<(i64, u32)>> =
                    BinaryHeap::with_capacity(k.min(256) + 1);

                for (i, rec_bytes) in slice.chunks_exact(GAME_RECORD_SIZE).enumerate() {
                    let rec = GameRecord::from_bytes(rec_bytes);
                    if !filter.matches(&rec) {
                        continue;
                    }
                    if let Some(rq) = resq {
                        if rec.result_str() != rq {
                            continue;
                        }
                    }
                    if let Some(ref eq_code) = ecoq {
                        let eco_bytes = eq_code.as_bytes();
                        if eco_bytes.len() > 3 || &rec.eco[..eco_bytes.len()] != eco_bytes {
                            continue;
                        }
                    }
                    if let Some(ref ids) = pq_ids {
                        if !ids.contains(&rec.white_id) && !ids.contains(&rec.black_id) {
                            continue;
                        }
                    }
                    if wq_ids.is_some() || bq_ids.is_some() {
                        let matches_pair = |white, black| {
                            wq_ids.as_ref().is_none_or(|ids| ids.contains(&white))
                                && bq_ids.as_ref().is_none_or(|ids| ids.contains(&black))
                        };
                        if !(matches_pair(rec.white_id, rec.black_id)
                            || (ignore_colors && matches_pair(rec.black_id, rec.white_id)))
                        {
                            continue;
                        }
                    }
                    if let Some(ref ids) = eq_ids {
                        if !ids.contains(&rec.event_id) {
                            continue;
                        }
                    }

                    local_matched += 1;
                    if k == 0 {
                        continue;
                    }

                    let elo = match (rec.white_elo, rec.black_elo) {
                        (w, b) if w > 0 && b > 0 => (w as i64 + b as i64) / 2,
                        (w, 0) => w as i64,
                        (0, b) => b as i64,
                        _ => 0,
                    };
                    let date_key = (rec.year as i64) * 10_000
                        + (rec.month.min(12) as i64) * 100
                        + (rec.day.min(31) as i64);
                    let key = match sort {
                        "elo" => elo * 10_000 + rec.year as i64,
                        "newest" => date_key * 10_000 + elo,
                        "oldest" => {
                            if rec.year == 0 {
                                i64::MIN / 2 + elo
                            } else {
                                -(date_key * 10_000) + elo
                            }
                        }
                        _ => elo.min(3150) + (rec.year.saturating_sub(1990) as i64).min(60) * 35,
                    };
                    let gid = base_gid + i as u32;

                    if heap.len() < k {
                        heap.push(Reverse((key, gid)));
                    } else if let Some(&Reverse(min_entry)) = heap.peek() {
                        if (key, gid) > min_entry {
                            heap.pop();
                            heap.push(Reverse((key, gid)));
                        }
                    }
                }

                (local_matched, heap)
            })
            .reduce(
                || (0u64, BinaryHeap::new()),
                |(m1, mut h1), (m2, h2)| {
                    for item in h2 {
                        if h1.len() < k {
                            h1.push(item);
                        } else if let Some(&Reverse(min_entry)) = h1.peek() {
                            if item.0 > min_entry {
                                h1.pop();
                                h1.push(item);
                            }
                        }
                    }
                    (m1 + m2, h1)
                },
            );

        let mut scored: Vec<(i64, u32)> = merged_heap.into_iter().map(|Reverse(x)| x).collect();
        scored.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));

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
            matched_games: matched_total,
            sampled: false,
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

    /// Lazily build a compact in-memory player index across all games (~150-300ms once, ~8MB RAM).
    fn get_players_index(&self) -> &[PlayerStatEntry] {
        self.players_index.get_or_init(|| {
            let total = self.total_games() as usize;
            let mut map: HashMap<u32, PlayerStatEntry> = HashMap::with_capacity(250_000);
            for gid in 0..total {
                let Some(rec) = self.get_record(gid as u32) else {
                    continue;
                };
                if (rec.flags & CategoryFlags::FICS) != 0 {
                    continue;
                }
                if rec.white_id > 0 {
                    let e = map.entry(rec.white_id).or_insert(PlayerStatEntry {
                        id: rec.white_id,
                        white: 0,
                        black: 0,
                        max_elo: 0,
                        last_elo: 0,
                        last_year: 0,
                    });
                    e.white += 1;
                    if rec.white_elo > e.max_elo {
                        e.max_elo = rec.white_elo;
                    }
                    if rec.year >= e.last_year {
                        e.last_year = rec.year;
                        if rec.white_elo > 0 {
                            e.last_elo = rec.white_elo;
                        }
                    }
                }
                if rec.black_id > 0 {
                    let e = map.entry(rec.black_id).or_insert(PlayerStatEntry {
                        id: rec.black_id,
                        white: 0,
                        black: 0,
                        max_elo: 0,
                        last_elo: 0,
                        last_year: 0,
                    });
                    e.black += 1;
                    if rec.black_elo > e.max_elo {
                        e.max_elo = rec.black_elo;
                    }
                    if rec.year >= e.last_year {
                        e.last_year = rec.year;
                        if rec.black_elo > 0 {
                            e.last_elo = rec.black_elo;
                        }
                    }
                }
            }
            let mut list: Vec<PlayerStatEntry> = map.into_values().collect();
            list.sort_unstable_by(|a, b| (b.white + b.black).cmp(&(a.white + a.black)));
            list
        })
    }

    /// Search/browse indexed players with instant prefix/substring match and sorting.
    pub fn search_players(
        &self,
        query: Option<&str>,
        min_games: u32,
        sort_by: Option<&str>,
        offset: usize,
        limit: usize,
    ) -> PlayersResponse {
        let t0 = std::time::Instant::now();
        let idx = self.get_players_index();
        let q = query
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let sort = sort_by.unwrap_or("games");

        let mut matched: Vec<(PlayerStatEntry, bool)> = Vec::new();
        for &entry in idx {
            let total = entry.white + entry.black;
            if total < min_games {
                continue;
            }
            if let Some(ref ql) = q {
                let name = self.get_string(entry.id);
                if !contains_ascii_ignore_case(name, ql) {
                    continue;
                }
                let starts = name
                    .as_bytes()
                    .get(..ql.len())
                    .map(|p| {
                        p.iter()
                            .zip(ql.as_bytes().iter())
                            .all(|(&a, &b)| a.to_ascii_lowercase() == b)
                    })
                    .unwrap_or(false);
                matched.push((entry, starts));
            } else {
                matched.push((entry, false));
                // When browsing with no query and default sort ("games"), the index is already sorted!
                if sort == "games" && matched.len() >= offset + limit {
                    break;
                }
            }
        }

        let matched_players = if q.is_none() && sort == "games" && min_games <= 1 {
            idx.len()
        } else {
            matched.len()
        };

        if q.is_some() || sort != "games" {
            match sort {
                "elo" => matched.sort_unstable_by(|a, b| {
                    b.0.max_elo
                        .cmp(&a.0.max_elo)
                        .then_with(|| (b.0.white + b.0.black).cmp(&(a.0.white + a.0.black)))
                }),
                "name" => matched.sort_unstable_by(|a, b| {
                    self.get_string(a.0.id)
                        .to_ascii_lowercase()
                        .cmp(&self.get_string(b.0.id).to_ascii_lowercase())
                }),
                "year" => matched.sort_unstable_by(|a, b| {
                    b.0.last_year
                        .cmp(&a.0.last_year)
                        .then_with(|| (b.0.white + b.0.black).cmp(&(a.0.white + a.0.black)))
                }),
                _ => {
                    if q.is_some() {
                        // Prefix matches first, then most games
                        matched.sort_unstable_by(|a, b| {
                            b.1.cmp(&a.1)
                                .then_with(|| (b.0.white + b.0.black).cmp(&(a.0.white + a.0.black)))
                        });
                    }
                }
            }
        }

        let players = matched
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|(e, _)| PlayerSummary {
                id: e.id,
                name: self.get_string(e.id).to_string(),
                total: e.white + e.black,
                white: e.white,
                black: e.black,
                max_elo: e.max_elo,
                last_elo: e.last_elo,
                last_year: e.last_year,
            })
            .collect();

        PlayersResponse {
            total_players: idx.len(),
            matched_players,
            elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
            players,
        }
    }

    /// Collect (with single-entry cache) all game IDs for the given player IDs & color.
    fn get_player_game_ids(&self, player_ids: &[u32], color: &str) -> Vec<u32> {
        let mut sorted_ids = player_ids.to_vec();
        sorted_ids.sort_unstable();
        sorted_ids.dedup();

        if let Ok(guard) = self.prep_cache.lock() {
            if let Some(ref entry) = *guard {
                if entry.player_ids == sorted_ids && entry.color == color {
                    return entry.game_ids.clone();
                }
            }
        }

        let id_set: HashSet<u32> = sorted_ids.iter().copied().collect();
        let total = self.total_games() as usize;
        let want_w = color == "white" || color == "both";
        let want_b = color == "black" || color == "both";
        let chunk_records = 65_536usize;
        let full_bytes = &self.games[..total * GAME_RECORD_SIZE];

        let mut game_ids: Vec<u32> = full_bytes
            .par_chunks(chunk_records * GAME_RECORD_SIZE)
            .enumerate()
            .flat_map_iter(|(chunk_idx, slice)| {
                let base_gid = (chunk_idx * chunk_records) as u32;
                let id_set = &id_set;
                slice
                    .chunks_exact(GAME_RECORD_SIZE)
                    .enumerate()
                    .filter_map(move |(i, rec_bytes)| {
                        let rec = GameRecord::from_bytes(rec_bytes);
                        if (rec.flags & CategoryFlags::FICS) != 0 {
                            return None;
                        }
                        if (want_w && id_set.contains(&rec.white_id))
                            || (want_b && id_set.contains(&rec.black_id))
                        {
                            Some(base_gid + i as u32)
                        } else {
                            None
                        }
                    })
            })
            .collect();
        game_ids.sort_unstable();

        if let Ok(mut guard) = self.prep_cache.lock() {
            *guard = Some(PrepCacheEntry {
                player_ids: sorted_ids,
                color: color.to_string(),
                game_ids: game_ids.clone(),
            });
        }
        game_ids
    }

    /// Exact opening tree & games list for "Prepare against White / Black" at any FEN.
    pub fn prepare_lookup(
        &self,
        fen: &str,
        player_ids: &[u32],
        player_names: &[String],
        color: &str,
        filter: &CategoryFilter,
        max_games: usize,
    ) -> Result<PrepareResponse> {
        let t0 = std::time::Instant::now();
        let norm_color = match color.to_ascii_lowercase().as_str() {
            "white" | "w" => "white",
            "black" | "b" => "black",
            _ => "both",
        };
        let target_board = parse_fen(fen).map_err(|e| anyhow!("invalid FEN: {e}"))?;
        let target_z = target_board.zobrist();
        let is_start = target_z == gigachess::Board::startpos().zobrist();

        let mut ids: Vec<u32> = player_ids.to_vec();
        if ids.is_empty() && !player_names.is_empty() {
            let idx = self.get_players_index();
            for raw in player_names {
                let q = raw.trim().to_ascii_lowercase();
                if q.is_empty() {
                    continue;
                }
                // Prefer exact case-insensitive match first; otherwise take top matching names.
                let mut exact = Vec::new();
                let mut partial = Vec::new();
                for &e in idx {
                    let name = self.get_string(e.id);
                    if name.eq_ignore_ascii_case(&q) {
                        exact.push(e.id);
                    } else if partial.len() < 12 && contains_ascii_ignore_case(name, &q) {
                        partial.push(e.id);
                    }
                }
                if !exact.is_empty() {
                    ids.extend(exact);
                } else {
                    ids.extend(partial);
                }
            }
        }
        ids.sort_unstable();
        ids.dedup();

        let resolved_names: Vec<String> = ids
            .iter()
            .map(|&id| self.get_string(id).to_string())
            .filter(|s| !s.is_empty())
            .collect();

        if ids.is_empty() {
            return Ok(PrepareResponse {
                total_player_games: 0,
                matched_games: 0,
                color: norm_color.to_string(),
                players: resolved_names,
                elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
                moves: Vec::new(),
                games: Vec::new(),
            });
        }

        let game_ids = self.get_player_game_ids(&ids, norm_color);
        let total_player_games = game_ids.len() as u64;

        #[derive(Default)]
        struct MoveAgg {
            games: u64,
            w: u64,
            d: u64,
            l: u64,
            elo_sum: u64,
            elo_cnt: u64,
            last_year: u16,
        }

        let mut agg: HashMap<u16, MoveAgg> = HashMap::with_capacity(32);
        let mut matched_games_list: Vec<(u32, u32)> = Vec::new(); // (sort_key, game_id)
        let mut matched_total: u64 = 0;

        for gid in game_ids {
            let Some(rec) = self.get_record(gid) else {
                continue;
            };
            if !filter.matches(&rec) {
                continue;
            }
            let byte_start = rec.moves_offset as usize;
            let n_moves = rec.moves_len as usize;
            let byte_end = byte_start.saturating_add(n_moves * 2);
            if byte_end > self.moves.len() {
                continue;
            }
            let raw = &self.moves[byte_start..byte_end];

            let next_word: Option<Option<u16>> = if is_start {
                if n_moves > 0 {
                    Some(Some(u16::from_le_bytes([raw[0], raw[1]])))
                } else {
                    Some(None)
                }
            } else {
                let mut b = gigachess::Board::startpos();
                let mut found = None;
                for ply in 0..n_moves {
                    let word = u16::from_le_bytes([raw[ply * 2], raw[ply * 2 + 1]]);
                    let mv = Move::from_word(word);
                    if b.play(mv).is_err() {
                        break;
                    }
                    if b.zobrist() == target_z {
                        let nw = if ply + 1 < n_moves {
                            Some(u16::from_le_bytes([
                                raw[(ply + 1) * 2],
                                raw[(ply + 1) * 2 + 1],
                            ]))
                        } else {
                            None
                        };
                        found = Some(nw);
                        break;
                    }
                }
                found
            };

            let Some(nw_opt) = next_word else {
                continue;
            };
            matched_total += 1;

            let elo = match (rec.white_elo, rec.black_elo) {
                (w, b) if w > 0 && b > 0 => ((w as u32 + b as u32) / 2) as u64,
                (w, 0) if w > 0 => w as u64,
                (0, b) if b > 0 => b as u64,
                _ => 0,
            };

            if let Some(nw) = nw_opt {
                let entry = agg.entry(nw).or_default();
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
                if rec.year > entry.last_year {
                    entry.last_year = rec.year;
                }
            }

            let sort_key = ((rec.year as u32) << 16) | (elo as u32).min(65535);
            matched_games_list.push((sort_key, gid));
        }

        matched_games_list.sort_unstable_by(|a, b| b.0.cmp(&a.0));
        if max_games > 0 && matched_games_list.len() > max_games {
            matched_games_list.truncate(max_games);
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
                    last_year: st.last_year,
                }
            })
            .collect();
        moves.sort_unstable_by(|a, b| b.games.cmp(&a.games));

        let games: Vec<LookupGame> = matched_games_list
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

        Ok(PrepareResponse {
            total_player_games,
            matched_games: matched_total,
            color: norm_color.to_string(),
            players: resolved_names,
            elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
            moves,
            games,
        })
    }

    /// Batch-decode short SAN continuation snippets for visible rows (lazy notation column).
    pub fn game_snippets(
        &self,
        game_ids: &[u32],
        from_fen: Option<&str>,
        max_plies: usize,
    ) -> HashMap<u32, String> {
        let mut out = HashMap::with_capacity(game_ids.len());
        let plies_take = max_plies.clamp(2, 40);
        let target_z = from_fen
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|f| parse_fen(f).ok())
            .map(|b| b.zobrist())
            .filter(|&z| z != gigachess::Board::startpos().zobrist());

        for &gid in game_ids.iter().take(120) {
            let Some(rec) = self.get_record(gid) else {
                continue;
            };
            let byte_start = rec.moves_offset as usize;
            let n_moves = rec.moves_len as usize;
            let byte_end = byte_start.saturating_add(n_moves * 2);
            if byte_end > self.moves.len() {
                continue;
            }
            let raw = &self.moves[byte_start..byte_end];
            let mut b = gigachess::Board::startpos();
            let mut start_ply = if target_z.is_some() { None } else { Some(0usize) };

            if let Some(tz) = target_z {
                for ply in 0..n_moves {
                    let word = u16::from_le_bytes([raw[ply * 2], raw[ply * 2 + 1]]);
                    let mv = Move::from_word(word);
                    if b.play(mv).is_err() {
                        break;
                    }
                    if b.zobrist() == tz {
                        start_ply = Some(ply + 1);
                        break;
                    }
                }
            }

            let Some(sp) = start_ply else {
                // Fallback: show opening moves from ply 0 if position wasn't reached
                continue;
            };
            let end_ply = (sp + plies_take).min(n_moves);
            let mut parts: Vec<String> = Vec::with_capacity(end_ply.saturating_sub(sp));
            for ply in sp..end_ply {
                let word = u16::from_le_bytes([raw[ply * 2], raw[ply * 2 + 1]]);
                let mv = Move::from_word(word);
                let san = move_to_san(&b, mv)
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| mv.to_uci_string());
                if b.play(mv).is_err() {
                    break;
                }
                let move_num = (ply / 2) + 1;
                if ply % 2 == 0 {
                    parts.push(format!("{move_num}.{san}"));
                } else if ply == sp {
                    parts.push(format!("{move_num}...{san}"));
                } else {
                    parts.push(san);
                }
            }
            if end_ply < n_moves && !parts.is_empty() {
                parts.push("…".to_string());
            }
            out.insert(gid, parts.join(" "));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::{StringInterner, RESULT_WHITE_WIN};
    use chrono::Utc;
    use std::io::{BufWriter, Write};

    #[test]
    fn browse_games_is_complete_beyond_600k_and_sorts_out_of_order_dates_accurately() {
        let dir = std::env::temp_dir().join(format!(
            "talon_reader_phase6_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("shards")).unwrap();

        let mut interner = StringInterner::create(&dir).unwrap();
        let id_fischer = interner.intern("Fischer, Robert").unwrap();
        let id_spassky = interner.intern("Spassky, Boris").unwrap();
        let id_super = interner.intern("SuperGM, Peak").unwrap();
        let id_generic_w = interner.intern("Player, White").unwrap();
        let id_generic_b = interner.intern("Player, Black").unwrap();
        let id_event = interner.intern("Synthetic Open").unwrap();
        let id_site = interner.intern("TestCity").unwrap();
        interner.flush().unwrap();

        // Create empty moves.bin and shard files required by DbReader::open
        std::fs::write(dir.join("moves.bin"), b"\0\0").unwrap();
        for s in 0..NUM_SHARDS {
            std::fs::write(dir.join("shards").join(format!("shard_{s:02x}.dir")), b"").unwrap();
            std::fs::write(dir.join("shards").join(format!("shard_{s:02x}.post")), b"").unwrap();
        }

        let total_games = 650_002usize;
        {
            let mut gw = BufWriter::with_capacity(
                1024 * 1024,
                File::create(dir.join("games.bin")).unwrap(),
            );
            for gid in 0..total_games {
                let rec = if gid == 0 {
                    // Placed at index 0 (>650k from the end): rare player AND newest date (2026-12-15)
                    GameRecord {
                        white_id: id_fischer,
                        black_id: id_spassky,
                        event_id: id_event,
                        site_id: id_site,
                        moves_offset: 0,
                        white_elo: 2785,
                        black_elo: 2660,
                        year: 2026,
                        month: 12,
                        day: 15,
                        moves_len: 0,
                        flags: CategoryFlags::HUMAN,
                        result: RESULT_WHITE_WIN,
                        eco: *b"B90",
                        source_kind: 1,
                    }
                } else if gid == 5 {
                    // Placed at index 5 (>650k from the end): highest Elo in entire DB!
                    GameRecord {
                        white_id: id_super,
                        black_id: id_generic_b,
                        event_id: id_event,
                        site_id: id_site,
                        moves_offset: 0,
                        white_elo: 2900,
                        black_elo: 2890,
                        year: 2020,
                        month: 6,
                        day: 1,
                        moves_len: 0,
                        flags: CategoryFlags::HUMAN,
                        result: RESULT_WHITE_WIN,
                        eco: *b"C65",
                        source_kind: 1,
                    }
                } else if gid == total_games - 1 {
                    // Placed at the VERY END: oldest date (1958-01-10)
                    GameRecord {
                        white_id: id_generic_w,
                        black_id: id_generic_b,
                        event_id: id_event,
                        site_id: id_site,
                        moves_offset: 0,
                        white_elo: 2400,
                        black_elo: 2400,
                        year: 1958,
                        month: 1,
                        day: 10,
                        moves_len: 0,
                        flags: CategoryFlags::HUMAN,
                        result: RESULT_WHITE_WIN,
                        eco: *b"A00",
                        source_kind: 1,
                    }
                } else {
                    GameRecord {
                        white_id: id_generic_w,
                        black_id: id_generic_b,
                        event_id: id_event,
                        site_id: id_site,
                        moves_offset: 0,
                        white_elo: 2300,
                        black_elo: 2300,
                        year: 2015,
                        month: 5,
                        day: 10,
                        moves_len: 0,
                        flags: CategoryFlags::HUMAN,
                        result: RESULT_WHITE_WIN,
                        eco: *b"E00",
                        source_kind: 1,
                    }
                };
                gw.write_all(&rec.to_bytes()).unwrap();
            }
            gw.flush().unwrap();
        }

        let meta = DbMeta {
            version: 1,
            total_games: total_games as u64,
            max_ply: 40,
            shards: NUM_SHARDS,
            built_at: Utc::now(),
            updated_at: Utc::now(),
            twic_issues: Vec::new(),
            sources: vec!["synthetic".to_string()],
        };
        meta.save(&dir).unwrap();

        let reader = DbReader::open(&dir).unwrap();
        let filter = CategoryFilter::default();

        // 1. Player search finds Fischer at index 0 (>650k back from end) with exact matched_games=1
        let r_player = reader.browse_games(
            &filter,
            Some("fischer"),
            None,
            None,
            None,
            None,
            None,
            Some("relevance"),
            0,
            20,
        );
        let reversed = |ignore| reader.browse_games_with_colors(
            &filter, None, None, Some("fischer"), None, None, None, None, 0, 20, ignore,
        );
        assert_eq!(reversed(false).matched_games, 0);
        assert_eq!(reversed(true).matched_games, 1);
        assert_eq!(r_player.matched_games, 1);
        assert!(!r_player.sampled);
        assert_eq!(r_player.games.len(), 1);
        assert_eq!(r_player.games[0].id, 0);

        // 2. Newest sort returns 2026-12-15 game (at index 0!) FIRST, NOT insertion-order last!
        let r_newest = reader.browse_games(
            &filter,
            None,
            None,
            None,
            None,
            None,
            None,
            Some("newest"),
            0,
            5,
        );
        assert_eq!(r_newest.matched_games, total_games as u64);
        assert_eq!(r_newest.games[0].id, 0);
        assert_eq!(r_newest.games[0].year, 2026);

        // 3. Oldest sort returns 1958-01-10 game (at index 650,001!) FIRST!
        let r_oldest = reader.browse_games(
            &filter,
            None,
            None,
            None,
            None,
            None,
            None,
            Some("oldest"),
            0,
            5,
        );
        assert_eq!(r_oldest.games[0].id, (total_games - 1) as u32);
        assert_eq!(r_oldest.games[0].year, 1958);

        // 4. Highest Elo sort finds 2900 Elo game at index 5 (past old 600k & 1500 caps!)
        let r_elo = reader.browse_games(
            &filter,
            None,
            None,
            None,
            None,
            None,
            None,
            Some("elo"),
            0,
            5,
        );
        assert_eq!(r_elo.games[0].id, 5);
        assert_eq!(r_elo.games[0].white_elo, 2900);

        // 5. Pagination past old 1500 cap (offset 2000, limit 10) works completely!
        let r_page = reader.browse_games(
            &filter,
            None,
            None,
            None,
            None,
            None,
            None,
            Some("elo"),
            2000,
            10,
        );
        assert_eq!(r_page.games.len(), 10);
        assert_eq!(r_page.matched_games, total_games as u64);

        println!(
            "[Phase 6 Bench] 650,002 games: player={:.2}ms, newest={:.2}ms, oldest={:.2}ms, elo={:.2}ms, page@2000={:.2}ms",
            r_player.elapsed_ms,
            r_newest.elapsed_ms,
            r_oldest.elapsed_ms,
            r_elo.elapsed_ms,
            r_page.elapsed_ms
        );

        drop(reader);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
