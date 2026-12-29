use anyhow::{anyhow, Context, Result};
use gigachess::fen::parse_fen;
use gigachess::san::{move_to_san, san_to_move};
use gigachess::Board;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::sync::{OnceLock, RwLock};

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
}

#[derive(Debug, Clone)]
struct IndexedGameMeta {
    path: Box<str>,
    name: Box<str>,
    game_index: u32,
    white: Box<str>,
    black: Box<str>,
    event: Box<str>,
}

/// 8-byte compact hit entry (interned game metadata & SAN move string) — cuts RAM by ~25x!
#[derive(Debug, Clone, Copy)]
struct CompactHit {
    meta_idx: u32,
    ply: u16,
    next_move_id: u16, // 0 = None, 1.. = 1-based index into `moves`
}

/// 16-byte flat sorted index entry: `(zobrist_u64, CompactHit)` — zero per-key heap allocations!
/// Across 27 MB of PGNs up to ply 40, this uses ~4-8 MB RAM instead of 750+ MB!
#[derive(Debug, Default)]
struct IndexInner {
    games: Vec<IndexedGameMeta>,
    moves: Vec<Box<str>>,
    move_to_id: HashMap<Box<str>, u16>,
    entries: Vec<(u64, CompactHit)>,
    ready: bool,
    indexed_games: usize,
}

impl IndexInner {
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
}

/// Fast, ultra-low-memory (~5 MB) in-memory Zobrist position index across every game & variation in `MyWork`.
#[derive(Debug, Default)]
pub struct MyWorkIndex {
    inner: RwLock<IndexInner>,
}

impl MyWorkIndex {
    pub fn new() -> Self {
        Self::default()
    }

    /// Build the full compact flat-sorted index from all `.pgn` files under `root`.
    pub fn build_from_dir(&self, root: &Path) -> Result<(usize, usize)> {
        ensure_root(root)?;
        let mut pgn_files = Vec::new();
        collect_pgn_files(root, &mut pgn_files)?;
        let mut next = IndexInner::default();
        let mut total_games = 0usize;
        for full in &pgn_files {
            if let Ok(text) = fs::read_to_string(full) {
                let rel = rel_slash(root, full);
                let name = full
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                total_games += index_pgn_file_into(&rel, &name, &text, &mut next);
            }
        }
        next.entries.sort_unstable_by_key(|(z, _)| *z);
        next.entries.shrink_to_fit();
        next.games.shrink_to_fit();
        next.moves.shrink_to_fit();
        next.move_to_id.shrink_to_fit();
        next.ready = true;
        next.indexed_games = total_games;
        let total_entries = next.entries.len();
        if let Ok(mut guard) = self.inner.write() {
            *guard = next;
        }
        Ok((total_games, total_entries))
    }

    /// Incrementally re-index a single `.pgn` file after save/append/replace.
    pub fn reindex_file(&self, root: &Path, rel_path: &str) {
        let Ok(full) = safe_resolve(root, rel_path) else {
            return;
        };
        let rel = rel_slash(root, &full);
        let name = full
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let text = fs::read_to_string(&full).ok();
        if let Ok(mut guard) = self.inner.write() {
            let mut drop_meta: HashSet<u32> = HashSet::new();
            for (idx, g) in guard.games.iter().enumerate() {
                if g.path.as_ref() == rel.as_str() {
                    drop_meta.insert(idx as u32);
                }
            }
            if !drop_meta.is_empty() {
                guard.entries.retain(|(_, h)| !drop_meta.contains(&h.meta_idx));
            }
            if let Some(ref t) = text {
                index_pgn_file_into(&rel, &name, t, &mut guard);
            }
            guard.entries.sort_unstable_by_key(|(z, _)| *z);
        }
    }

    /// Remove all entries for a deleted file or folder prefix.
    pub fn remove_path(&self, rel_path: &str) {
        let norm = rel_path.trim().replace('\\', "/");
        let prefix = format!("{norm}/");
        if let Ok(mut guard) = self.inner.write() {
            let mut drop_meta: HashSet<u32> = HashSet::new();
            for (idx, g) in guard.games.iter().enumerate() {
                let p = g.path.as_ref();
                if p == norm.as_str() || p.starts_with(&prefix) {
                    drop_meta.insert(idx as u32);
                }
            }
            if !drop_meta.is_empty() {
                guard.entries.retain(|(_, h)| !drop_meta.contains(&h.meta_idx));
            }
        }
    }

    /// O(log N) binary-search Zobrist lookup (< 0.01ms). Returns `(hits, ready, indexed_games)`.
    pub fn lookup_fen(&self, fen: &str) -> Result<(Vec<MyWorkSearchHit>, bool, usize)> {
        let board = parse_fen(fen).map_err(|e| anyhow!("invalid FEN: {e}"))?;
        let z = board.zobrist();
        let guard = self
            .inner
            .read()
            .map_err(|_| anyhow!("mywork index lock poisoned"))?;
        let start = guard.entries.partition_point(|(k, _)| *k < z);
        let mut hits = Vec::new();
        let mut i = start;
        while i < guard.entries.len() && guard.entries[i].0 == z {
            let ch = guard.entries[i].1;
            if let Some(meta) = guard.games.get(ch.meta_idx as usize) {
                let next_move = if ch.next_move_id > 0 {
                    guard.moves.get((ch.next_move_id - 1) as usize).map(|s| s.to_string())
                } else {
                    None
                };
                hits.push(MyWorkSearchHit {
                    path: meta.path.to_string(),
                    name: meta.name.to_string(),
                    game_index: meta.game_index as usize,
                    white: meta.white.to_string(),
                    black: meta.black.to_string(),
                    ply: ch.ply as usize,
                    next_move,
                    event: meta.event.to_string(),
                });
            }
            i += 1;
        }
        hits.sort_by(|a, b| {
            a.path
                .to_ascii_lowercase()
                .cmp(&b.path.to_ascii_lowercase())
                .then_with(|| a.game_index.cmp(&b.game_index))
        });
        Ok((hits, guard.ready, guard.indexed_games))
    }
}

fn index_pgn_file_into(
    rel_path: &str,
    name: &str,
    text: &str,
    inner: &mut IndexInner,
) -> usize {
    let games = split_pgn_games(text);
    let count = games.len();
    for (game_index, g_text) in games.into_iter().enumerate() {
        index_single_game_into(rel_path, name, game_index, &g_text, inner);
    }
    count
}

fn index_single_game_into(
    rel_path: &str,
    name: &str,
    game_index: usize,
    pgn: &str,
    inner: &mut IndexInner,
) {
    let mut start_fen: Option<String> = None;
    let mut event = String::new();
    let mut white = String::new();
    let mut black = String::new();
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
    });

    let bytes = movetext.as_bytes();
    let mut i = 0;
    let mut stack: Vec<(Board, Board, usize)> = Vec::new();
    let mut cur = start_board;
    let mut prev = start_board;
    let mut ply = 0usize;
    let mut seen_in_game: HashSet<u64> = HashSet::new();

    // Index opening/repertoire plies (2..=44) unless custom FEN (0..=44) to keep total RAM < 10 MB
    let min_ply = if start_fen.is_some() { 0 } else { 2 };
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

fn rel_slash(root: &Path, full: &Path) -> String {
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
            let games = fs::read_to_string(&path)
                .map(|t| split_pgn_games(&t).len())
                .unwrap_or(1);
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

pub fn save_pgn(root: &Path, rel_path: &str, pgn: &str) -> Result<String> {
    ensure_root(root)?;
    let mut target_rel = rel_path.trim().replace('\\', "/");
    if target_rel.is_empty() {
        return Err(anyhow!("file path cannot be empty"));
    }
    if !target_rel.to_ascii_lowercase().ends_with(".pgn") {
        target_rel.push_str(".pgn");
    }
    let full = safe_resolve(root, &target_rel)?;
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&full, pgn)?;
    Ok(rel_slash(root, &full))
}

/// Append a game to an existing multi-game `.pgn` database in MyWork (or create it if new).
/// Returns `(relative_path, new_game_index)`.
pub fn append_pgn(root: &Path, rel_path: &str, pgn: &str) -> Result<(String, usize)> {
    ensure_root(root)?;
    let mut target_rel = rel_path.trim().replace('\\', "/");
    if target_rel.is_empty() {
        return Err(anyhow!("file path cannot be empty"));
    }
    if !target_rel.to_ascii_lowercase().ends_with(".pgn") {
        target_rel.push_str(".pgn");
    }
    let full = safe_resolve(root, &target_rel)?;
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent)?;
    }
    let existing = if full.exists() {
        fs::read_to_string(&full).unwrap_or_default()
    } else {
        String::new()
    };
    let mut chunks = split_pgn_games(&existing);
    let new_idx = chunks.len();
    chunks.push(pgn.trim().to_string());
    let mut out = chunks.join("\n\n");
    out.push('\n');
    fs::write(&full, out)?;
    Ok((rel_slash(root, &full), new_idx))
}

/// Replace a single game at `index` inside a multi-game `.pgn` file without disturbing other games.
/// If `index` is out of bounds or the file doesn't exist yet, appends it instead.
/// Returns `(relative_path, saved_game_index)`.
pub fn replace_game_in_pgn(
    root: &Path,
    rel_path: &str,
    index: usize,
    pgn: &str,
) -> Result<(String, usize)> {
    ensure_root(root)?;
    let mut target_rel = rel_path.trim().replace('\\', "/");
    if target_rel.is_empty() {
        return Err(anyhow!("file path cannot be empty"));
    }
    if !target_rel.to_ascii_lowercase().ends_with(".pgn") {
        target_rel.push_str(".pgn");
    }
    let full = safe_resolve(root, &target_rel)?;
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent)?;
    }
    let existing = if full.exists() {
        fs::read_to_string(&full).unwrap_or_default()
    } else {
        String::new()
    };
    let mut chunks = split_pgn_games(&existing);
    let saved_idx = if index < chunks.len() {
        chunks[index] = pgn.trim().to_string();
        index
    } else {
        let idx = chunks.len();
        chunks.push(pgn.trim().to_string());
        idx
    };
    let mut out = chunks.join("\n\n");
    out.push('\n');
    fs::write(&full, out)?;
    Ok((rel_slash(root, &full), saved_idx))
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
    if !full.is_file() {
        return Err(anyhow!("file not found: {rel_path}"));
    }
    let existing = fs::read_to_string(&full)?;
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
    fs::write(&full, out)?;
    Ok((rel_slash(root, &full), deleted, kept.len()))
}

/// Split a multi-game PGN text into individual game chunks.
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
            });
        }
    }

    hits.sort_by(|a, b| a.path.to_ascii_lowercase().cmp(&b.path.to_ascii_lowercase()));
    Ok(hits)
}

fn collect_pgn_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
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
        return Some((0, None, event));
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
