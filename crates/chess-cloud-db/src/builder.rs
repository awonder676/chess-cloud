use crate::categories::classify_game;
use crate::format::{
    game_dedup_hash, load_dedup_set, parse_result_str, shard_for_hash, DbMeta, DirEntry,
    GameRecord, Posting, RawPosting, StringInterner, DIR_ENTRY_SIZE, GAME_RECORD_SIZE, NUM_SHARDS,
    POSTING_SIZE, RAW_POSTING_SIZE, RESULT_BLACK_WIN, RESULT_DRAW, RESULT_UNKNOWN,
    RESULT_WHITE_WIN, SOURCE_CBH, SOURCE_PGN, STRING_IDX_SIZE,
};
use anyhow::{anyhow, Context, Result};
use cbvault::bridge::{convert_parallel, for_each_range, Database, GameRef, GameSink};
use cbvault_format::game::{Eco, GameResult};
use chrono::Utc;
use gigachess::database::parse_movetext_to_moves2;
use gigachess::{Board, Move};
use rayon::prelude::*;
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use tracing::{info, warn};

const START_FEN: &str = "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1";

#[derive(Debug, Clone)]
pub struct BuildOptions {
    pub max_ply: usize,
    pub limit_games: Option<u32>,
    pub threads: usize,
}

impl Default for BuildOptions {
    fn default() -> Self {
        Self {
            max_ply: 40,
            limit_games: None,
            threads: 4,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct BuildStats {
    pub games_indexed: u64,
    pub postings_written: u64,
    pub skipped_deleted_or_setup: u64,
    pub failures: u64,
    pub elapsed_secs: f64,
}

#[derive(Debug, Clone, Default)]
pub struct ImportStats {
    pub games_added: u64,
    pub duplicates_skipped: u64,
    pub parse_errors: u64,
    pub postings_added: u64,
    pub elapsed_secs: f64,
}

fn cbh_result_to_u8(r: GameResult) -> u8 {
    match r {
        GameResult::WhiteWins => RESULT_WHITE_WIN,
        GameResult::Draw => RESULT_DRAW,
        GameResult::BlackWins => RESULT_BLACK_WIN,
        _ => RESULT_UNKNOWN,
    }
}

fn cbh_eco_bytes(eco: Eco) -> [u8; 3] {
    match eco {
        Eco::Code { code, .. } if code < 500 => [
            b'A' + (code / 100) as u8,
            b'0' + ((code % 100) / 10) as u8,
            b'0' + (code % 10) as u8,
        ],
        _ => [0, 0, 0],
    }
}

fn eco_bytes(s: &str) -> [u8; 3] {
    let mut out = [0u8; 3];
    for (i, b) in s.bytes().take(3).enumerate() {
        out[i] = b;
    }
    out
}

struct CbhIndexSink<'a> {
    max_ply: usize,
    games_writer: BufWriter<File>,
    moves_writer: BufWriter<File>,
    dedup_writer: BufWriter<File>,
    interner: StringInterner,
    shard_writers: Vec<BufWriter<File>>,
    next_game_id: u32,
    moves_offset: u64,
    stats: BuildStats,
    last_log: std::time::Instant,
    cancel: Option<&'a AtomicBool>,
    progress_done: Option<&'a std::sync::atomic::AtomicU64>,
}

impl<'a> CbhIndexSink<'a> {
    fn create(
        out_dir: &Path,
        max_ply: usize,
        cancel: Option<&'a AtomicBool>,
        progress_done: Option<&'a std::sync::atomic::AtomicU64>,
    ) -> Result<Self> {
        fs::create_dir_all(out_dir.join("shards"))?;
        let games_writer =
            BufWriter::with_capacity(512 * 1024, File::create(out_dir.join("games.bin"))?);
        let moves_writer =
            BufWriter::with_capacity(1024 * 1024, File::create(out_dir.join("moves.bin"))?);
        let dedup_writer =
            BufWriter::with_capacity(256 * 1024, File::create(out_dir.join("dedup.bin"))?);
        let interner = StringInterner::create(out_dir)?;

        let mut shard_writers = Vec::with_capacity(NUM_SHARDS);
        for i in 0..NUM_SHARDS {
            let p = out_dir.join("shards").join(format!("shard_{i:02x}.raw"));
            shard_writers.push(BufWriter::with_capacity(64 * 1024, File::create(p)?));
        }

        Ok(Self {
            max_ply,
            games_writer,
            moves_writer,
            dedup_writer,
            interner,
            shard_writers,
            next_game_id: 0,
            moves_offset: 0,
            stats: BuildStats::default(),
            last_log: std::time::Instant::now(),
            cancel,
            progress_done,
        })
    }

    fn is_cancelled(&self) -> bool {
        self.cancel
            .map(|c| c.load(Ordering::Relaxed))
            .unwrap_or(false)
    }

    fn flush_all(&mut self) -> Result<()> {
        self.games_writer.flush()?;
        self.moves_writer.flush()?;
        self.dedup_writer.flush()?;
        self.interner.flush()?;
        for sw in &mut self.shard_writers {
            sw.flush()?;
        }
        Ok(())
    }
}

impl GameSink for CbhIndexSink<'_> {
    fn wants_keys(&self) -> bool {
        true
    }

    fn wants_annotations(&self) -> bool {
        false
    }

    fn failed(&mut self, _id: u32, _error: &cbvault::bridge::Error) {
        self.stats.failures += 1;
    }

    fn game(&mut self, game: GameRef<'_>) {
        if self.is_cancelled() {
            return;
        }
        // Skip deleted records, Chess960, or custom-FEN setup games (only standard startpos).
        if game.header.is_deleted() || game.start_fen.is_some() || game.start_chess960 {
            self.stats.skipped_deleted_or_setup += 1;
            return;
        }
        if game.moves.is_empty() || game.keys.len() < 2 {
            self.stats.skipped_deleted_or_setup += 1;
            return;
        }

        let Ok(white_id) = self.interner.intern(game.white) else {
            self.stats.failures += 1;
            return;
        };
        let Ok(black_id) = self.interner.intern(game.black) else {
            self.stats.failures += 1;
            return;
        };
        let Ok(event_id) = self.interner.intern(game.event) else {
            self.stats.failures += 1;
            return;
        };
        let Ok(site_id) = self.interner.intern(game.site) else {
            self.stats.failures += 1;
            return;
        };

        let date = game.header.played_date();
        let year = date.year();
        let month = date.month();
        let day = date.day();
        let result = cbh_result_to_u8(game.header.result());
        let eco = cbh_eco_bytes(game.header.eco());
        let flags = classify_game(game.white, game.black, game.event, game.site, game.source);

        let game_id = self.next_game_id;
        let moves_len = game.moves.len().min(u16::MAX as usize) as u16;
        let rec = GameRecord {
            white_id,
            black_id,
            event_id,
            site_id,
            moves_offset: self.moves_offset,
            white_elo: game.header.white_elo(),
            black_elo: game.header.black_elo(),
            year,
            moves_len,
            flags,
            result,
            eco,
            source_kind: SOURCE_CBH,
            month,
            day,
        };

        if self.games_writer.write_all(&rec.to_bytes()).is_err() {
            self.stats.failures += 1;
            return;
        }

        // Write compact 2-byte moves2 stream.
        for &w in &game.moves[..moves_len as usize] {
            if self.moves_writer.write_all(&w.to_le_bytes()).is_err() {
                self.stats.failures += 1;
                return;
            }
        }
        self.moves_offset += (moves_len as u64) * 2;

        // Write dedup signature.
        let sig = game_dedup_hash(game.white, game.black, year, result, game.moves);
        let _ = self.dedup_writer.write_all(&sig.to_le_bytes());

        // Write position postings up to max_ply.
        let index_plies = game.moves.len().min(self.max_ply).min(game.keys.len() - 1);
        for ply in 0..index_plies {
            let z = game.keys[ply];
            let shard = shard_for_hash(z);
            let rp = RawPosting {
                zobrist: z,
                game_id,
                move_word: game.moves[ply],
            };
            let _ = self.shard_writers[shard].write_all(&rp.to_bytes());
        }
        self.stats.postings_written += index_plies as u64;
        self.stats.games_indexed += 1;
        if let Some(p) = self.progress_done {
            p.fetch_add(1, Ordering::Relaxed);
        }
        self.next_game_id += 1;

        if self.stats.games_indexed % 250_000 == 0
            || self.last_log.elapsed().as_secs() >= 10
        {
            info!(
                games = self.stats.games_indexed,
                postings = self.stats.postings_written,
                "Indexing ChessBase database..."
            );
            self.last_log = std::time::Instant::now();
        }
    }
}

/// Build a fresh Zobrist position & opening-tree index directly from a ChessBase `.cbh`/`.2cbh` database (read-only).
pub fn build_from_cbh(cbh_path: &Path, out_dir: &Path, opts: &BuildOptions) -> Result<BuildStats> {
    build_from_cbh_cancellable(cbh_path, out_dir, opts, None)
}

/// Cancellable variant of `build_from_cbh`. Checks `cancel` during record ingestion and shard compaction.
pub fn build_from_cbh_cancellable(
    cbh_path: &Path,
    out_dir: &Path,
    opts: &BuildOptions,
    cancel: Option<&AtomicBool>,
) -> Result<BuildStats> {
    build_from_cbh_with_progress(cbh_path, out_dir, opts, cancel, None, None)
}

/// Cancellable variant of `build_from_cbh` with live atomic progress counters (`progress_done`, `progress_total`).
pub fn build_from_cbh_with_progress(
    cbh_path: &Path,
    out_dir: &Path,
    opts: &BuildOptions,
    cancel: Option<&AtomicBool>,
    progress_done: Option<&std::sync::atomic::AtomicU64>,
    progress_total: Option<&std::sync::atomic::AtomicU64>,
) -> Result<BuildStats> {
    let t0 = std::time::Instant::now();
    if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
        return Err(anyhow!("cancelled"));
    }
    let db = Database::open(cbh_path)
        .with_context(|| format!("failed to open ChessBase database {}", cbh_path.display()))?;
    let expected_total = opts.limit_games.map(|l| l.min(db.records())).unwrap_or(db.records());
    if let Some(pt) = progress_total {
        pt.store(expected_total as u64, Ordering::Relaxed);
    }
    info!(
        path = %cbh_path.display(),
        records = db.records(),
        max_ply = opts.max_ply,
        limit = ?opts.limit_games,
        "Starting direct CBH index build"
    );

    let mut sink = CbhIndexSink::create(out_dir, opts.max_ply, cancel, progress_done)?;
    if let Some(limit) = opts.limit_games {
        let end = limit.min(db.records());
        for_each_range(&db, 1, end, &mut sink)?;
    } else if cancel.is_some() && db.records() > 32_768 {
        // Process in chunks when cancellation is enabled so long multi-million-game builds stop promptly.
        let total = db.records();
        let chunk = 32_768u32;
        let mut start = 1u32;
        while start <= total {
            if sink.is_cancelled() {
                return Err(anyhow!("cancelled"));
            }
            let end = start.saturating_add(chunk - 1).min(total);
            for_each_range(&db, start, end, &mut sink)?;
            start = end.saturating_add(1);
        }
    } else {
        convert_parallel(&db, &mut sink, opts.threads.max(1), 8192)?;
    }
    if sink.is_cancelled() {
        return Err(anyhow!("cancelled"));
    }
    sink.flush_all()?;

    info!(
        games = sink.stats.games_indexed,
        postings = sink.stats.postings_written,
        "Compacting 256 Zobrist shards in parallel..."
    );
    compact_all_shards_cancellable(out_dir, None, cancel)?;

    let now = Utc::now();
    let meta = DbMeta {
        version: 1,
        total_games: sink.stats.games_indexed,
        max_ply: opts.max_ply,
        shards: NUM_SHARDS,
        built_at: now,
        updated_at: now,
        twic_issues: Vec::new(),
        sources: vec![cbh_path.display().to_string()],
    };
    meta.save(out_dir)?;

    sink.stats.elapsed_secs = t0.elapsed().as_secs_f64();
    Ok(sink.stats)
}

/// Sort `.raw` postings (and merge with any existing `.dir`/`.post` if present) into compacted `.dir` + `.post`.
pub fn compact_all_shards(out_dir: &Path, only_shards: Option<&HashSet<usize>>) -> Result<()> {
    compact_all_shards_cancellable(out_dir, only_shards, None)
}

pub fn compact_all_shards_cancellable(
    out_dir: &Path,
    only_shards: Option<&HashSet<usize>>,
    cancel: Option<&AtomicBool>,
) -> Result<()> {
    let shard_ids: Vec<usize> = match only_shards {
        Some(set) => set.iter().copied().collect(),
        None => (0..NUM_SHARDS).collect(),
    };

    shard_ids.par_iter().try_for_each(|&i| -> Result<()> {
        if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
            return Err(anyhow!("cancelled"));
        }
        compact_one_shard(out_dir, i)
    })
}

fn compact_one_shard(out_dir: &Path, shard: usize) -> Result<()> {
    let shards_dir = out_dir.join("shards");
    let raw_path = shards_dir.join(format!("shard_{shard:02x}.raw"));
    let dir_path = shards_dir.join(format!("shard_{shard:02x}.dir"));
    let post_path = shards_dir.join(format!("shard_{shard:02x}.post"));

    let mut entries: Vec<RawPosting> = Vec::new();

    // If an existing compacted shard exists (incremental update), load it first.
    if dir_path.exists() && post_path.exists() {
        let dir_bytes = fs::read(&dir_path)?;
        let post_bytes = fs::read(&post_path)?;
        let d_count = dir_bytes.len() / DIR_ENTRY_SIZE;
        entries.reserve(post_bytes.len() / POSTING_SIZE);
        for i in 0..d_count {
            let de = DirEntry::from_bytes(&dir_bytes[i * DIR_ENTRY_SIZE..(i + 1) * DIR_ENTRY_SIZE]);
            let start = de.postings_offset as usize;
            for j in 0..de.count as usize {
                let p_off = start + j * POSTING_SIZE;
                if p_off + POSTING_SIZE <= post_bytes.len() {
                    let p = Posting::from_bytes(&post_bytes[p_off..p_off + POSTING_SIZE]);
                    entries.push(RawPosting {
                        zobrist: de.zobrist,
                        game_id: p.game_id,
                        move_word: p.move_word,
                    });
                }
            }
        }
    }

    // Append new raw postings.
    if raw_path.exists() {
        let raw_bytes = fs::read(&raw_path)?;
        let count = raw_bytes.len() / RAW_POSTING_SIZE;
        entries.reserve(count);
        for i in 0..count {
            let off = i * RAW_POSTING_SIZE;
            entries.push(RawPosting::from_bytes(&raw_bytes[off..off + RAW_POSTING_SIZE]));
        }
    }

    entries.sort_unstable();

    let mut dir_w = BufWriter::with_capacity(64 * 1024, File::create(&dir_path)?);
    let mut post_w = BufWriter::with_capacity(256 * 1024, File::create(&post_path)?);

    let mut post_byte_offset = 0u64;
    let mut i = 0;
    while i < entries.len() {
        let z = entries[i].zobrist;
        let start_i = i;
        while i < entries.len() && entries[i].zobrist == z {
            let p = Posting {
                game_id: entries[i].game_id,
                move_word: entries[i].move_word,
            };
            post_w.write_all(&p.to_bytes())?;
            i += 1;
        }
        let count = (i - start_i) as u32;
        let de = DirEntry {
            zobrist: z,
            postings_offset: post_byte_offset,
            count,
        };
        dir_w.write_all(&de.to_bytes())?;
        post_byte_offset += (count as u64) * (POSTING_SIZE as u64);
    }

    dir_w.flush()?;
    post_w.flush()?;
    if raw_path.exists() {
        let _ = fs::remove_file(&raw_path);
    }
    Ok(())
}

/// Incrementally import a `.pgn` file into an existing (or brand-new) index with deduplication.
pub fn import_pgn_file(
    pgn_path: &Path,
    out_dir: &Path,
    max_ply: usize,
    extra_flags: u8,
    source_label: Option<&str>,
) -> Result<ImportStats> {
    import_pgn_file_cancellable(pgn_path, out_dir, max_ply, extra_flags, source_label, None)
}

/// Cancellable variant of `import_pgn_file`.
pub fn import_pgn_file_cancellable(
    pgn_path: &Path,
    out_dir: &Path,
    max_ply: usize,
    extra_flags: u8,
    source_label: Option<&str>,
    cancel: Option<&AtomicBool>,
) -> Result<ImportStats> {
    let file = File::open(pgn_path)
        .with_context(|| format!("failed to open PGN file {}", pgn_path.display()))?;
    let label = source_label
        .map(ToString::to_string)
        .unwrap_or_else(|| pgn_path.display().to_string());
    import_pgn_reader_cancellable(
        BufReader::with_capacity(256 * 1024, file),
        out_dir,
        max_ply,
        extra_flags,
        &label,
        cancel,
    )
}

#[derive(Default)]
struct PgnHeaders {
    white: String,
    black: String,
    event: String,
    site: String,
    date: String,
    result: String,
    eco: String,
    fen: String,
    white_elo: u16,
    black_elo: u16,
}

fn parse_header_line(line: &str) -> Option<(&str, &str)> {
    let trimmed = line.trim();
    if !trimmed.starts_with('[') || !trimmed.ends_with(']') {
        return None;
    }
    let inner = &trimmed[1..trimmed.len() - 1];
    let space = inner.find(' ')?;
    let key = inner[..space].trim();
    let val = inner[space + 1..].trim();
    let val = val.strip_prefix('"').unwrap_or(val);
    let val = val.strip_suffix('"').unwrap_or(val);
    Some((key, val))
}

fn parse_pgn_date(s: &str) -> (u16, u8, u8) {
    let mut parts = s.split('.');
    let y = parts.next().and_then(|p| p.parse::<u16>().ok()).unwrap_or(0);
    let m = parts.next().and_then(|p| p.parse::<u8>().ok()).unwrap_or(0);
    let d = parts.next().and_then(|p| p.parse::<u8>().ok()).unwrap_or(0);
    (y, m, d)
}

/// Incrementally import PGN games from any buffered reader (file, extracted TWIC zip, etc.) with deduplication.
pub fn import_pgn_reader<R: BufRead>(
    reader: R,
    out_dir: &Path,
    max_ply: usize,
    extra_flags: u8,
    source_label: &str,
) -> Result<ImportStats> {
    import_pgn_reader_cancellable(reader, out_dir, max_ply, extra_flags, source_label, None)
}

/// Cancellable variant of `import_pgn_reader`.
pub fn import_pgn_reader_cancellable<R: BufRead>(
    mut reader: R,
    out_dir: &Path,
    max_ply: usize,
    extra_flags: u8,
    source_label: &str,
    cancel: Option<&AtomicBool>,
) -> Result<ImportStats> {
    let t0 = std::time::Instant::now();
    if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
        return Err(anyhow!("cancelled"));
    }
    fs::create_dir_all(out_dir.join("shards"))?;

    let mut meta = DbMeta::load(out_dir).unwrap_or_else(|_| {
        let now = Utc::now();
        DbMeta {
            version: 1,
            total_games: 0,
            max_ply,
            shards: NUM_SHARDS,
            built_at: now,
            updated_at: now,
            twic_issues: Vec::new(),
            sources: Vec::new(),
        }
    });

    let mut dedup = load_dedup_set(out_dir)?;
    let mut interner = StringInterner::open_append(out_dir)?;

    let mut games_file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(out_dir.join("games.bin"))?;
    let games_bytes_len = games_file.seek(SeekFrom::End(0))?;
    let mut next_game_id = (games_bytes_len / GAME_RECORD_SIZE as u64) as u32;
    let mut games_writer = BufWriter::with_capacity(256 * 1024, games_file);

    let mut moves_file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(out_dir.join("moves.bin"))?;
    let mut moves_offset = moves_file.seek(SeekFrom::End(0))?;
    let mut moves_writer = BufWriter::with_capacity(512 * 1024, moves_file);

    let mut dedup_writer = BufWriter::with_capacity(
        128 * 1024,
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(out_dir.join("dedup.bin"))?,
    );

    let mut shard_writers: Vec<Option<BufWriter<File>>> = (0..NUM_SHARDS).map(|_| None).collect();
    let mut touched_shards = HashSet::new();
    let mut stats = ImportStats::default();

    let mut headers = PgnHeaders::default();
    let mut movetext = String::new();
    let mut in_moves = false;
    let mut line = String::new();

    let mut flush_game = |headers: &mut PgnHeaders,
                          movetext: &mut String,
                          stats: &mut ImportStats|
     -> Result<()> {
        if movetext.trim().is_empty() {
            *headers = PgnHeaders::default();
            movetext.clear();
            return Ok(());
        }
        // Only index standard-startpos games for the opening tree.
        if !headers.fen.is_empty() && headers.fen != START_FEN {
            *headers = PgnHeaders::default();
            movetext.clear();
            return Ok(());
        }

        let moves2_bytes = match parse_movetext_to_moves2(START_FEN, movetext) {
            Ok(b) if !b.is_empty() => b,
            Ok(_) => {
                *headers = PgnHeaders::default();
                movetext.clear();
                return Ok(());
            }
            Err(_) => {
                stats.parse_errors += 1;
                *headers = PgnHeaders::default();
                movetext.clear();
                return Ok(());
            }
        };

        let words: Vec<u16> = moves2_bytes
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();

        let (year, month, day) = parse_pgn_date(&headers.date);
        let result = parse_result_str(&headers.result);
        let sig = game_dedup_hash(&headers.white, &headers.black, year, result, &words);
        if !dedup.insert(sig) {
            stats.duplicates_skipped += 1;
            *headers = PgnHeaders::default();
            movetext.clear();
            return Ok(());
        }

        let mut board = Board::startpos();
        let index_plies = words.len().min(meta.max_ply);
        let mut ply_hashes: Vec<u64> = Vec::with_capacity(index_plies);
        let mut replay_ok = true;
        for &w in &words[..index_plies] {
            ply_hashes.push(board.zobrist());
            if board.play(Move::from_word(w)).is_err() {
                replay_ok = false;
                break;
            }
        }
        if !replay_ok {
            stats.parse_errors += 1;
            *headers = PgnHeaders::default();
            movetext.clear();
            return Ok(());
        }

        let white_id = interner.intern(&headers.white)?;
        let black_id = interner.intern(&headers.black)?;
        let event_id = interner.intern(&headers.event)?;
        let site_id = interner.intern(&headers.site)?;
        let flags = classify_game(
            &headers.white,
            &headers.black,
            &headers.event,
            &headers.site,
            source_label,
        ) | extra_flags;

        let game_id = next_game_id;
        let moves_len = words.len().min(u16::MAX as usize) as u16;
        let rec = GameRecord {
            white_id,
            black_id,
            event_id,
            site_id,
            moves_offset,
            white_elo: headers.white_elo,
            black_elo: headers.black_elo,
            year,
            moves_len,
            flags,
            result,
            eco: eco_bytes(&headers.eco),
            source_kind: SOURCE_PGN,
            month,
            day,
        };

        games_writer.write_all(&rec.to_bytes())?;
        moves_writer.write_all(&moves2_bytes[..(moves_len as usize) * 2])?;
        moves_offset += (moves_len as u64) * 2;
        dedup_writer.write_all(&sig.to_le_bytes())?;

        for (ply, &z) in ply_hashes.iter().enumerate() {
            let shard = shard_for_hash(z);
            touched_shards.insert(shard);
            if shard_writers[shard].is_none() {
                let p = out_dir.join("shards").join(format!("shard_{shard:02x}.raw"));
                shard_writers[shard] = Some(BufWriter::with_capacity(
                    32 * 1024,
                    OpenOptions::new().create(true).append(true).open(p)?,
                ));
            }
            let rp = RawPosting {
                zobrist: z,
                game_id,
                move_word: words[ply],
            };
            shard_writers[shard]
                .as_mut()
                .unwrap()
                .write_all(&rp.to_bytes())?;
            stats.postings_added += 1;
        }

        next_game_id += 1;
        stats.games_added += 1;
        *headers = PgnHeaders::default();
        movetext.clear();
        Ok(())
    };

    loop {
        if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
            return Err(anyhow!("cancelled"));
        }
        line.clear();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if in_moves {
                flush_game(&mut headers, &mut movetext, &mut stats)?;
                in_moves = false;
            }
            if let Some((k, v)) = parse_header_line(trimmed) {
                match k {
                    "White" => headers.white = v.to_string(),
                    "Black" => headers.black = v.to_string(),
                    "Event" => headers.event = v.to_string(),
                    "Site" => headers.site = v.to_string(),
                    "Date" => headers.date = v.to_string(),
                    "Result" => headers.result = v.to_string(),
                    "ECO" => headers.eco = v.to_string(),
                    "FEN" => headers.fen = v.to_string(),
                    "WhiteElo" => headers.white_elo = v.parse().unwrap_or(0),
                    "BlackElo" => headers.black_elo = v.parse().unwrap_or(0),
                    _ => {}
                }
            }
        } else if !trimmed.is_empty() {
            in_moves = true;
            movetext.push_str(trimmed);
            movetext.push(' ');
        }
    }
    if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
        return Err(anyhow!("cancelled"));
    }
    if in_moves {
        flush_game(&mut headers, &mut movetext, &mut stats)?;
    }

    games_writer.flush()?;
    moves_writer.flush()?;
    dedup_writer.flush()?;
    interner.flush()?;
    for sw in shard_writers.iter_mut().flatten() {
        sw.flush()?;
    }

    if !touched_shards.is_empty() {
        info!(
            touched = touched_shards.len(),
            added = stats.games_added,
            "Compacting updated shards..."
        );
        compact_all_shards_cancellable(out_dir, Some(&touched_shards), cancel)?;
    }

    meta.total_games = next_game_id as u64;
    meta.updated_at = Utc::now();
    if !meta.sources.iter().any(|s| s == source_label) {
        meta.sources.push(source_label.to_string());
    }
    meta.save(out_dir)?;

    stats.elapsed_secs = t0.elapsed().as_secs_f64();
    Ok(stats)
}

/// Re-compute the 1-byte category bitmask across all indexed games in-place (no move re-indexing needed).
pub fn retag_categories(out_dir: &Path) -> Result<u64> {
    let games_path = out_dir.join("games.bin");
    let strings_bin = fs::read(out_dir.join("strings.bin"))?;
    let strings_idx = fs::read(out_dir.join("strings.idx"))?;
    let mut games_bytes = fs::read(&games_path)?;
    if games_bytes.len() % GAME_RECORD_SIZE != 0 {
        return Err(anyhow!("corrupt games.bin size"));
    }

    let get_str = |id: u32| -> &str {
        let off = (id as usize) * STRING_IDX_SIZE;
        if off + STRING_IDX_SIZE > strings_idx.len() {
            return "";
        }
        let s_off = u64::from_le_bytes(strings_idx[off..off + 8].try_into().unwrap()) as usize;
        let s_len = u32::from_le_bytes(strings_idx[off + 8..off + 12].try_into().unwrap()) as usize;
        if s_off + s_len <= strings_bin.len() {
            std::str::from_utf8(&strings_bin[s_off..s_off + s_len]).unwrap_or("")
        } else {
            ""
        }
    };

    let count = games_bytes.len() / GAME_RECORD_SIZE;
    games_bytes
        .par_chunks_exact_mut(GAME_RECORD_SIZE)
        .for_each(|chunk| {
            let mut rec = GameRecord::from_bytes(chunk);
            let w = get_str(rec.white_id);
            let b = get_str(rec.black_id);
            let e = get_str(rec.event_id);
            let s = get_str(rec.site_id);
            rec.flags = classify_game(w, b, e, s, "");
            chunk[32] = rec.flags;
        });

    let mut f = File::create(&games_path)?;
    f.write_all(&games_bytes)?;
    f.flush()?;

    // Keep unused warn happy if any
    let _ = warn_if_zero(count as u64);
    Ok(count as u64)
}

fn warn_if_zero(count: u64) -> u64 {
    if count == 0 {
        warn!("retag_categories ran on an empty database");
    }
    count
}

/// Export a ChessBase `.cbh`/`.2cbh` database (read-only) to full annotated PGN (including variations, comments, NAGs).
pub fn export_cbh_to_pgn(cbh_path: &Path, out_pgn: &Path) -> Result<u64> {
    if let Some(parent) = out_pgn.parent() {
        fs::create_dir_all(parent)?;
    }
    let file = File::create(out_pgn)
        .with_context(|| format!("failed to create PGN output {}", out_pgn.display()))?;
    let mut writer = BufWriter::with_capacity(256 * 1024, file);
    let stem = cbvault::stem_of(cbh_path);
    let stats = cbvault::pgn::export_parallel(
        &stem,
        &mut writer,
        2,
        cbvault::pgn::DEFAULT_BATCH,
        100,
    )
    .map_err(|e| anyhow!("cbvault export failed for {}: {e}", cbh_path.display()))?;
    writer.flush()?;
    Ok(stats.games)
}
