//! Adding games to a database, and merging its recent index into the big one.
//!
//! Games, moves, names and fingerprints are only ever added at the end of their files, and new
//! positions go to a small recent index. `meta.json` says how much of each file counts and is
//! replaced last, in one step. Until then nothing has changed for a reader: a crash, a full disk
//! or a cancelled import leaves the previous version, and the next update writes over the rest.

use crate::builder::{eco_bytes, parse_header_line, parse_pgn_date, ImportStats};
use crate::categories::classify_game;
use crate::format::{
    game_dedup_hash, parse_result_str, DbMeta, GameRecord, Parts, RawPosting, DB_VERSION,
    GAME_RECORD_SIZE, NUM_SHARDS, SOURCE_PGN, STRING_IDX_SIZE,
};
use crate::index::{merge, read_index, read_run, IndexWriter, Source, EXTENSIONS, SHARDS};
use anyhow::{anyhow, bail, Context, Result};
use chrono::Utc;
use gigachess::database::parse_movetext_to_moves2;
use gigachess::{Board, Move};
use memmap2::{Mmap, MmapOptions};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use tracing::{info, warn};

const START_FEN: &str = "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1";
/// Games read before they are checked and stored together.
const BATCH_GAMES: usize = 20_000;
/// Postings sorted in memory (64 MB) before they move to a temporary file.
const RUN_POSTINGS: usize = 4_000_000;
/// Held by readers while they use a database, so files they still need are not removed.
const OPEN_LOCK: &str = "open.lock";
/// Which games the database already has, one 8-byte fingerprint each. Before the first update,
/// and in every ChessBase import, it is a file called `dedup.bin`.
const FINGERPRINTS: &str = "fingerprints.bin";
const OLD_FINGERPRINTS: &str = "dedup.bin";
const OLD_VERSIONS_NOTE: &str = "This folder keeps older versions of Talon from importing games \
into this database. They do not know about its recent index and would drop it.\r\n";
/// Held while a database is being changed, so two updates cannot mix.
const UPDATE_LOCK: &str = "update.lock";

fn lock_file(dir: &Path, name: &str) -> std::io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(name))
}

/// `None` on a read-only folder, where nothing can be removed either.
pub(crate) fn hold_open(dir: &Path) -> Option<File> {
    let file = lock_file(dir, OPEN_LOCK).ok()?;
    file.lock_shared().ok()?;
    Some(file)
}

fn start_update(dir: &Path) -> Result<File> {
    let file = lock_file(dir, UPDATE_LOCK)
        .with_context(|| format!("cannot write to {}", dir.display()))?;
    file.try_lock()
        .map_err(|_| anyhow!("This database is already being updated. Try again when that is done."))?;
    Ok(file)
}

fn check(cancel: Option<&AtomicBool>) -> Result<()> {
    if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
        bail!("cancelled");
    }
    Ok(())
}

/// Maps the part of a file that counts.
pub(crate) fn map_len(path: &Path, len: u64) -> Result<Mmap> {
    let file = File::open(path).with_context(|| format!("failed to open {}", path.display()))?;
    if file.metadata()?.len() < len {
        bail!("{} is incomplete", path.display());
    }
    // Safety: updates only write past the length that `meta.json` gave to readers.
    unsafe { MmapOptions::new().len(len as usize).map(&file) }
        .with_context(|| format!("failed to map {}", path.display()))
}

/// Keeps versions of Talon from before the recent index from changing the database. They never
/// look at its version, but the first file they need is `dedup.bin`. With a folder in its place
/// they stop there, before writing anything, and can still open and search the database.
///
/// Runs at the start of every update and finishes whatever an earlier one left undone.
fn block_old_versions(dir: &Path) -> Result<()> {
    let (old, new) = (dir.join(OLD_FINGERPRINTS), dir.join(FINGERPRINTS));
    if old.is_file() {
        if new.is_file() {
            // Only an old version, let in by an update that stopped right here, makes a second one.
            fs::remove_file(&old)?;
        } else {
            fs::rename(&old, &new)
                .with_context(|| format!("failed to rename {}", old.display()))?;
        }
    }
    if !old.is_dir() {
        fs::create_dir(&old)?;
    }
    // Programs that copy or zip a database can leave out an empty folder.
    let note = old.join("README.txt");
    if !note.is_file() {
        fs::write(note, OLD_VERSIONS_NOTE)?;
    }
    Ok(())
}

/// Undoes that for a ChessBase import, which starts the database over in the old layout.
pub(crate) fn unblock_old_versions(dir: &Path) -> Result<()> {
    if dir.join(OLD_FINGERPRINTS).is_dir() {
        fs::remove_dir_all(dir.join(OLD_FINGERPRINTS))?;
        let _ = fs::remove_file(dir.join(FINGERPRINTS));
    }
    Ok(())
}

/// Works out the lengths for a database from before they were recorded.
fn measure(dir: &Path, total_games: u64) -> Result<Parts> {
    let len = |name: &str| fs::metadata(dir.join(name)).map(|m| m.len()).unwrap_or(0);
    let games = total_games.min(len("games.bin") / GAME_RECORD_SIZE as u64);
    let strings = len("strings.idx") / STRING_IDX_SIZE as u64;
    let last = |name: &str, count: u64, size: usize| -> Result<Option<Vec<u8>>> {
        if count == 0 {
            return Ok(None);
        }
        let all = map_len(&dir.join(name), count * size as u64)?;
        Ok(Some(all[all.len() - size..].to_vec()))
    };
    let moves_bytes = last("games.bin", games, GAME_RECORD_SIZE)?.map_or(0, |b| {
        let rec = GameRecord::from_bytes(&b);
        rec.moves_offset + rec.moves_len as u64 * 2
    });
    let strings_bytes = last("strings.idx", strings, STRING_IDX_SIZE)?.map_or(0, |b| {
        u64::from_le_bytes(b[..8].try_into().unwrap())
            + u32::from_le_bytes(b[8..12].try_into().unwrap()) as u64
    });
    Ok(Parts {
        games,
        moves_bytes,
        strings,
        strings_bytes,
        fingerprints: len(FINGERPRINTS) / 8,
        big: SHARDS.to_string(),
        big_games: games,
        recent: None,
    })
}

/// Continues a file at the length that counts, over anything a stopped update left there.
fn append_at(path: &Path, len: u64) -> Result<BufWriter<File>> {
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .with_context(|| format!("failed to open {}", path.display()))?;
    file.seek(SeekFrom::Start(len))?;
    Ok(BufWriter::with_capacity(256 * 1024, file))
}

fn save_file(mut writer: BufWriter<File>) -> Result<()> {
    writer.flush()?;
    writer.get_ref().sync_all()?;
    Ok(())
}

/// Removes files the database no longer refers to, unless something still has it open.
fn remove_unused(dir: &Path) {
    let Ok(lock) = lock_file(dir, OPEN_LOCK) else {
        return;
    };
    if lock.try_lock().is_err() {
        return;
    }
    let Some(parts) = DbMeta::load(dir).ok().and_then(|m| m.parts) else {
        return;
    };
    let Ok(files) = fs::read_dir(dir) else { return };
    for path in files.flatten().map(|f| f.path()) {
        let (Some(stem), Some(ext)) = (
            path.file_stem().and_then(|s| s.to_str()),
            path.extension().and_then(|s| s.to_str()),
        ) else {
            continue;
        };
        let ours = stem.starts_with("big-") || stem.starts_with("recent-");
        let used = stem == parts.big || Some(stem) == parts.recent.as_deref();
        if ext == "run" || (ours && !used && EXTENSIONS.contains(&ext)) {
            let _ = fs::remove_file(&path);
        }
    }
    if parts.big != SHARDS {
        for id in 0..NUM_SHARDS {
            for ext in ["dir", "post", "raw"] {
                let _ = fs::remove_file(dir.join(SHARDS).join(format!("shard_{id:02x}.{ext}")));
            }
        }
        // Only goes if nothing else is in it.
        let _ = fs::remove_dir(dir.join(SHARDS));
    }
}

/// Removes leftovers of earlier updates. Does nothing while the database is open or in use.
pub fn clean_up(dir: &Path) {
    // A database that was never updated has nothing to remove.
    if DbMeta::load(dir).is_ok_and(|m| m.parts.is_some()) {
        if let Ok(_update) = start_update(dir) {
            remove_unused(dir);
        }
    }
}

#[derive(Default)]
struct PgnGame {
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
    movetext: String,
}

/// A game ready to be stored.
struct Parsed {
    game: PgnGame,
    moves: Vec<u8>,
    /// Position before each indexed move.
    hashes: Vec<u64>,
    date: (u16, u8, u8),
    result: u8,
    fingerprint: u64,
}

/// `Ok(None)` is a game that does not belong in the index, such as one from a set-up position.
fn parse_game(game: PgnGame, max_ply: usize) -> Result<Option<Parsed>> {
    if !game.fen.is_empty() && game.fen != START_FEN {
        return Ok(None);
    }
    let mut moves =
        parse_movetext_to_moves2(START_FEN, &game.movetext).map_err(|e| anyhow!("{e}"))?;
    if moves.is_empty() {
        return Ok(None);
    }
    let words: Vec<u16> = moves
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    let date = parse_pgn_date(&game.date);
    let result = parse_result_str(&game.result);
    let fingerprint = game_dedup_hash(&game.white, &game.black, date.0, result, &words);
    let mut board = Board::startpos();
    let mut hashes = Vec::with_capacity(words.len().min(max_ply));
    for &word in words.iter().take(max_ply) {
        hashes.push(board.zobrist());
        board
            .play(Move::from_word(word))
            .map_err(|_| anyhow!("illegal move"))?;
    }
    moves.truncate(u16::MAX as usize * 2);
    Ok(Some(Parsed {
        game,
        moves,
        hashes,
        date,
        result,
        fingerprint,
    }))
}

/// Reads up to `limit` games.
fn read_games<R: BufRead>(reader: &mut R, next: &mut PgnGame, limit: usize) -> Result<Vec<PgnGame>> {
    let mut games = Vec::new();
    let mut line = String::new();
    while games.len() < limit {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            if !next.movetext.is_empty() {
                games.push(std::mem::take(next));
            }
            break;
        }
        let text = line.trim();
        if text.starts_with('[') && text.ends_with(']') {
            if !next.movetext.is_empty() {
                games.push(std::mem::take(next));
            }
            let Some((key, value)) = parse_header_line(text) else {
                continue;
            };
            let field = match key {
                "White" => &mut next.white,
                "Black" => &mut next.black,
                "Event" => &mut next.event,
                "Site" => &mut next.site,
                "Date" => &mut next.date,
                "Result" => &mut next.result,
                "ECO" => &mut next.eco,
                "FEN" => &mut next.fen,
                "WhiteElo" => {
                    next.white_elo = value.parse().unwrap_or(0);
                    continue;
                }
                "BlackElo" => {
                    next.black_elo = value.parse().unwrap_or(0);
                    continue;
                }
                _ => continue,
            };
            *field = value.to_string();
        } else if !text.is_empty() {
            next.movetext.push_str(text);
            next.movetext.push(' ');
        }
    }
    Ok(games)
}

/// Which of `wanted` the database already has. Reading the whole list takes a few hundredths of
/// a second; keeping it in memory would take 300 MB for 17 million games.
fn known_fingerprints(dir: &Path, count: u64, wanted: &HashSet<u64>) -> Result<HashSet<u64>> {
    if count == 0 || wanted.is_empty() {
        return Ok(HashSet::new());
    }
    let all = map_len(&dir.join(FINGERPRINTS), count * 8)?;
    Ok(all
        .par_chunks(1 << 20)
        .flat_map_iter(|part| {
            part.chunks_exact(8)
                .map(|b| u64::from_le_bytes(b.try_into().unwrap()))
                .filter(|f| wanted.contains(f))
        })
        .collect())
}

/// Ids of the names the database already has.
fn known_strings(dir: &Path, parts: &Parts, wanted: &HashSet<&str>) -> Result<HashMap<String, u32>> {
    if parts.strings == 0 || wanted.is_empty() {
        return Ok(HashMap::new());
    }
    let index = map_len(&dir.join("strings.idx"), parts.strings * STRING_IDX_SIZE as u64)?;
    let text = map_len(&dir.join("strings.bin"), parts.strings_bytes)?;
    Ok(index
        .par_chunks_exact(STRING_IDX_SIZE)
        .enumerate()
        .filter_map(|(id, b)| {
            let start = u64::from_le_bytes(b[..8].try_into().unwrap()) as usize;
            let len = u32::from_le_bytes(b[8..12].try_into().unwrap()) as usize;
            let name = std::str::from_utf8(text.get(start..start + len)?).ok()?;
            wanted.contains(name).then(|| (name.to_string(), id as u32))
        })
        .collect())
}

/// Sorted postings, partly in temporary files when there are many.
#[derive(Default)]
struct Runs {
    current: Vec<RawPosting>,
    files: Vec<PathBuf>,
}

impl Runs {
    fn push(&mut self, dir: &Path, posting: RawPosting) -> Result<()> {
        self.current.push(posting);
        if self.current.len() < RUN_POSTINGS {
            return Ok(());
        }
        self.current.par_sort_unstable();
        let path = dir.join(format!("update-{}.run", self.files.len()));
        let mut file = BufWriter::with_capacity(1 << 20, File::create(&path)?);
        for p in self.current.drain(..) {
            file.write_all(&p.to_bytes())?;
        }
        file.flush()?;
        self.files.push(path);
        Ok(())
    }

    /// Writes one index from these postings and an older one.
    fn write_index(
        mut self,
        dir: &Path,
        name: &str,
        older: Option<&str>,
        cancel: Option<&AtomicBool>,
    ) -> Result<()> {
        self.current.par_sort_unstable();
        let mut sources: Vec<Source> = vec![Box::new(self.current.iter().copied().map(Ok))];
        for path in &self.files {
            sources.push(read_run(path)?);
        }
        if let Some(older) = older {
            sources.extend(read_index(dir, older)?);
        }
        write_index(dir, name, sources, cancel)
    }
}

fn write_index(
    dir: &Path,
    name: &str,
    sources: Vec<Source>,
    cancel: Option<&AtomicBool>,
) -> Result<()> {
    let mut writer = IndexWriter::create(dir, name)?;
    let mut count = 0u64;
    merge(sources, |posting| {
        count += 1;
        if count % (1 << 20) == 0 {
            check(cancel)?;
        }
        writer.push(posting)
    })?;
    check(cancel)?;
    writer.finish()
}

/// Adds the games of a PGN to a database, creating it if needed. Games it already has are
/// skipped. Programs that have the database open keep working and see the new games once they
/// open it again.
pub fn import_pgn_reader_cancellable<R: BufRead>(
    reader: R,
    dir: &Path,
    max_ply: usize,
    extra_flags: u8,
    source_label: &str,
    cancel: Option<&AtomicBool>,
) -> Result<ImportStats> {
    update(reader, dir, max_ply, extra_flags, source_label, None, cancel)
}

/// Adds a TWIC issue and remembers its number, in one step.
pub(crate) fn import_twic<R: BufRead>(
    reader: R,
    dir: &Path,
    max_ply: usize,
    issue: u32,
    cancel: Option<&AtomicBool>,
) -> Result<ImportStats> {
    update(reader, dir, max_ply, 0, &format!("TWIC {issue}"), Some(issue), cancel)
}

fn update<R: BufRead>(
    reader: R,
    dir: &Path,
    max_ply: usize,
    extra_flags: u8,
    source_label: &str,
    twic_issue: Option<u32>,
    cancel: Option<&AtomicBool>,
) -> Result<ImportStats> {
    check(cancel)?;
    fs::create_dir_all(dir)?;
    let _update = start_update(dir)?;
    let result = import(reader, dir, max_ply, extra_flags, source_label, twic_issue, cancel);
    remove_unused(dir);
    result
}

fn import<R: BufRead>(
    mut reader: R,
    dir: &Path,
    max_ply: usize,
    extra_flags: u8,
    source_label: &str,
    twic_issue: Option<u32>,
    cancel: Option<&AtomicBool>,
) -> Result<ImportStats> {
    let started = std::time::Instant::now();
    let is_new = !dir.join("meta.json").is_file();
    let mut meta = if is_new {
        let now = Utc::now();
        DbMeta {
            version: DB_VERSION,
            total_games: 0,
            max_ply,
            shards: NUM_SHARDS,
            built_at: now,
            updated_at: now,
            twic_issues: Vec::new(),
            sources: Vec::new(),
            parts: Some(Parts::default()),
        }
    } else {
        DbMeta::load(dir)?
    };
    block_old_versions(dir)?;
    let old = match meta.parts.clone() {
        Some(parts) => parts,
        None => {
            // Say how much counts before adding anything, so nobody reads a half-written end.
            let parts = measure(dir, meta.total_games)?;
            meta.version = DB_VERSION;
            meta.parts = Some(parts.clone());
            meta.save(dir)?;
            parts
        }
    };
    let mut new = old.clone();

    let mut games_file = append_at(&dir.join("games.bin"), old.games * GAME_RECORD_SIZE as u64)?;
    let mut moves_file = append_at(&dir.join("moves.bin"), old.moves_bytes)?;
    let mut text_file = append_at(&dir.join("strings.bin"), old.strings_bytes)?;
    let mut names_file = append_at(
        &dir.join("strings.idx"),
        old.strings * STRING_IDX_SIZE as u64,
    )?;
    let mut dedup_file = append_at(&dir.join(FINGERPRINTS), old.fingerprints * 8)?;

    let mut stats = ImportStats::default();
    let mut runs = Runs::default();
    let mut added_fingerprints: HashSet<u64> = HashSet::new();
    let mut added_strings: HashMap<String, u32> = HashMap::new();
    let mut add_string = |new: &mut Parts, s: &str| -> Result<u32> {
        let id = new.strings as u32;
        text_file.write_all(s.as_bytes())?;
        names_file.write_all(&new.strings_bytes.to_le_bytes())?;
        names_file.write_all(&(s.len() as u32).to_le_bytes())?;
        new.strings += 1;
        new.strings_bytes += s.len() as u64;
        Ok(id)
    };
    if old.strings == 0 {
        // Id 0 is the empty name.
        added_strings.insert(String::new(), add_string(&mut new, "")?);
    }

    let mut next = PgnGame::default();
    loop {
        check(cancel)?;
        let games = read_games(&mut reader, &mut next, BATCH_GAMES)?;
        if games.is_empty() {
            break;
        }
        let parsed: Vec<Result<Option<Parsed>>> = games
            .into_par_iter()
            .map(|g| parse_game(g, meta.max_ply))
            .collect();
        let mut batch = Vec::with_capacity(parsed.len());
        for game in parsed {
            match game {
                Ok(Some(g)) => batch.push(g),
                Ok(None) => {}
                Err(_) => stats.parse_errors += 1,
            }
        }

        let wanted = batch.iter().map(|g| g.fingerprint).collect();
        let known = known_fingerprints(dir, old.fingerprints, &wanted)?;
        batch.retain(|g| {
            let is_new = !known.contains(&g.fingerprint) && added_fingerprints.insert(g.fingerprint);
            stats.duplicates_skipped += !is_new as u64;
            is_new
        });

        let wanted = batch
            .iter()
            .flat_map(|g| [&g.game.white, &g.game.black, &g.game.event, &g.game.site])
            .map(String::as_str)
            .filter(|s| !added_strings.contains_key(*s))
            .collect();
        let known = known_strings(dir, &old, &wanted)?;

        for g in &batch {
            let mut string_id = |s: &str| -> Result<u32> {
                if let Some(&id) = known.get(s).or_else(|| added_strings.get(s)) {
                    return Ok(id);
                }
                let id = add_string(&mut new, s)?;
                added_strings.insert(s.to_string(), id);
                Ok(id)
            };
            let PgnGame { white, black, event, site, eco, .. } = &g.game;
            let rec = GameRecord {
                white_id: string_id(white)?,
                black_id: string_id(black)?,
                event_id: string_id(event)?,
                site_id: string_id(site)?,
                moves_offset: new.moves_bytes,
                white_elo: g.game.white_elo,
                black_elo: g.game.black_elo,
                year: g.date.0,
                month: g.date.1,
                day: g.date.2,
                moves_len: (g.moves.len() / 2) as u16,
                flags: classify_game(white, black, event, site, source_label) | extra_flags,
                result: g.result,
                eco: eco_bytes(eco),
                source_kind: SOURCE_PGN,
            };
            games_file.write_all(&rec.to_bytes())?;
            moves_file.write_all(&g.moves)?;
            dedup_file.write_all(&g.fingerprint.to_le_bytes())?;
            for (&zobrist, word) in g.hashes.iter().zip(g.moves.chunks_exact(2)) {
                let posting = RawPosting {
                    zobrist,
                    game_id: new.games as u32,
                    move_word: u16::from_le_bytes([word[0], word[1]]),
                };
                runs.push(dir, posting)?;
                stats.postings_added += 1;
            }
            new.games += 1;
            new.moves_bytes += g.moves.len() as u64;
            new.fingerprints += 1;
            stats.games_added += 1;
        }
    }

    for file in [games_file, moves_file, dedup_file, text_file, names_file] {
        save_file(file)?;
    }
    if stats.games_added > 0 {
        info!(added = stats.games_added, "Writing the position index");
        if old.games == 0 {
            // A new database starts with one index.
            new.big = format!("big-{}", new.games);
            new.big_games = new.games;
            runs.write_index(dir, &new.big, None, cancel)?;
        } else {
            let name = format!("recent-{}", new.games);
            runs.write_index(dir, &name, old.recent.as_deref(), cancel)?;
            new.recent = Some(name);
        }
    } else if old.games == 0 {
        new.big = "big-0".to_string();
        write_index(dir, &new.big, Vec::new(), cancel)?;
    }

    meta.total_games = new.games;
    meta.parts = Some(new);
    meta.updated_at = Utc::now();
    if !meta.sources.iter().any(|s| s == source_label) {
        meta.sources.push(source_label.to_string());
    }
    if let Some(issue) = twic_issue.filter(|i| !meta.twic_issues.contains(i)) {
        meta.twic_issues.push(issue);
        meta.twic_issues.sort_unstable();
    }
    meta.save(dir)?;
    stats.elapsed_secs = started.elapsed().as_secs_f64();
    Ok(stats)
}

/// Merges the recent index into the big one. Needs free space for a second big index until the
/// old one is removed. Returns false if there was nothing to merge.
pub fn merge_recent(dir: &Path, cancel: Option<&AtomicBool>) -> Result<bool> {
    let _update = start_update(dir)?;
    let result = merge_indexes(dir, cancel);
    remove_unused(dir);
    result
}

fn merge_indexes(dir: &Path, cancel: Option<&AtomicBool>) -> Result<bool> {
    let mut meta = DbMeta::load(dir)?;
    let Some(parts) = meta.parts.as_mut() else {
        return Ok(false);
    };
    let Some(recent) = parts.recent.clone() else {
        return Ok(false);
    };
    block_old_versions(dir)?;
    let mut sources = read_index(dir, &parts.big)?;
    sources.extend(read_index(dir, &recent)?);
    let name = format!("big-{}", parts.games);
    write_index(dir, &name, sources, cancel)?;
    parts.big = name;
    parts.big_games = parts.games;
    parts.recent = None;
    meta.save(dir)?;
    info!(games = meta.total_games, "Merged the recent games into the big index");
    Ok(true)
}

/// Works out the category flags of every game again. Only that one byte per game changes, in
/// place, so stopping halfway does no harm.
pub fn retag_categories(dir: &Path) -> Result<u64> {
    let _update = start_update(dir)?;
    let reader = crate::reader::DbReader::open(dir)?;
    let total = reader.total_games() as u32;
    if total == 0 {
        warn!("retag_categories ran on an empty database");
        return Ok(0);
    }
    let mut file = OpenOptions::new().write(true).open(dir.join("games.bin"))?;
    const CHUNK: u32 = 1 << 20;
    for start in (0..total).step_by(CHUNK as usize) {
        let bytes: Vec<u8> = (start..total.min(start + CHUNK))
            .into_par_iter()
            .flat_map_iter(|id| {
                let mut rec = reader.get_record(id).unwrap_or_default();
                rec.flags = classify_game(
                    reader.get_string(rec.white_id),
                    reader.get_string(rec.black_id),
                    reader.get_string(rec.event_id),
                    reader.get_string(rec.site_id),
                    "",
                );
                rec.to_bytes()
            })
            .collect();
        file.seek(SeekFrom::Start(start as u64 * GAME_RECORD_SIZE as u64))?;
        file.write_all(&bytes)?;
    }
    file.sync_all()?;
    Ok(total as u64)
}

pub fn import_pgn_file_cancellable(
    pgn_path: &Path,
    dir: &Path,
    max_ply: usize,
    extra_flags: u8,
    source_label: Option<&str>,
    cancel: Option<&AtomicBool>,
) -> Result<ImportStats> {
    let file = File::open(pgn_path)
        .with_context(|| format!("failed to open PGN file {}", pgn_path.display()))?;
    let label = source_label.map_or_else(|| pgn_path.display().to_string(), str::to_string);
    import_pgn_reader_cancellable(
        BufReader::with_capacity(256 * 1024, file),
        dir,
        max_ply,
        extra_flags,
        &label,
        cancel,
    )
}

pub fn import_pgn_file(
    pgn_path: &Path,
    dir: &Path,
    max_ply: usize,
    extra_flags: u8,
    source_label: Option<&str>,
) -> Result<ImportStats> {
    import_pgn_file_cancellable(pgn_path, dir, max_ply, extra_flags, source_label, None)
}

pub fn import_pgn_reader<R: BufRead>(
    reader: R,
    dir: &Path,
    max_ply: usize,
    extra_flags: u8,
    source_label: &str,
) -> Result<ImportStats> {
    import_pgn_reader_cancellable(reader, dir, max_ply, extra_flags, source_label, None)
}
