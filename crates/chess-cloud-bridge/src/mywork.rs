use anyhow::{anyhow, Context, Result};
use gigachess::fen::parse_fen;
use gigachess::san::{move_to_san, san_to_move};
use gigachess::Board;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Component, Path, PathBuf};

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
    pub moves: usize,
    pub pgn: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MyWorkSearchHit {
    pub path: String,
    pub name: String,
    pub ply: usize,
    pub next_move: Option<String>,
    pub event: String,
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

/// List all games inside a `.pgn` file in `MyWork` with parsed headers & move count.
pub fn list_games_in_pgn(root: &Path, rel_path: &str) -> Result<Vec<MyWorkGameEntry>> {
    let text = read_pgn(root, rel_path)?;
    let chunks = split_pgn_games(&text);
    let mut out = Vec::with_capacity(chunks.len());
    for (idx, chunk) in chunks.into_iter().enumerate() {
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
        out.push(MyWorkGameEntry {
            index: idx + 1,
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
            moves: max_mv,
            pgn: chunk,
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
