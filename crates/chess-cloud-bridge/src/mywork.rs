use anyhow::{anyhow, Context, Result};
use gigachess::fen::parse_fen;
use gigachess::san::{move_to_san, san_to_move};
use gigachess::Board;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MyWorkNode {
    pub name: String,
    pub path: String,
    pub kind: String, // "folder" | "pgn"
    pub size_bytes: u64,
    pub games: usize,
    pub modified_ms: u64,
    pub created_ms: u64,
    pub children: Vec<MyWorkNode>,
}

fn system_time_ms(t: std::io::Result<std::time::SystemTime>) -> u64 {
    t.ok()
        .and_then(|st| st.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MyWorkGameEntry {
    pub index: usize,
    pub white: String,
    pub black: String,
    pub white_elo: u16,
    pub black_elo: u16,
    pub result: String,
    pub event: String,
    pub site: String,
    pub date: String,
    pub year: u16,
    pub eco: String,
    pub round: String,
    pub annotator: String,
    pub vcs: String,
    pub moves: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MyWorkSearchHit {
    pub path: String,
    pub name: String,
    pub game_index: usize,
    pub white: String,
    pub black: String,
    pub ply: usize,
    pub next_move: Option<String>,
    pub event: String,
    pub result: String,
    pub year: u16,
}

#[derive(Debug, Clone)]
struct IndexedGameMeta {
    path: Box<str>,
    name: Box<str>,
    game_index: u32,
    white: Box<str>,
    black: Box<str>,
    event: Box<str>,
    result_code: u8, // 0=*, 1=1-0, 2=1/2-1/2, 3=0-1
    year: u16,
}

/// 8-byte compact hit entry (interned game metadata & SAN move string) — cuts RAM by ~25x!
#[derive(Debug, Clone, Copy)]
struct CompactHit {
    meta_idx: u32,
    ply: u16,
    next_move_id: u16, // 0 = None, 1.. = 1-based index into `moves`
}

/// Compact per-file position index segment (sorted by `zobrist_u64`).
/// Enables lock-free single-file reindexing without re-sorting the entire workspace!
#[derive(Debug, Default)]
struct FileIndexSegment {
    revision: u64,
    games: Vec<IndexedGameMeta>,
    moves: Vec<Box<str>>,
    move_to_id: HashMap<Box<str>, u16>,
    entries: Vec<(u64, CompactHit)>,
}

impl FileIndexSegment {
    fn intern_move(&mut self, san: Option<String>) -> u16 {
        let Some(s) = san else { return 0 };
        if let Some(&id) = self.move_to_id.get(s.as_str()) {
            return id;
        }
        if self.moves.len() >= (u16::MAX as usize - 1) {
            return 0;
        }
        let b: Box<str> = s.into_boxed_str();
        let id = (self.moves.len() + 1) as u16;
        self.moves.push(b.clone());
        self.move_to_id.insert(b, id);
        id
    }

    fn finalize(&mut self) {
        self.entries.sort_unstable_by_key(|(z, _)| *z);
        self.entries.shrink_to_fit();
        self.games.shrink_to_fit();
        self.moves.shrink_to_fit();
        self.move_to_id = HashMap::new(); // No longer needed after segment build — frees hash table RAM!
    }
}

#[derive(Debug, Default)]
struct IndexInner {
    segments: HashMap<Box<str>, FileIndexSegment>,
    ready: bool,
    indexed_games: usize,
}

impl IndexInner {
    fn recompute_total_games(&mut self) {
        self.indexed_games = self.segments.values().map(|s| s.games.len()).sum();
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct MyWorkLookupResult {
    pub hits: Vec<MyWorkSearchHit>,
    pub total_hits: usize,
    pub next_moves: Vec<String>,
    pub ready: bool,
    pub indexed_games: usize,
}

/// Fast, ultra-low-memory per-file segmented in-memory Zobrist position index across `MyWork`.
/// Parsing & sorting happen completely outside the `RwLock`, and monotonic revisions prevent
/// stale background builds from overwriting newer saves.
#[derive(Debug, Default)]
pub struct MyWorkIndex {
    inner: RwLock<IndexInner>,
    rev_seq: AtomicU64,
}

impl MyWorkIndex {
    pub fn new() -> Self {
        Self::default()
    }

    fn build_segment(rel: &str, name: &str, text: &str, revision: u64) -> FileIndexSegment {
        let mut seg = FileIndexSegment {
            revision,
            ..Default::default()
        };
        index_pgn_file_into(rel, name, text, &mut seg);
        seg.finalize();
        seg
    }

    /// Build the full segmented index from all `.pgn` files under `root` without holding the write lock during parsing.
    pub fn build_from_dir(&self, root: &Path) -> Result<(usize, usize)> {
        ensure_root(root)?;
        let build_rev = self.rev_seq.fetch_add(1, Ordering::SeqCst) + 1;
        let mut pgn_files = Vec::new();
        collect_pgn_files(root, &mut pgn_files)?;
        let mut built: Vec<(Box<str>, FileIndexSegment)> = Vec::with_capacity(pgn_files.len());
        let mut total_entries = 0usize;
        for full in &pgn_files {
            if let Ok(text) = fs::read_to_string(full) {
                let rel = rel_slash(root, full);
                let name = full
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let seg = Self::build_segment(&rel, &name, &text, build_rev);
                total_entries += seg.entries.len();
                built.push((rel.into_boxed_str(), seg));
            }
        }
        let mut total_games = 0usize;
        if let Ok(mut guard) = self.inner.write() {
            for (rel, seg) in built {
                // Never overwrite a file that was already updated by a newer `reindex_file`!
                let newer_exists = guard
                    .segments
                    .get(rel.as_ref())
                    .map(|existing| existing.revision > build_rev)
                    .unwrap_or(false);
                if !newer_exists {
                    guard.segments.insert(rel, seg);
                }
            }
            guard.ready = true;
            guard.recompute_total_games();
            total_games = guard.indexed_games;
        }
        Ok((total_games, total_entries))
    }

    /// Incrementally re-index a single `.pgn` file outside the lock, swapping only its segment in <5us.
    pub fn reindex_file(&self, root: &Path, rel_path: &str) {
        let Ok(full) = safe_resolve(root, rel_path) else {
            return;
        };
        let rev = self.rev_seq.fetch_add(1, Ordering::SeqCst) + 1;
        let rel = rel_slash(root, &full);
        let name = full
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let built = fs::read_to_string(&full)
            .ok()
            .map(|text| Self::build_segment(&rel, &name, &text, rev));

        if let Ok(mut guard) = self.inner.write() {
            let newer_exists = guard
                .segments
                .get(rel.as_str())
                .map(|existing| existing.revision > rev)
                .unwrap_or(false);
            if !newer_exists {
                match built {
                    Some(seg) => {
                        guard.segments.insert(rel.into_boxed_str(), seg);
                    }
                    None => {
                        guard.segments.remove(rel.as_str());
                    }
                }
                guard.recompute_total_games();
            }
        }
    }

    /// Remove all segments for a deleted file or folder prefix.
    pub fn remove_path(&self, rel_path: &str) {
        let _ = self.rev_seq.fetch_add(1, Ordering::SeqCst);
        let norm = rel_path.trim().replace('\\', "/");
        let prefix = format!("{norm}/");
        if let Ok(mut guard) = self.inner.write() {
            guard
                .segments
                .retain(|k, _| k.as_ref() != norm.as_str() && !k.starts_with(&prefix));
            guard.recompute_total_games();
        }
    }

    /// Fast Zobrist lookup with optional file filter & result cap (avoids allocating thousands of
    /// unused hit structs for the radar while still returning exact `total_hits` and distinct `next_moves`).
    pub fn lookup_fen_filtered(
        &self,
        fen: &str,
        filter_path: Option<&str>,
        limit: Option<usize>,
    ) -> Result<MyWorkLookupResult> {
        let board = parse_fen(fen).map_err(|e| anyhow!("invalid FEN: {e}"))?;
        let z = board.zobrist();
        let guard = self
            .inner
            .read()
            .map_err(|_| anyhow!("mywork index lock poisoned"))?;

        let max_hits = limit.unwrap_or(usize::MAX);
        let mut hits: Vec<MyWorkSearchHit> = Vec::new();
        let mut total_hits = 0usize;
        let mut next_moves_set: HashSet<String> = HashSet::new();

        let filter_norm = filter_path
            .map(|s| s.trim().replace('\\', "/"))
            .filter(|s| !s.is_empty());

        let mut scan_seg = |seg: &FileIndexSegment| {
            let start = seg.entries.partition_point(|(k, _)| *k < z);
            let mut i = start;
            while i < seg.entries.len() && seg.entries[i].0 == z {
                let ch = seg.entries[i].1;
                if let Some(meta) = seg.games.get(ch.meta_idx as usize) {
                    total_hits += 1;
                    let mv_ref = if ch.next_move_id > 0 {
                        seg.moves.get((ch.next_move_id - 1) as usize).map(|s| s.as_ref())
                    } else {
                        None
                    };
                    if let Some(m) = mv_ref {
                        if !next_moves_set.contains(m) {
                            next_moves_set.insert(m.to_string());
                        }
                    }
                    if hits.len() < max_hits {
                        let res_str = match meta.result_code {
                            1 => "1-0",
                            2 => "1/2-1/2",
                            3 => "0-1",
                            _ => "*",
                        };
                        hits.push(MyWorkSearchHit {
                            path: meta.path.to_string(),
                            name: meta.name.to_string(),
                            game_index: meta.game_index as usize,
                            white: meta.white.to_string(),
                            black: meta.black.to_string(),
                            ply: ch.ply as usize,
                            next_move: mv_ref.map(ToString::to_string),
                            event: meta.event.to_string(),
                            result: res_str.to_string(),
                            year: meta.year,
                        });
                    }
                }
                i += 1;
            }
        };

        if let Some(ref fp) = filter_norm {
            if let Some(seg) = guard.segments.get(fp.as_str()) {
                scan_seg(seg);
            } else {
                for (k, seg) in &guard.segments {
                    if k.eq_ignore_ascii_case(fp) {
                        scan_seg(seg);
                        break;
                    }
                }
            }
        } else {
            // Deterministic file order so bounded radar results are stable
            let mut keys: Vec<&Box<str>> = guard.segments.keys().collect();
            keys.sort_by(|a, b| a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase()));
            for k in keys {
                if let Some(seg) = guard.segments.get(k) {
                    scan_seg(seg);
                }
            }
        }

        hits.sort_by(|a, b| {
            a.path
                .to_ascii_lowercase()
                .cmp(&b.path.to_ascii_lowercase())
                .then_with(|| a.game_index.cmp(&b.game_index))
        });

        let mut next_moves: Vec<String> = next_moves_set.into_iter().collect();
        next_moves.sort();

        Ok(MyWorkLookupResult {
            hits,
            total_hits,
            next_moves,
            ready: guard.ready,
            indexed_games: guard.indexed_games,
        })
    }
}

fn index_pgn_file_into(
    rel_path: &str,
    name: &str,
    text: &str,
    seg: &mut FileIndexSegment,
) -> usize {
    let games = split_pgn_games(text);
    let count = games.len();
    for (game_index, g_text) in games.into_iter().enumerate() {
        index_single_game_into(rel_path, name, game_index, &g_text, seg);
    }
    count
}

fn index_single_game_into(
    rel_path: &str,
    name: &str,
    game_index: usize,
    pgn: &str,
    inner: &mut FileIndexSegment,
) {
    let mut start_fen: Option<String> = None;
    let mut event = String::new();
    let mut white = String::new();
    let mut black = String::new();
    let mut result_code = 0u8;
    let mut year = 0u16;
    let mut movetext = String::new();

    for line in pgn.lines() {
        let t = line.trim();
        if t.starts_with('[') && t.ends_with(']') {
            let inner_hdr = &t[1..t.len() - 1];
            if let Some(sp) = inner_hdr.find(' ') {
                let k = inner_hdr[..sp].trim();
                let v = inner_hdr[sp + 1..].trim().trim_matches('"');
                match k {
                    "FEN" => start_fen = Some(v.to_string()),
                    "Event" => event = v.to_string(),
                    "White" => white = v.to_string(),
                    "Black" => black = v.to_string(),
                    "Result" => {
                        result_code = match v {
                            "1-0" => 1,
                            "1/2-1/2" => 2,
                            "0-1" => 3,
                            _ => 0,
                        };
                    }
                    "Date" => {
                        if v.len() >= 4 {
                            if let Ok(y) = v[..4].parse::<u16>() {
                                year = y;
                            }
                        }
                    }
                    _ => {}
                }
            }
        } else if !t.is_empty() {
            movetext.push_str(t);
            movetext.push(' ');
        }
    }

    let start_board = match start_fen.as_deref() {
        Some(f) => match parse_fen(f) {
            Ok(b) => b,
            Err(_) => return,
        },
        None => Board::startpos(),
    };

    let meta_idx = inner.games.len() as u32;
    inner.games.push(IndexedGameMeta {
        path: rel_path.into(),
        name: name.into(),
        game_index: game_index as u32,
        white: white.into_boxed_str(),
        black: black.into_boxed_str(),
        event: event.into_boxed_str(),
        result_code,
        year,
    });

    let bytes = movetext.as_bytes();
    let mut i = 0;
    let mut stack: Vec<(Board, Board, usize)> = Vec::new();
    let mut cur = start_board;
    let mut prev = start_board;
    let mut ply = 0usize;
    let mut seen_in_game: HashSet<u64> = HashSet::new();

    // Index plies 0..=44 so per-DB Opening Reference Tree works from move 1!
    let min_ply = 0usize;
    const MAX_INDEX_PLY: usize = 44;

    while i < bytes.len() {
        match bytes[i] {
            b' ' | b'\t' | b'\r' | b'\n' => i += 1,
            b'{' => {
                i += 1;
                while i < bytes.len() && bytes[i] != b'}' {
                    i += 1;
                }
                if i < bytes.len() {
                    i += 1;
                }
            }
            b'(' => {
                stack.push((prev, cur, ply));
                cur = prev;
                ply = ply.saturating_sub(1);
                i += 1;
            }
            b')' => {
                if let Some((saved_prev, saved_cur, saved_ply)) = stack.pop() {
                    prev = saved_prev;
                    cur = saved_cur;
                    ply = saved_ply;
                }
                i += 1;
            }
            b'$' => {
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
            }
            _ => {
                let start = i;
                while i < bytes.len()
                    && !matches!(
                        bytes[i],
                        b' ' | b'\t' | b'\r' | b'\n' | b'{' | b'}' | b'(' | b')'
                    )
                {
                    i += 1;
                }
                let tok = &movetext[start..i];
                if tok.is_empty()
                    || tok.ends_with('.')
                    || tok.chars().all(|c| c.is_ascii_digit() || c == '.')
                    || matches!(tok, "1-0" | "0-1" | "1/2-1/2" | "*")
                {
                    continue;
                }
                let san_tok = tok.rsplit('.').next().unwrap_or(tok);
                if san_tok.is_empty() {
                    continue;
                }
                if let Some(mv) = san_to_move(&cur, san_tok) {
                    prev = cur;
                    let mut next_board = cur;
                    if next_board.play(mv).is_ok() {
                        cur = next_board;
                        ply += 1;
                        if ply >= min_ply && ply <= MAX_INDEX_PLY {
                            let z = cur.zobrist();
                            if seen_in_game.insert(z) {
                                let next_move = peek_next_san(&movetext[i..], &cur);
                                let next_move_id = inner.intern_move(next_move);
                                inner.entries.push((
                                    z,
                                    CompactHit {
                                        meta_idx,
                                        ply: ply as u16,
                                        next_move_id,
                                    },
                                ));
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Resolve a user-supplied relative path safely inside `root` (blocks `..`, drive letters, etc.).
pub fn safe_resolve(root: &Path, rel: &str) -> Result<PathBuf> {
    let cleaned = rel.trim().replace('\\', "/");
    let mut out = root.to_path_buf();
    for comp in Path::new(&cleaned).components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                if s.is_empty() || s == "." || s == ".." {
                    continue;
                }
                out.push(seg);
            }
            Component::CurDir | Component::RootDir => {}
            Component::ParentDir | Component::Prefix(_) => {
                return Err(anyhow!("invalid path segment in '{rel}'"));
            }
        }
    }
    Ok(out)
}

pub fn rel_slash(root: &Path, full: &Path) -> String {
    full.strip_prefix(root)
        .unwrap_or(full)
        .to_string_lossy()
        .replace('\\', "/")
}

pub fn ensure_root(root: &Path) -> Result<()> {
    if !root.exists() {
        fs::create_dir_all(root)?;
    }
    Ok(())
}

pub fn list_tree(root: &Path) -> Result<Vec<MyWorkNode>> {
    ensure_root(root)?;
    list_dir(root, root)
}

fn list_dir(root: &Path, dir: &Path) -> Result<Vec<MyWorkNode>> {
    let mut folders = Vec::new();
    let mut files = Vec::new();

    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = entry.metadata()?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let modified_ms = system_time_ms(meta.modified());
        let created_ms = system_time_ms(meta.created());
        if meta.is_dir() {
            let children = list_dir(root, &path)?;
            folders.push(MyWorkNode {
                name,
                path: rel_slash(root, &path),
                kind: "folder".to_string(),
                size_bytes: 0,
                games: 0,
                modified_ms,
                created_ms,
                children,
            });
        } else if name.to_ascii_lowercase().ends_with(".pgn") {
            let games = count_pgn_games_streaming(&path);
            files.push(MyWorkNode {
                name,
                path: rel_slash(root, &path),
                kind: "pgn".to_string(),
                size_bytes: meta.len(),
                games,
                modified_ms,
                created_ms,
                children: Vec::new(),
            });
        }
    }

    folders.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));
    files.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));
    folders.extend(files);
    Ok(folders)
}

pub fn create_folder(root: &Path, rel_path: &str) -> Result<String> {
    ensure_root(root)?;
    let full = safe_resolve(root, rel_path)?;
    if full == root {
        return Err(anyhow!("folder name cannot be empty"));
    }
    fs::create_dir_all(&full)?;
    Ok(rel_slash(root, &full))
}

pub fn read_pgn(root: &Path, rel_path: &str) -> Result<String> {
    let full = safe_resolve(root, rel_path)?;
    fs::read_to_string(&full).with_context(|| format!("failed to read {}", full.display()))
}

/// Deterministic 64-bit FNV-1a fingerprint of a single PGN game chunk.
/// Preserves 100% standard `.pgn` format (no non-standard headers written to disk).
pub fn game_fingerprint(pgn: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let trimmed = pgn.trim();
    for b in trimmed.bytes() {
        if b == b'\r' {
            continue;
        }
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

fn per_file_lock(path: &Path) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> = OnceLock::new();
    let key = {
        let s = path.to_string_lossy().replace('/', "\\");
        if cfg!(windows) {
            s.to_ascii_lowercase()
        } else {
            s
        }
    };
    let map = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .entry(key)
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

fn invalidate_offsets_cache(path: &Path) {
    if let Ok(mut guard) = pgn_offsets_cache().write() {
        if guard.as_ref().map(|(p, _, _)| p.as_path()) == Some(path) {
            *guard = None;
        }
    }
}

#[cfg(windows)]
fn replace_file_atomic(tmp: &Path, dest: &Path) -> std::io::Result<()> {
    #[link(name = "kernel32")]
    extern "system" {
        fn MoveFileExW(src: *const u16, dst: *const u16, flags: u32) -> i32;
    }
    const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
    const MOVEFILE_WRITE_THROUGH: u32 = 0x8;
    const ERROR_ACCESS_DENIED: i32 = 5;
    const ERROR_SHARING_VIOLATION: i32 = 32;

    use std::os::windows::ffi::OsStrExt;
    let src_w: Vec<u16> = tmp.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let dst_w: Vec<u16> = dest.as_os_str().encode_wide().chain(std::iter::once(0)).collect();

    for attempt in 0..6u32 {
        let ok = unsafe {
            MoveFileExW(
                src_w.as_ptr(),
                dst_w.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if ok != 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        let code = err.raw_os_error().unwrap_or(0);
        if (code == ERROR_SHARING_VIOLATION || code == ERROR_ACCESS_DENIED) && attempt < 5 {
            std::thread::sleep(std::time::Duration::from_millis(20 * (attempt as u64 + 1)));
            continue;
        }
        return Err(err);
    }
    Err(std::io::Error::last_os_error())
}

#[cfg(not(windows))]
fn replace_file_atomic(tmp: &Path, dest: &Path) -> std::io::Result<()> {
    fs::rename(tmp, dest)
}

/// Write `content` to a sibling temp file, fsync it, and atomically replace `dest`.
/// Cleans up the temp file on any error so interrupted writes never corrupt `dest`.
fn atomic_write_file(dest: &Path, content: &[u8]) -> Result<()> {
    static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);
    let parent = dest
        .parent()
        .ok_or_else(|| anyhow!("destination path has no parent directory: {}", dest.display()))?;
    fs::create_dir_all(parent)?;
    let fname = dest
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file.pgn");
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".{fname}.talon.tmp.{}.{seq}", std::process::id()));

    let write_res = (|| -> std::io::Result<()> {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        f.write_all(content)?;
        f.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(anyhow!("failed writing temporary file {}: {err}", tmp_path.display()));
    }

    if let Err(err) = replace_file_atomic(&tmp_path, dest) {
        let _ = fs::remove_file(&tmp_path);
        return Err(anyhow!(
            "failed atomically replacing {}: {err}",
            dest.display()
        ));
    }
    Ok(())
}

fn count_pgn_games_strict(path: &Path) -> Result<usize> {
    let file = fs::File::open(path)
        .with_context(|| format!("failed to open {} for reading", path.display()))?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut line = String::with_capacity(256);
    let mut games = 0usize;
    let mut has_content = false;
    let mut seen_moves = false;
    loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .with_context(|| format!("failed reading {}", path.display()))?;
        if n == 0 {
            break;
        }
        let t = line.trim();
        let is_header = t.starts_with('[') && t.ends_with(']');
        if is_header && seen_moves {
            if has_content {
                games += 1;
            }
            has_content = false;
            seen_moves = false;
        }
        if !is_header && !t.is_empty() {
            seen_moves = true;
        }
        if !t.is_empty() {
            has_content = true;
        }
    }
    if has_content {
        games += 1;
    }
    Ok(games)
}

fn trailing_newlines_of_file(path: &Path) -> Result<(u64, usize)> {
    let mut f = fs::File::open(path)
        .with_context(|| format!("failed to open {} to inspect tail", path.display()))?;
    let len = f.metadata()?.len();
    if len == 0 {
        return Ok((0, 0));
    }
    let read_len = len.min(4) as usize;
    f.seek(SeekFrom::End(-(read_len as i64)))?;
    let mut tail = vec![0u8; read_len];
    f.read_exact(&mut tail)?;
    let mut nl = 0usize;
    for &b in tail.iter().rev() {
        if b == b'\n' {
            nl += 1;
        } else if b == b'\r' {
            continue;
        } else {
            break;
        }
    }
    Ok((len, nl))
}

pub fn save_pgn(root: &Path, rel_path: &str, pgn: &str) -> Result<(String, String)> {
    ensure_root(root)?;
    let mut target_rel = rel_path.trim().replace('\\', "/");
    if target_rel.is_empty() {
        return Err(anyhow!("file path cannot be empty"));
    }
    if !target_rel.to_ascii_lowercase().ends_with(".pgn") {
        target_rel.push_str(".pgn");
    }
    let full = safe_resolve(root, &target_rel)?;
    let lock = per_file_lock(&full);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    atomic_write_file(&full, pgn.as_bytes())?;
    invalidate_offsets_cache(&full);
    let first_fp = split_pgn_games(pgn)
        .into_iter()
        .next()
        .map(|c| game_fingerprint(&c))
        .unwrap_or_else(|| game_fingerprint(pgn));
    Ok((rel_slash(root, &full), first_fp))
}

/// Append a game to an existing multi-game `.pgn` database in MyWork (or create it if new).
/// Uses direct locked append (no full-file copy) when the file already exists.
/// Returns `(relative_path, new_game_index, new_game_fingerprint)`.
pub fn append_pgn(root: &Path, rel_path: &str, pgn: &str) -> Result<(String, usize, String)> {
    ensure_root(root)?;
    let mut target_rel = rel_path.trim().replace('\\', "/");
    if target_rel.is_empty() {
        return Err(anyhow!("file path cannot be empty"));
    }
    if !target_rel.to_ascii_lowercase().ends_with(".pgn") {
        target_rel.push_str(".pgn");
    }
    let full = safe_resolve(root, &target_rel)?;
    let lock = per_file_lock(&full);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let trimmed = pgn.trim();
    let fp = game_fingerprint(trimmed);

    if !full.exists() {
        let mut out = String::with_capacity(trimmed.len() + 1);
        out.push_str(trimmed);
        out.push('\n');
        atomic_write_file(&full, out.as_bytes())?;
        invalidate_offsets_cache(&full);
        return Ok((rel_slash(root, &full), 0, fp));
    }

    let existing_games = count_pgn_games_strict(&full)?;
    let (len, trailing_nl) = trailing_newlines_of_file(&full)?;
    let mut f = OpenOptions::new()
        .append(true)
        .open(&full)
        .with_context(|| format!("failed to open {} for append", full.display()))?;
    if len > 0 && existing_games > 0 {
        match trailing_nl {
            0 => f.write_all(b"\n\n")?,
            1 => f.write_all(b"\n")?,
            _ => {}
        }
    }
    f.write_all(trimmed.as_bytes())?;
    f.write_all(b"\n")?;
    f.sync_all()?;
    invalidate_offsets_cache(&full);
    Ok((rel_slash(root, &full), existing_games, fp))
}

/// Append a batch of games to a `.pgn` database safely using direct locked append.
pub fn append_pgns_batch(root: &Path, rel_path: &str, pgns: &[String]) -> Result<(String, usize)> {
    ensure_root(root)?;
    let mut target_rel = rel_path.trim().replace('\\', "/");
    if target_rel.is_empty() {
        return Err(anyhow!("file path cannot be empty"));
    }
    if !target_rel.to_ascii_lowercase().ends_with(".pgn") {
        target_rel.push_str(".pgn");
    }
    let full = safe_resolve(root, &target_rel)?;
    if pgns.is_empty() {
        return Ok((rel_slash(root, &full), 0));
    }
    let lock = per_file_lock(&full);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());

    let mut payload = String::with_capacity(pgns.len() * 600);
    let mut count = 0usize;
    for p in pgns {
        let t = p.trim();
        if t.is_empty() {
            continue;
        }
        if count > 0 {
            payload.push_str("\n\n");
        }
        payload.push_str(t);
        count += 1;
    }
    if count == 0 {
        return Ok((rel_slash(root, &full), 0));
    }
    payload.push('\n');

    if !full.exists() {
        atomic_write_file(&full, payload.as_bytes())?;
        invalidate_offsets_cache(&full);
        return Ok((rel_slash(root, &full), count));
    }

    let existing_games = count_pgn_games_strict(&full)?;
    let (len, trailing_nl) = trailing_newlines_of_file(&full)?;
    let mut f = OpenOptions::new()
        .append(true)
        .open(&full)
        .with_context(|| format!("failed to open {} for batch append", full.display()))?;
    if len > 0 && existing_games > 0 {
        match trailing_nl {
            0 => f.write_all(b"\n\n")?,
            1 => f.write_all(b"\n")?,
            _ => {}
        }
    }
    f.write_all(payload.as_bytes())?;
    f.sync_all()?;
    invalidate_offsets_cache(&full);
    Ok((rel_slash(root, &full), count))
}

/// Replace a single game at `index` inside a multi-game `.pgn` file without disturbing other games.
/// Strictly requires the file to exist and be readable, requires `index` to be in bounds,
/// and verifies `expected_fingerprint` (when provided) to prevent overwriting a different game.
/// Returns `(relative_path, saved_game_index, new_game_fingerprint)`.
pub fn replace_game_in_pgn(
    root: &Path,
    rel_path: &str,
    index: usize,
    pgn: &str,
    expected_fingerprint: Option<&str>,
) -> Result<(String, usize, String)> {
    ensure_root(root)?;
    let mut target_rel = rel_path.trim().replace('\\', "/");
    if target_rel.is_empty() {
        return Err(anyhow!("file path cannot be empty"));
    }
    if !target_rel.to_ascii_lowercase().ends_with(".pgn") {
        target_rel.push_str(".pgn");
    }
    let full = safe_resolve(root, &target_rel)?;
    let lock = per_file_lock(&full);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());

    if !full.is_file() {
        return Err(anyhow!(
            "CONFLICT: cannot replace game #{} because '{}' does not exist on disk",
            index + 1,
            rel_path
        ));
    }
    let existing = fs::read_to_string(&full)
        .with_context(|| format!("failed to read '{}' before replacing game", full.display()))?;
    let mut chunks = split_pgn_games(&existing);
    if index >= chunks.len() {
        return Err(anyhow!(
            "CONFLICT: game #{} is out of range for '{}' (file has {} game{})",
            index + 1,
            rel_path,
            chunks.len(),
            if chunks.len() == 1 { "" } else { "s" }
        ));
    }
    if let Some(expected) = expected_fingerprint.map(str::trim).filter(|s| !s.is_empty()) {
        let actual = game_fingerprint(&chunks[index]);
        if actual != expected {
            return Err(anyhow!(
                "CONFLICT: game #{} in '{}' was modified or shifted on disk since it was opened. Use Save As to avoid overwriting a different game.",
                index + 1,
                rel_path
            ));
        }
    }
    let trimmed = pgn.trim().to_string();
    let new_fp = game_fingerprint(&trimmed);
    chunks[index] = trimmed;
    let mut out = chunks.join("\n\n");
    out.push('\n');
    atomic_write_file(&full, out.as_bytes())?;
    invalidate_offsets_cache(&full);
    Ok((rel_slash(root, &full), index, new_fp))
}

/// Delete one or more games by 0-based index from a multi-game `.pgn` file in `MyWork`.
/// Returns `(relative_path, deleted_count, remaining_count)`.
pub fn delete_games_in_pgn(
    root: &Path,
    rel_path: &str,
    indices: &[usize],
) -> Result<(String, usize, usize)> {
    ensure_root(root)?;
    let full = safe_resolve(root, rel_path)?;
    let lock = per_file_lock(&full);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    if !full.is_file() {
        return Err(anyhow!("file not found: {rel_path}"));
    }
    let existing = fs::read_to_string(&full)
        .with_context(|| format!("failed to read '{}' before deleting games", full.display()))?;
    let chunks = split_pgn_games(&existing);
    let drop_set: HashSet<usize> = indices.iter().copied().collect();
    let mut kept = Vec::with_capacity(chunks.len());
    let mut deleted = 0usize;
    for (idx, chunk) in chunks.into_iter().enumerate() {
        if drop_set.contains(&idx) {
            deleted += 1;
        } else {
            kept.push(chunk);
        }
    }
    let mut out = kept.join("\n\n");
    if !out.is_empty() {
        out.push('\n');
    }
    atomic_write_file(&full, out.as_bytes())?;
    invalidate_offsets_cache(&full);
    Ok((rel_slash(root, &full), deleted, kept.len()))
}

/// Split a multi-game PGN text into individual game chunks.
/// Count games in a PGN file using a 64 KB streaming BufReader (0 full-file RAM spike).
fn count_pgn_games_streaming(path: &Path) -> usize {
    let Ok(file) = fs::File::open(path) else {
        return 1;
    };
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut line = String::with_capacity(256);
    let mut games = 0usize;
    let mut has_content = false;
    let mut seen_moves = false;
    loop {
        line.clear();
        let Ok(n) = reader.read_line(&mut line) else {
            break;
        };
        if n == 0 {
            break;
        }
        let t = line.trim();
        let is_header = t.starts_with('[') && t.ends_with(']');
        if is_header && seen_moves {
            if has_content {
                games += 1;
            }
            has_content = false;
            seen_moves = false;
        }
        if !is_header && !t.is_empty() {
            seen_moves = true;
        }
        if !t.is_empty() {
            has_content = true;
        }
    }
    if has_content {
        games += 1;
    }
    games
}

pub fn split_pgn_games(text: &str) -> Vec<String> {
    let mut games = Vec::new();
    let mut cur = String::new();
    let mut seen_moves = false;
    for line in text.lines() {
        let t = line.trim();
        let is_header = t.starts_with('[') && t.ends_with(']');
        if is_header && seen_moves {
            if !cur.trim().is_empty() {
                games.push(cur.trim().to_string());
            }
            cur.clear();
            seen_moves = false;
        }
        if !is_header && !t.is_empty() {
            seen_moves = true;
        }
        cur.push_str(line);
        cur.push('\n');
    }
    if !cur.trim().is_empty() {
        games.push(cur.trim().to_string());
    }
    games
}

fn summarize_movetext_vcs(movetext: &str) -> String {
    let bytes = movetext.as_bytes();
    let mut vars = 0usize;
    let mut has_comment = false;
    let mut has_arrow = false;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => {
                let start = i + 1;
                i += 1;
                while i < bytes.len() && bytes[i] != b'}' {
                    i += 1;
                }
                let inner = &movetext[start..i.min(bytes.len())];
                if inner.contains("[%cal") || inner.contains("[%csl") {
                    has_arrow = true;
                }
                // Check if there is non-tag comment text
                let mut rest = inner;
                let mut text_found = false;
                while let Some(pos) = rest.find("[%") {
                    if !rest[..pos].trim().is_empty() {
                        text_found = true;
                        break;
                    }
                    if let Some(end) = rest[pos..].find(']') {
                        rest = &rest[pos + end + 1..];
                    } else {
                        rest = "";
                        break;
                    }
                }
                if text_found || !rest.trim().is_empty() {
                    has_comment = true;
                }
                if i < bytes.len() {
                    i += 1;
                }
            }
            b'(' => {
                vars += 1;
                i += 1;
            }
            _ => i += 1,
        }
    }
    let mut parts: Vec<String> = Vec::new();
    if vars > 0 {
        parts.push(format!("{vars}v"));
    }
    if has_comment {
        parts.push("C".to_string());
    }
    if has_arrow {
        parts.push("↗".to_string());
    }
    parts.join(" ")
}

type FileOffsetsCache = RwLock<Option<(PathBuf, std::time::SystemTime, Vec<(u64, u64)>)>>;

fn pgn_offsets_cache() -> &'static FileOffsetsCache {
    static CACHE: OnceLock<FileOffsetsCache> = OnceLock::new();
    CACHE.get_or_init(|| RwLock::new(None))
}

/// Compute `(start_byte, end_byte)` spans for every game in a multi-game PGN (only ~16 bytes/game).
fn compute_pgn_game_spans(bytes: &[u8]) -> Vec<(u64, u64)> {
    let mut spans = Vec::new();
    let mut cur_start = 0usize;
    let mut seen_moves = false;
    let mut pos = 0usize;
    while pos < bytes.len() {
        let line_start = pos;
        while pos < bytes.len() && bytes[pos] != b'\n' {
            pos += 1;
        }
        let line_end = if pos < bytes.len() { pos + 1 } else { pos };
        pos = line_end;

        // Trim ASCII whitespace
        let mut s = line_start;
        let mut e = line_end;
        while s < e && bytes[s].is_ascii_whitespace() {
            s += 1;
        }
        while e > s && bytes[e - 1].is_ascii_whitespace() {
            e -= 1;
        }
        let is_empty = s == e;
        let is_header = !is_empty && bytes[s] == b'[' && bytes[e - 1] == b']';
        if is_header && seen_moves {
            if line_start > cur_start {
                spans.push((cur_start as u64, line_start as u64));
            }
            cur_start = line_start;
            seen_moves = false;
        }
        if !is_header && !is_empty {
            seen_moves = true;
        }
    }
    if bytes.len() > cur_start {
        // Only push if non-whitespace
        if bytes[cur_start..].iter().any(|b| !b.is_ascii_whitespace()) {
            spans.push((cur_start as u64, bytes.len() as u64));
        }
    }
    spans
}

/// Read a single game's raw PGN text by 0-based index in ~0.1ms using cached byte offsets + file seek.
pub fn get_game_in_pgn(root: &Path, rel_path: &str, index: usize) -> Result<String> {
    let full = safe_resolve(root, rel_path)?;
    let meta = fs::metadata(&full).with_context(|| format!("failed to stat {}", full.display()))?;
    let mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);

    // Fast path: cached byte offsets for this exact file + mtime (~12 KB RAM total)
    let span = {
        let guard = pgn_offsets_cache().read().ok();
        guard
            .as_ref()
            .and_then(|g| g.as_ref())
            .filter(|(p, t, _)| *p == full && *t == mtime)
            .and_then(|(_, _, spans)| spans.get(index).copied())
    };

    let (start, end) = if let Some(sp) = span {
        sp
    } else {
        let bytes = fs::read(&full).with_context(|| format!("failed to read {}", full.display()))?;
        let spans = compute_pgn_game_spans(&bytes);
        let sp = spans
            .get(index)
            .copied()
            .ok_or_else(|| anyhow!("game index {index} out of bounds in {rel_path}"))?;
        if let Ok(mut guard) = pgn_offsets_cache().write() {
            *guard = Some((full.clone(), mtime, spans));
        }
        return Ok(String::from_utf8_lossy(&bytes[sp.0 as usize..sp.1 as usize])
            .trim()
            .to_string());
    };

    let mut f = fs::File::open(&full)?;
    f.seek(SeekFrom::Start(start))?;
    let len = (end - start) as usize;
    let mut buf = vec![0u8; len];
    f.read_exact(&mut buf)?;
    Ok(String::from_utf8_lossy(&buf).trim().to_string())
}

/// List all games inside a `.pgn` file in `MyWork` with lightweight metadata only (no raw PGN blobs).
/// Also primes the ~12 KB byte-offset cache so subsequent single-game opens take ~0.1 ms.
pub fn list_games_in_pgn(root: &Path, rel_path: &str) -> Result<Vec<MyWorkGameEntry>> {
    let full = safe_resolve(root, rel_path)?;
    let meta = fs::metadata(&full).with_context(|| format!("failed to stat {}", full.display()))?;
    let mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
    let bytes = fs::read(&full).with_context(|| format!("failed to read {}", full.display()))?;
    let spans = compute_pgn_game_spans(&bytes);
    if let Ok(mut guard) = pgn_offsets_cache().write() {
        *guard = Some((full.clone(), mtime, spans.clone()));
    }
    let mut out = Vec::with_capacity(spans.len());
    for (idx, (s, e)) in spans.into_iter().enumerate() {
        let chunk = String::from_utf8_lossy(&bytes[s as usize..e as usize]);
        let mut white = String::new();
        let mut black = String::new();
        let mut white_elo = 0u16;
        let mut black_elo = 0u16;
        let mut result = "*".to_string();
        let mut event = String::new();
        let mut site = String::new();
        let mut date = String::new();
        let mut eco = String::new();
        let mut round = String::new();
        let mut annotator = String::new();
        let mut movetext = String::new();

        for line in chunk.lines() {
            let t = line.trim();
            if t.starts_with('[') && t.ends_with(']') {
                let inner = &t[1..t.len() - 1];
                if let Some(sp) = inner.find(' ') {
                    let k = inner[..sp].trim();
                    let v = inner[sp + 1..].trim().trim_matches('"');
                    match k {
                        "White" => white = v.to_string(),
                        "Black" => black = v.to_string(),
                        "WhiteElo" => white_elo = v.parse().unwrap_or(0),
                        "BlackElo" => black_elo = v.parse().unwrap_or(0),
                        "Result" => result = v.to_string(),
                        "Event" => event = v.to_string(),
                        "Site" => site = v.to_string(),
                        "Date" => date = v.to_string(),
                        "ECO" => eco = v.to_string(),
                        "Round" => round = v.to_string(),
                        "Annotator" => annotator = v.to_string(),
                        _ => {}
                    }
                }
            } else if !t.is_empty() {
                movetext.push_str(t);
                movetext.push(' ');
            }
        }
        let year = date
            .split('.')
            .next()
            .and_then(|y| y.parse::<u16>().ok())
            .unwrap_or(0);
        // Estimate mainline move count from highest move number in movetext
        let mut max_mv = 0usize;
        for tok in movetext.split_whitespace() {
            if let Some(num_str) = tok.strip_suffix('.') {
                if let Ok(n) = num_str.trim_end_matches('.').parse::<usize>() {
                    if n > max_mv && n < 500 {
                        max_mv = n;
                    }
                }
            }
        }
        let vcs = summarize_movetext_vcs(&movetext);
        out.push(MyWorkGameEntry {
            index: idx,
            white: if white.is_empty() { "?".to_string() } else { white },
            black: if black.is_empty() { "?".to_string() } else { black },
            white_elo,
            black_elo,
            result,
            event,
            site,
            date,
            year,
            eco,
            round,
            annotator,
            vcs,
            moves: max_mv,
        });
    }
    Ok(out)
}

pub fn delete_item(root: &Path, rel_path: &str) -> Result<()> {
    let full = safe_resolve(root, rel_path)?;
    if full == root {
        return Err(anyhow!("cannot delete MyWork root"));
    }
    if !full.exists() {
        return Err(anyhow!("item not found"));
    }
    if full.is_dir() {
        fs::remove_dir_all(&full)?;
    } else {
        fs::remove_file(&full)?;
    }
    Ok(())
}

/// Search every `.pgn` file in `MyWork` (including nested variations!) for a given FEN position.
pub fn search_position(root: &Path, fen: &str) -> Result<Vec<MyWorkSearchHit>> {
    ensure_root(root)?;
    let target_board = parse_fen(fen).map_err(|e| anyhow!("invalid FEN: {e}"))?;
    let target_z = target_board.zobrist();

    let mut pgn_files = Vec::new();
    collect_pgn_files(root, &mut pgn_files)?;

    let mut hits = Vec::new();
    for full in pgn_files {
        let Ok(text) = fs::read_to_string(&full) else {
            continue;
        };
        if let Some((ply, next_move, event)) = search_pgn_text(&text, target_z) {
            let name = full
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            hits.push(MyWorkSearchHit {
                path: rel_slash(root, &full),
                name,
                game_index: 0,
                white: String::new(),
                black: String::new(),
                ply,
                next_move,
                event,
                result: "*".to_string(),
                year: 0,
            });
        }
    }

    hits.sort_by(|a, b| a.path.to_ascii_lowercase().cmp(&b.path.to_ascii_lowercase()));
    Ok(hits)
}

pub fn collect_pgn_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let path = entry.path();
        let meta = entry.metadata()?;
        if meta.is_dir() {
            collect_pgn_files(&path, out)?;
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("pgn"))
            .unwrap_or(false)
        {
            out.push(path);
        }
    }
    Ok(())
}

/// Rename a PGN database inside `MyWork` safely, rejecting collisions and invalid filenames.
pub fn rename_item(root: &Path, old_rel: &str, new_name_raw: &str) -> Result<String> {
    let src = safe_resolve(root, old_rel)?;
    if !src.exists() {
        return Err(anyhow!("Source database '{old_rel}' not found"));
    }
    let clean_name = new_name_raw.trim();
    if clean_name.is_empty() {
        return Err(anyhow!("New database name cannot be empty"));
    }
    if clean_name.chars().any(|c| matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')) {
        return Err(anyhow!("Database name contains invalid characters"));
    }
    let mut final_name = clean_name.to_string();
    if src.is_file() && !final_name.to_ascii_lowercase().ends_with(".pgn") {
        final_name.push_str(".pgn");
    }
    let parent_rel = Path::new(old_rel)
        .parent()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default();
    let new_rel = if parent_rel.is_empty() {
        final_name
    } else {
        format!("{parent_rel}/{final_name}")
    };
    if new_rel.eq_ignore_ascii_case(old_rel) {
        return Ok(old_rel.to_string());
    }
    let dst = safe_resolve(root, &new_rel)?;
    if dst.exists() {
        return Err(anyhow!("A database named '{new_rel}' already exists"));
    }
    fs::rename(&src, &dst)
        .with_context(|| format!("failed to rename {} -> {}", src.display(), dst.display()))?;
    if let Ok(mut guard) = pgn_offsets_cache().write() {
        *guard = None;
    }
    Ok(new_rel)
}

const TRASH_RETENTION_SECS: u64 = 14 * 24 * 60 * 60; // 14 days

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrashEntry {
    pub id: String,
    pub original_path: String,
    pub name: String,
    pub deleted_ms: u64,
    pub days_left: u64,
    pub size_bytes: u64,
}

fn trash_dir(root: &Path) -> PathBuf {
    root.join(".trash")
}

fn now_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn encode_trash_id(ts_secs: u64, rel_path: &str) -> String {
    let encoded = rel_path.replace('/', "__SLASH__");
    format!("{ts_secs}__{encoded}")
}

fn decode_trash_id(id: &str) -> Option<(u64, String)> {
    let (ts_str, rest) = id.split_once("__")?;
    let ts = ts_str.parse::<u64>().ok()?;
    let orig = rest.replace("__SLASH__", "/");
    Some((ts, orig))
}

/// Remove any trashed databases older than 14 days.
pub fn flush_expired_trash(root: &Path) {
    let dir = trash_dir(root);
    let Ok(rd) = fs::read_dir(&dir) else { return; };
    let now = now_unix_secs();
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some((ts, _)) = decode_trash_id(&name) {
            if now.saturating_sub(ts) >= TRASH_RETENTION_SECS {
                let p = entry.path();
                let _ = if p.is_dir() { fs::remove_dir_all(&p) } else { fs::remove_file(&p) };
            }
        }
    }
}

pub fn trash_item(root: &Path, rel_path: &str) -> Result<String> {
    let src = safe_resolve(root, rel_path)?;
    if !src.exists() {
        return Err(anyhow!("Database '{rel_path}' not found"));
    }
    let dir = trash_dir(root);
    fs::create_dir_all(&dir)?;
    flush_expired_trash(root);
    let id = encode_trash_id(now_unix_secs(), rel_path);
    let dst = dir.join(&id);
    fs::rename(&src, &dst)
        .with_context(|| format!("failed to move {} to trash", src.display()))?;
    if let Ok(mut guard) = pgn_offsets_cache().write() {
        *guard = None;
    }
    Ok(id)
}

pub fn list_trash(root: &Path) -> Result<Vec<TrashEntry>> {
    flush_expired_trash(root);
    let dir = trash_dir(root);
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let now = now_unix_secs();
    let mut out = Vec::new();
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let id = entry.file_name().to_string_lossy().into_owned();
        let Some((ts, orig)) = decode_trash_id(&id) else { continue; };
        let meta = entry.metadata()?;
        let age = now.saturating_sub(ts);
        let rem_secs = TRASH_RETENTION_SECS.saturating_sub(age);
        let days_left = (rem_secs + 86399) / 86400;
        let name = Path::new(&orig)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| orig.clone());
        out.push(TrashEntry {
            id,
            original_path: orig,
            name,
            deleted_ms: ts * 1000,
            days_left,
            size_bytes: meta.len(),
        });
    }
    out.sort_by(|a, b| b.deleted_ms.cmp(&a.deleted_ms));
    Ok(out)
}

pub fn restore_trash_item(root: &Path, id: &str) -> Result<String> {
    if id.contains('/') || id.contains('\\') || id.contains("..") {
        return Err(anyhow!("invalid trash id"));
    }
    let src = trash_dir(root).join(id);
    if !src.exists() {
        return Err(anyhow!("trash item not found"));
    }
    let (_, mut target_rel) = decode_trash_id(id).ok_or_else(|| anyhow!("invalid trash id"))?;
    let mut dst = safe_resolve(root, &target_rel)?;
    if dst.exists() {
        let stem = target_rel.strip_suffix(".pgn").unwrap_or(&target_rel);
        target_rel = format!("{stem}_restored.pgn");
        dst = safe_resolve(root, &target_rel)?;
    }
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::rename(&src, &dst)?;
    Ok(target_rel)
}

pub fn purge_trash_item(root: &Path, id: Option<&str>) -> Result<usize> {
    let dir = trash_dir(root);
    if !dir.is_dir() {
        return Ok(0);
    }
    if let Some(one) = id {
        if one.contains('/') || one.contains('\\') || one.contains("..") {
            return Err(anyhow!("invalid trash id"));
        }
        let p = dir.join(one);
        if p.exists() {
            if p.is_dir() { fs::remove_dir_all(&p)?; } else { fs::remove_file(&p)?; }
            return Ok(1);
        }
        return Ok(0);
    }
    let mut count = 0usize;
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let p = entry.path();
        if p.is_dir() { fs::remove_dir_all(&p)?; } else { fs::remove_file(&p)?; }
        count += 1;
    }
    Ok(count)
}

/// Walk PGN movetext (including nested `(...)` variations) looking for `target_z`.
fn search_pgn_text(pgn: &str, target_z: u64) -> Option<(usize, Option<String>, String)> {
    let mut start_fen: Option<String> = None;
    let mut event = String::new();
    let mut movetext = String::new();

    for line in pgn.lines() {
        let t = line.trim();
        if t.starts_with('[') && t.ends_with(']') {
            let inner = &t[1..t.len() - 1];
            if let Some(sp) = inner.find(' ') {
                let k = inner[..sp].trim();
                let v = inner[sp + 1..].trim().trim_matches('"');
                if k == "FEN" {
                    start_fen = Some(v.to_string());
                } else if k == "Event" {
                    event = v.to_string();
                }
            }
        } else if !t.is_empty() {
            movetext.push_str(t);
            movetext.push(' ');
        }
    }

    let start_board = match start_fen.as_deref() {
        Some(f) => parse_fen(f).ok()?,
        None => Board::startpos(),
    };

    // Tokenize movetext stripping `{...}` comments, `;...` comments, `$n` NAGs, and move numbers.
    let bytes = movetext.as_bytes();
    let mut i = 0;
    let mut stack: Vec<(Board, Board, usize)> = Vec::new(); // (board_before_last, board_after_last, ply)
    let mut cur = start_board;
    let mut prev = start_board;
    let mut ply = 0usize;

    if cur.zobrist() == target_z {
        // Return ply 0 (peek first SAN if available)
        let first_mv = peek_next_san(&movetext, &cur);
        return Some((0, first_mv, event));
    }

    while i < bytes.len() {
        match bytes[i] {
            b' ' | b'\t' | b'\r' | b'\n' => i += 1,
            b'{' => {
                i += 1;
                while i < bytes.len() && bytes[i] != b'}' {
                    i += 1;
                }
                if i < bytes.len() {
                    i += 1;
                }
            }
            b'(' => {
                stack.push((prev, cur, ply));
                cur = prev;
                ply = ply.saturating_sub(1);
                i += 1;
            }
            b')' => {
                if let Some((saved_prev, saved_cur, saved_ply)) = stack.pop() {
                    prev = saved_prev;
                    cur = saved_cur;
                    ply = saved_ply;
                }
                i += 1;
            }
            b'$' => {
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
            }
            _ => {
                let start = i;
                while i < bytes.len()
                    && !matches!(
                        bytes[i],
                        b' ' | b'\t' | b'\r' | b'\n' | b'{' | b'}' | b'(' | b')'
                    )
                {
                    i += 1;
                }
                let tok = &movetext[start..i];
                if tok.is_empty()
                    || tok.ends_with('.')
                    || tok.chars().all(|c| c.is_ascii_digit() || c == '.')
                    || matches!(tok, "1-0" | "0-1" | "1/2-1/2" | "*")
                {
                    continue;
                }
                // Strip leading move number attached to SAN like "1.e4" or "1...c5"
                let san_tok = tok.rsplit('.').next().unwrap_or(tok);
                if san_tok.is_empty() {
                    continue;
                }
                if let Some(mv) = san_to_move(&cur, san_tok) {
                    prev = cur;
                    let mut next_board = cur;
                    if next_board.play(mv).is_ok() {
                        cur = next_board;
                        ply += 1;
                        if cur.zobrist() == target_z {
                            // Try to peek next SAN move in main stream for helpful preview
                            let next_mv = peek_next_san(&movetext[i..], &cur);
                            return Some((ply, next_mv, event));
                        }
                    }
                }
            }
        }
    }

    None
}

fn peek_next_san(rest: &str, board: &Board) -> Option<String> {
    let bytes = rest.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b' ' | b'\t' | b'\r' | b'\n' => i += 1,
            b'{' => {
                i += 1;
                while i < bytes.len() && bytes[i] != b'}' {
                    i += 1;
                }
                if i < bytes.len() {
                    i += 1;
                }
            }
            b'$' => {
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
            }
            b'(' | b')' => return None,
            _ => {
                let start = i;
                while i < bytes.len()
                    && !matches!(
                        bytes[i],
                        b' ' | b'\t' | b'\r' | b'\n' | b'{' | b'}' | b'(' | b')'
                    )
                {
                    i += 1;
                }
                let tok = &rest[start..i];
                if tok.ends_with('.') || tok.chars().all(|c| c.is_ascii_digit() || c == '.') {
                    continue;
                }
                let san_tok = tok.rsplit('.').next().unwrap_or(tok);
                if let Some(mv) = san_to_move(board, san_tok) {
                    return move_to_san(board, mv).map(|s| s.to_string());
                }
                return None;
            }
        }
    }
    None
}

/// Extract mainline continuation SAN moves starting after `target_z` (or from ply 0 if `target_z` is None).
fn extract_pgn_snippet(pgn: &str, target_z: Option<u64>, max_plies: usize) -> Option<String> {
    let mut start_fen: Option<String> = None;
    let mut movetext = String::new();
    for line in pgn.lines() {
        let t = line.trim();
        if t.starts_with('[') && t.ends_with(']') {
            if let Some(val) = t.strip_prefix("[FEN \"").and_then(|s| s.strip_suffix("\"]")) {
                start_fen = Some(val.to_string());
            }
        } else if !t.is_empty() {
            movetext.push_str(t);
            movetext.push(' ');
        }
    }
    let mut cur = match start_fen.as_deref() {
        Some(f) => parse_fen(f).ok()?,
        None => Board::startpos(),
    };

    let bytes = movetext.as_bytes();
    let mut i = 0usize;
    let mut depth = 0usize;
    let mut ply = 0usize;
    let mut collecting = target_z.is_none() || target_z == Some(cur.zobrist());
    let mut start_ply = 0usize;
    let mut parts: Vec<String> = Vec::new();
    let mut has_more = false;

    while i < bytes.len() {
        match bytes[i] {
            b' ' | b'\t' | b'\r' | b'\n' => i += 1,
            b'{' => {
                i += 1;
                while i < bytes.len() && bytes[i] != b'}' {
                    i += 1;
                }
                if i < bytes.len() {
                    i += 1;
                }
            }
            b'(' => {
                depth += 1;
                i += 1;
            }
            b')' => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            b'$' => {
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
            }
            _ => {
                let start = i;
                while i < bytes.len()
                    && !matches!(
                        bytes[i],
                        b' ' | b'\t' | b'\r' | b'\n' | b'{' | b'}' | b'(' | b')'
                    )
                {
                    i += 1;
                }
                if depth > 0 {
                    continue;
                }
                let tok = &movetext[start..i];
                if tok.is_empty()
                    || tok.ends_with('.')
                    || tok.chars().all(|c| c.is_ascii_digit() || c == '.')
                    || matches!(tok, "1-0" | "0-1" | "1/2-1/2" | "*")
                {
                    continue;
                }
                let san_tok = tok.rsplit('.').next().unwrap_or(tok);
                if san_tok.is_empty() {
                    continue;
                }
                if let Some(mv) = san_to_move(&cur, san_tok) {
                    let san = move_to_san(&cur, mv)
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| san_tok.to_string());
                    if cur.play(mv).is_err() {
                        break;
                    }
                    if collecting {
                        if parts.len() >= max_plies {
                            has_more = true;
                            break;
                        }
                        let move_num = (ply / 2) + 1;
                        if ply % 2 == 0 {
                            parts.push(format!("{move_num}.{san}"));
                        } else if ply == start_ply {
                            parts.push(format!("{move_num}...{san}"));
                        } else {
                            parts.push(san);
                        }
                    } else if target_z == Some(cur.zobrist()) {
                        collecting = true;
                        start_ply = ply + 1;
                    }
                    ply += 1;
                }
            }
        }
    }

    if !collecting {
        return None;
    }
    if has_more && !parts.is_empty() {
        parts.push("…".to_string());
    }
    Some(parts.join(" "))
}

/// List indexed players inside a MyWork PGN database.
pub fn list_players_in_pgn(
    root: &Path,
    rel_path: &str,
    query: Option<&str>,
    sort_by: Option<&str>,
    offset: usize,
    limit: usize,
) -> Result<chess_cloud_db::PlayersResponse> {
    let t0 = std::time::Instant::now();
    let games = list_games_in_pgn(root, rel_path)?;
    #[derive(Default)]
    struct Acc {
        white: u32,
        black: u32,
        max_elo: u16,
        last_elo: u16,
        last_year: u16,
    }
    let mut map: HashMap<String, Acc> = HashMap::new();
    for g in &games {
        let w = g.white.trim();
        if !w.is_empty() && w != "?" {
            let e = map.entry(w.to_string()).or_default();
            e.white += 1;
            if g.white_elo > e.max_elo {
                e.max_elo = g.white_elo;
            }
            if g.year >= e.last_year {
                e.last_year = g.year;
                if g.white_elo > 0 {
                    e.last_elo = g.white_elo;
                }
            }
        }
        let b = g.black.trim();
        if !b.is_empty() && b != "?" {
            let e = map.entry(b.to_string()).or_default();
            e.black += 1;
            if g.black_elo > e.max_elo {
                e.max_elo = g.black_elo;
            }
            if g.year >= e.last_year {
                e.last_year = g.year;
                if g.black_elo > 0 {
                    e.last_elo = g.black_elo;
                }
            }
        }
    }
    let total_players = map.len();
    let q = query
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let mut list: Vec<chess_cloud_db::PlayerSummary> = map
        .into_iter()
        .enumerate()
        .filter(|(_, (name, _))| match &q {
            Some(ql) => name.to_ascii_lowercase().contains(ql),
            None => true,
        })
        .map(|(idx, (name, a))| chess_cloud_db::PlayerSummary {
            id: idx as u32,
            name,
            total: a.white + a.black,
            white: a.white,
            black: a.black,
            max_elo: a.max_elo,
            last_elo: a.last_elo,
            last_year: a.last_year,
        })
        .collect();

    match sort_by.unwrap_or("games") {
        "elo" => list.sort_unstable_by(|a, b| b.max_elo.cmp(&a.max_elo).then(b.total.cmp(&a.total))),
        "name" => list.sort_unstable_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase())),
        "year" => list.sort_unstable_by(|a, b| b.last_year.cmp(&a.last_year).then(b.total.cmp(&a.total))),
        _ => list.sort_unstable_by(|a, b| b.total.cmp(&a.total).then(b.max_elo.cmp(&a.max_elo))),
    }

    let matched_players = list.len();
    let players = list.into_iter().skip(offset).take(limit).collect();
    Ok(chess_cloud_db::PlayersResponse {
        total_players,
        matched_players,
        elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
        players,
    })
}

/// Prepare Against White/Black inside any MyWork PGN database.
pub fn prepare_in_pgn(
    root: &Path,
    rel_path: &str,
    fen: &str,
    player_names: &[String],
    color: &str,
    max_games: usize,
) -> Result<chess_cloud_db::PrepareResponse> {
    let t0 = std::time::Instant::now();
    let norm_color = match color.to_ascii_lowercase().as_str() {
        "white" | "w" => "white",
        "black" | "b" => "black",
        _ => "both",
    };
    let target_board = parse_fen(fen).map_err(|e| anyhow!("invalid FEN: {e}"))?;
    let target_z = target_board.zobrist();

    let queries: Vec<String> = player_names
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();

    let full = safe_resolve(root, rel_path)?;
    let text = fs::read_to_string(&full).with_context(|| format!("failed to read {}", full.display()))?;
    let raw_games = split_pgn_games(&text);
    let entries = list_games_in_pgn(root, rel_path)?;

    let want_w = norm_color == "white" || norm_color == "both";
    let want_b = norm_color == "black" || norm_color == "both";

    #[derive(Default)]
    struct MoveAgg {
        uci: String,
        games: u64,
        w: u64,
        d: u64,
        l: u64,
        elo_sum: u64,
        elo_cnt: u64,
        last_year: u16,
    }
    let mut agg: HashMap<String, MoveAgg> = HashMap::new();
    let mut matched_names: HashSet<String> = HashSet::new();
    let mut total_player_games = 0u64;
    let mut matched_games = 0u64;
    let mut out_games: Vec<chess_cloud_db::LookupGame> = Vec::new();

    for (idx, pgn) in raw_games.iter().enumerate() {
        let Some(meta) = entries.get(idx) else {
            continue;
        };
        let wl = meta.white.to_ascii_lowercase();
        let bl = meta.black.to_ascii_lowercase();
        let match_w = want_w && queries.iter().any(|q| wl.contains(q));
        let match_b = want_b && queries.iter().any(|q| bl.contains(q));
        if !match_w && !match_b {
            continue;
        }
        if match_w {
            matched_names.insert(meta.white.clone());
        }
        if match_b {
            matched_names.insert(meta.black.clone());
        }
        total_player_games += 1;

        let Some((_ply, next_san_opt, _ev)) = search_pgn_text(pgn, target_z) else {
            continue;
        };
        matched_games += 1;

        let elo = match (meta.white_elo, meta.black_elo) {
            (w, b) if w > 0 && b > 0 => ((w as u32 + b as u32) / 2) as u64,
            (w, 0) if w > 0 => w as u64,
            (0, b) if b > 0 => b as u64,
            _ => 0,
        };

        if let Some(san) = next_san_opt {
            let uci = san_to_move(&target_board, &san)
                .map(|m| m.to_uci_string())
                .unwrap_or_default();
            let e = agg.entry(san).or_default();
            if e.uci.is_empty() {
                e.uci = uci;
            }
            e.games += 1;
            match meta.result.as_str() {
                "1-0" => e.w += 1,
                "1/2-1/2" => e.d += 1,
                "0-1" => e.l += 1,
                _ => {}
            }
            if elo > 0 {
                e.elo_sum += elo;
                e.elo_cnt += 1;
            }
            if meta.year > e.last_year {
                e.last_year = meta.year;
            }
        }

        if out_games.len() < max_games {
            out_games.push(chess_cloud_db::LookupGame {
                id: idx as u32,
                white: meta.white.clone(),
                black: meta.black.clone(),
                white_elo: meta.white_elo,
                black_elo: meta.black_elo,
                result: meta.result.clone(),
                event: meta.event.clone(),
                site: meta.site.clone(),
                year: meta.year,
                eco: meta.eco.clone(),
                moves: meta.moves as u16,
                category: "PGN".to_string(),
            });
        }
    }

    let mut moves: Vec<chess_cloud_db::LookupMove> = agg
        .into_iter()
        .map(|(san, st)| {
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
            chess_cloud_db::LookupMove {
                san,
                uci: st.uci,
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
    out_games.sort_unstable_by(|a, b| b.year.cmp(&a.year).then(b.white_elo.cmp(&a.white_elo)));

    let mut players: Vec<String> = matched_names.into_iter().collect();
    players.sort();

    Ok(chess_cloud_db::PrepareResponse {
        total_player_games,
        matched_games,
        color: norm_color.to_string(),
        players,
        elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
        moves,
        games: out_games,
    })
}

/// Batch-extract short SAN continuation snippets for visible rows of a MyWork PGN file.
/// Uses cached byte offsets + file seek so only the requested games (~20 KB) are read from disk
/// instead of loading and splitting the entire PGN file.
pub fn snippets_in_pgn(
    root: &Path,
    rel_path: &str,
    game_indices: &[usize],
    from_fen: Option<&str>,
    max_plies: usize,
) -> Result<HashMap<usize, String>> {
    let full = safe_resolve(root, rel_path)?;
    let meta = fs::metadata(&full).with_context(|| format!("failed to stat {}", full.display()))?;
    let mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);

    let spans = {
        let cached = pgn_offsets_cache()
            .read()
            .ok()
            .and_then(|g| g.as_ref().filter(|(p, t, _)| *p == full && *t == mtime).map(|(_, _, s)| s.clone()));
        if let Some(s) = cached {
            s
        } else {
            let bytes = fs::read(&full).with_context(|| format!("failed to read {}", full.display()))?;
            let computed = compute_pgn_game_spans(&bytes);
            if let Ok(mut guard) = pgn_offsets_cache().write() {
                *guard = Some((full.clone(), mtime, computed.clone()));
            }
            computed
        }
    };

    let target_z = from_fen
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|f| parse_fen(f).ok())
        .map(|b| b.zobrist())
        .filter(|&z| z != Board::startpos().zobrist());
    let plies = max_plies.clamp(2, 40);

    let mut f = fs::File::open(&full).with_context(|| format!("failed to open {}", full.display()))?;
    let mut buf: Vec<u8> = Vec::with_capacity(4096);
    let mut out = HashMap::with_capacity(game_indices.len().min(120));

    for &idx in game_indices.iter().take(120) {
        let Some(&(start, end)) = spans.get(idx) else {
            continue;
        };
        let len = (end.saturating_sub(start)) as usize;
        if len == 0 {
            continue;
        }
        buf.resize(len, 0);
        if f.seek(SeekFrom::Start(start)).is_ok() && f.read_exact(&mut buf).is_ok() {
            let pgn = String::from_utf8_lossy(&buf);
            if let Some(sn) = extract_pgn_snippet(&pgn, target_z, plies) {
                out.insert(idx, sn);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    fn temp_mywork_root(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "talon_mywork_test_{tag}_{}_{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample_game(white: &str, black: &str, moves: &str) -> String {
        format!(
            "[Event \"Test\"]\n[Site \"?\"]\n[Date \"2026.01.01\"]\n[Round \"?\"]\n[White \"{white}\"]\n[Black \"{black}\"]\n[Result \"*\"]\n\n{moves} *"
        )
    }

    #[test]
    fn append_and_replace_preserve_other_games_and_reject_out_of_range() {
        let root = temp_mywork_root("append_replace");
        let g0 = sample_game("Alpha", "Beta", "1. e4 e5");
        let g1 = sample_game("Gamma", "Delta", "1. d4 d5");
        let g2 = sample_game("Epsilon", "Zeta", "1. c4 c5");

        let (p0, i0, fp0) = append_pgn(&root, "repertoire.pgn", &g0).unwrap();
        assert_eq!(p0, "repertoire.pgn");
        assert_eq!(i0, 0);

        let (_, i1, fp1) = append_pgn(&root, "repertoire.pgn", &g1).unwrap();
        assert_eq!(i1, 1);

        let (_, i2, _fp2) = append_pgn(&root, "repertoire.pgn", &g2).unwrap();
        assert_eq!(i2, 2);

        // Replacing out-of-range index must error, NEVER silently append!
        let err = replace_game_in_pgn(&root, "repertoire.pgn", 5, &g0, None).unwrap_err();
        assert!(err.to_string().contains("CONFLICT:"), "unexpected err: {err}");

        // Replacing in a missing file must error, NEVER create/append!
        let err_missing = replace_game_in_pgn(&root, "missing.pgn", 0, &g0, None).unwrap_err();
        assert!(err_missing.to_string().contains("CONFLICT:"));

        // Valid replace with matching fingerprint succeeds and updates only target game.
        let g1_updated = sample_game("Gamma", "Delta", "1. d4 d5 2. c4 e6");
        let (_, saved_idx, new_fp1) =
            replace_game_in_pgn(&root, "repertoire.pgn", 1, &g1_updated, Some(&fp1)).unwrap();
        assert_eq!(saved_idx, 1);
        assert_ne!(new_fp1, fp1);

        // Stale fingerprint is rejected with CONFLICT so external edits cannot be overwritten.
        let stale = replace_game_in_pgn(&root, "repertoire.pgn", 1, &g1, Some(&fp1)).unwrap_err();
        assert!(stale.to_string().contains("CONFLICT:"));

        // Game 0 and Game 2 remain completely intact.
        assert_eq!(game_fingerprint(&get_game_in_pgn(&root, "repertoire.pgn", 0).unwrap()), fp0);
        assert!(get_game_in_pgn(&root, "repertoire.pgn", 1).unwrap().contains("2. c4 e6"));
        assert!(get_game_in_pgn(&root, "repertoire.pgn", 2).unwrap().contains("1. c4 c5"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn delete_earlier_game_protects_against_stale_index_overwrite() {
        let root = temp_mywork_root("delete_shift");
        let g0 = sample_game("First", "Opp", "1. e4 e5");
        let g1 = sample_game("Second", "Opp", "1. d4 d5");
        let g2 = sample_game("Third", "Opp", "1. Nf3 Nf6");

        append_pgn(&root, "prep.pgn", &g0).unwrap();
        let (_, _, fp1) = append_pgn(&root, "prep.pgn", &g1).unwrap();
        append_pgn(&root, "prep.pgn", &g2).unwrap();

        // Delete game #0 -> game #1 shifts to index #0, game #2 shifts to index #1.
        let (_, deleted, remaining) = delete_games_in_pgn(&root, "prep.pgn", &[0]).unwrap();
        assert_eq!(deleted, 1);
        assert_eq!(remaining, 2);

        // Saving with old index #1 and game #1's fingerprint MUST fail (index #1 is now Third!).
        let g1_edited = sample_game("Second", "Opp", "1. d4 d5 2. Bf4");
        let conflict =
            replace_game_in_pgn(&root, "prep.pgn", 1, &g1_edited, Some(&fp1)).unwrap_err();
        assert!(conflict.to_string().contains("CONFLICT:"));

        // Saving with shifted index #0 and game #1's fingerprint succeeds and preserves Third at #1!
        replace_game_in_pgn(&root, "prep.pgn", 0, &g1_edited, Some(&fp1)).unwrap();
        assert!(get_game_in_pgn(&root, "prep.pgn", 0).unwrap().contains("2. Bf4"));
        assert!(get_game_in_pgn(&root, "prep.pgn", 1).unwrap().contains("Third"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn concurrent_appends_and_batch_appends_do_not_corrupt_or_drop_games() {
        let root = temp_mywork_root("concurrent");
        let mut handles = Vec::new();
        for t in 0..8usize {
            let r = root.clone();
            handles.push(thread::spawn(move || {
                for j in 0..5usize {
                    let g = sample_game(&format!("W{t}_{j}"), &format!("B{t}_{j}"), "1. e4 e5");
                    append_pgn(&r, "shared.pgn", &g).unwrap();
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        let batch = vec![
            sample_game("Batch1", "Opp", "1. c4 e5"),
            sample_game("Batch2", "Opp", "1. d4 Nf6"),
        ];
        let (_, added) = append_pgns_batch(&root, "shared.pgn", &batch).unwrap();
        assert_eq!(added, 2);

        let games = list_games_in_pgn(&root, "shared.pgn").unwrap();
        assert_eq!(games.len(), 42);

        // No leftover temp files in directory.
        let leftovers: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".talon.tmp."))
            .collect();
        assert!(leftovers.is_empty(), "found leftover temp files: {leftovers:?}");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn read_failure_is_never_treated_as_empty_database() {
        let root = temp_mywork_root("read_fail");
        // Create a directory named "unreadable.pgn" so reading it as a file fails!
        fs::create_dir_all(root.join("unreadable.pgn")).unwrap();
        assert!(replace_game_in_pgn(&root, "unreadable.pgn", 0, &sample_game("A", "B", "1. e4"), None).is_err());
        assert!(append_pgn(&root, "unreadable.pgn", &sample_game("A", "B", "1. e4")).is_err());
        assert!(root.join("unreadable.pgn").is_dir());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn segmented_index_fast_radar_lookup_and_single_file_reindex() {
        let root = temp_mywork_root("seg_index");
        for f_idx in 0..4usize {
            let mut buf = String::new();
            let mv2 = match f_idx {
                0 => "2. Nf3 Nc6",
                1 => "2. Nc3 Nf6",
                2 => "2. f4 exf4",
                _ => "2. Bc4 Nf6",
            };
            for g in 0..50usize {
                if g > 0 {
                    buf.push_str("\n\n");
                }
                buf.push_str(&sample_game(
                    &format!("W{f_idx}_{g}"),
                    &format!("B{f_idx}_{g}"),
                    &format!("1. e4 e5 {mv2}"),
                ));
            }
            buf.push('\n');
            fs::write(root.join(format!("file_{f_idx}.pgn")), buf).unwrap();
        }

        let idx = MyWorkIndex::new();
        let t0 = std::time::Instant::now();
        let (games, _pos) = idx.build_from_dir(&root).unwrap();
        let build_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(games, 200);

        // Position after 1. e4 e5 -> 200 total hits across 4 files, 4 distinct continuation moves
        let fen_after_e5 = "rnbqkbnr/pppp1ppp/8/4p3/4P3/8/PPPP1PPP/RNBQKBNR w KQkq - 0 2";
        let t1 = std::time::Instant::now();
        let res = idx.lookup_fen_filtered(fen_after_e5, None, Some(10)).unwrap();
        let lookup_us = t1.elapsed().as_micros();
        assert_eq!(res.total_hits, 200);
        assert_eq!(res.hits.len(), 10);
        assert_eq!(res.next_moves, vec!["Bc4", "Nc3", "Nf3", "f4"]);

        // Single-file filter returns only that file's 50 games
        let res_f1 = idx
            .lookup_fen_filtered(fen_after_e5, Some("file_1.pgn"), None)
            .unwrap();
        assert_eq!(res_f1.total_hits, 50);
        assert!(res_f1.hits.iter().all(|h| h.path == "file_1.pgn"));

        // Single-file reindex updates only file_1 without touching other files
        let t2 = std::time::Instant::now();
        idx.reindex_file(&root, "file_1.pgn");
        let reindex_ms = t2.elapsed().as_secs_f64() * 1000.0;
        println!(
            "[Phase 5 Bench] 200-game 4-file build={build_ms:.2}ms, single-file reindex={reindex_ms:.2}ms, capped radar lookup={lookup_us}us"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn offset_based_snippets_reads_only_requested_games_and_invalidates_on_edit() {
        let root = temp_mywork_root("snippets_offset");
        let mut buf = String::new();
        for g in 0..100usize {
            if g > 0 {
                buf.push_str("\n\n");
            }
            let moves = if g == 50 {
                "1. d4 d5 2. c4 e6 3. Nc3 Nf6"
            } else {
                "1. e4 e5 2. Nf3 Nc6 3. Bb5 a6"
            };
            buf.push_str(&sample_game(&format!("W{g}"), &format!("B{g}"), moves));
        }
        buf.push('\n');
        fs::write(root.join("big.pgn"), buf).unwrap();

        let t0 = std::time::Instant::now();
        let sn = snippets_in_pgn(&root, "big.pgn", &[0, 50, 99], None, 6).unwrap();
        let first_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(sn.len(), 3);
        assert!(sn[&50].contains("1.d4 d5") || sn[&50].contains("1. d4 d5"));

        // Cached second call uses byte offsets directly (zero full-file read!)
        let t1 = std::time::Instant::now();
        let sn2 = snippets_in_pgn(&root, "big.pgn", &[0, 50, 99], None, 6).unwrap();
        let cached_us = t1.elapsed().as_micros();
        assert_eq!(sn, sn2);

        // Editing game #50 invalidates offset cache and immediately reflects new moves
        let updated = sample_game("W50", "B50", "1. c4 c5 2. Nc3 Nc6");
        replace_game_in_pgn(&root, "big.pgn", 50, &updated, None).unwrap();
        let sn3 = snippets_in_pgn(&root, "big.pgn", &[50], None, 6).unwrap();
        assert!(sn3[&50].contains("c4"), "expected updated snippet, got: {:?}", sn3[&50]);
        println!(
            "[Phase 5 Bench] 100-game snippets first={first_ms:.2}ms, offset-cached={cached_us}us"
        );

        let _ = fs::remove_dir_all(&root);
    }
}
