//! "New to you": rare opening moves from recent games, compared with the user's own files and
//! checked by Stockfish. Works only when the user presses Run.
use crate::engine::EngineLaunchConfig;
use crate::engine_profiles;
use crate::kept_dbs;
use crate::mywork;
use crate::openings::{numbered, Openings};
use crate::routes::AppState;
use crate::uci_eval::{self, Job};
use anyhow::{anyhow, bail, Context, Result};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use chess_cloud_db::format::write_atomically;
use chess_cloud_db::ideas::{self, player_key, Found, Rules, Worked};
use chess_cloud_db::DbReader;
use chrono::{Days, NaiveDate};
use gigachess::fen::parse_fen;
use gigachess::san::{move_to_san, san_to_move};
use gigachess::{Board, Color, Move};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const STORE: &str = "new_to_you.json";
/// Where ideas go that belong to none of the user's files.
const OWN_FILE: &str = "NewIdeas.pgn";
/// Games with fewer side lines are played games rather than analysis.
const SIDE_LINES: usize = 3;
/// A file is left out when a smaller share of its games has side lines. The user can still choose it.
const ANALYSED_SHARE: f64 = 0.25;
/// The longest stretch of games in one search. All of them are held in memory.
const MOST_DAYS: i64 = 366;
/// Hidden ideas that can still be shown again.
const MOST_HIDDEN: usize = 1000;
/// The most ideas in one run, before and after the engine check. Followed players do not count.
const TO_CHECK: usize = 300;
const TO_SHOW: usize = 120;
/// Moves that a merge adds, counting both sides.
const MERGED_PLIES: usize = 16;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub min_elo: u16,
    /// Percent of the elite games at the position.
    pub max_share: f64,
    /// Pawns.
    pub max_loss: f64,
    pub beyond: bool,
    pub anywhere: bool,
    /// The second evaluation is this many moves later.
    pub later: usize,
    /// Seconds a position.
    pub seconds: u64,
    /// Files that the user switched on or off. The others follow `FileInfo::auto`.
    pub files: BTreeMap<String, bool>,
}

impl Default for Settings {
    fn default() -> Self {
        Self { min_elo: 2350, max_share: 5.0, max_loss: 0.7, beyond: true, anywhere: false, later: 6, seconds: 1, files: BTreeMap::new() }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MoveOf {
    m: String,
    u: String,
}

/// A game of the user that has the position.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Home {
    pub path: String,
    pub index: usize,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Idea {
    id: String,
    white: String,
    black: String,
    we: u16,
    be: u16,
    by: String,
    elo: u16,
    res: String,
    event: String,
    site: String,
    /// yyyy-mm-dd
    date: String,
    eco: String,
    opening: String,
    full: String,
    /// The idea is the move with this number, from 0.
    ply: usize,
    mv: String,
    moves: Vec<String>,
    uci: Vec<String>,
    yours: Vec<MoveOf>,
    /// The last position in the user's files: its move number and key. Empty when there is none.
    base: Option<usize>,
    key: String,
    homes: Vec<Home>,
    times: usize,
    seen: usize,
    played: usize,
    finished: usize,
    scored: f64,
    expected: f64,
    /// Pawns. Empty without an engine.
    loss: Option<f64>,
    /// Right after the move and `later` moves later, in hundredths from White's side.
    ev: Option<[i32; 2]>,
    later: usize,
    seconds: u64,
    rank: f64,
    /// The search that found it, by its `RunInfo::id`.
    #[serde(default)]
    run: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunInfo {
    /// Seconds since 1970.
    id: u64,
    /// yyyy-mm-dd
    from: String,
    to: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Saved {
    /// "own" or "merge".
    how: String,
    path: String,
    index: usize,
    name: String,
    tag: String,
    fingerprint: String,
    /// The game before a merge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    before: Option<String>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
struct Store {
    settings: Settings,
    ideas: Vec<Idea>,
    deleted: BTreeSet<String>,
    /// Put away with Hide all. They can be shown again.
    hidden: BTreeSet<String>,
    /// The searches that ideas in the list came from, newest first.
    runs: Vec<RunInfo>,
    /// What Stockfish turned down: seconds a position, and pawns lost. Saves checking it again.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    refused: BTreeMap<String, (u64, f64)>,
    /// Player key and name.
    followed: BTreeMap<String, String>,
    saved: BTreeMap<String, Saved>,
    /// Ideas to keep that are not in a file.
    hearts: BTreeSet<String>,
    /// Opening names that the user changed.
    renamed: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, Serialize)]
struct Progress {
    stage: &'static str,
    fraction: f32,
    error: Option<String>,
    /// Something the user should know about a run that worked.
    note: Option<String>,
    /// Ideas that were not there before the last run.
    added: Option<usize>,
}

type PlayerList = Arc<Vec<(String, u16, u32)>>;

pub struct NewHub {
    path: PathBuf,
    running: AtomicBool,
    closing: AtomicBool,
    cancel: AtomicBool,
    progress: Mutex<Progress>,
    /// Read from disk at the first use.
    store: Mutex<Option<Store>>,
    /// Newest day and players, with the number of games they were worked out from.
    newest: Mutex<Option<(u64, Option<u32>)>>,
    players: Mutex<Option<(u64, PlayerList)>>,
    /// What is in each file, with its size and time.
    files: Mutex<HashMap<String, ((u64, u64), FileInfo)>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn as_date(day: u32) -> Option<NaiveDate> {
    NaiveDate::from_ymd_opt((day / 10_000) as i32, day / 100 % 100, day % 100)
}

pub fn as_day(date: NaiveDate) -> u32 {
    date.format("%Y%m%d").to_string().parse().unwrap_or(0)
}

fn today() -> u32 {
    as_day(chrono::Local::now().date_naive())
}

fn days_before(day: u32, days: u64) -> u32 {
    as_date(day).and_then(|d| d.checked_sub_days(Days::new(days))).map_or(day, as_day)
}

impl NewHub {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            path: data_dir.join(STORE),
            running: AtomicBool::new(false),
            closing: AtomicBool::new(false),
            cancel: AtomicBool::new(false),
            progress: Mutex::default(),
            store: Mutex::default(),
            newest: Mutex::default(),
            players: Mutex::default(),
            files: Mutex::default(),
        }
    }

    fn read(&self) -> Store {
        self.with(|s| s.clone())
    }

    fn with<T>(&self, f: impl FnOnce(&mut Store) -> T) -> T {
        let mut slot = lock(&self.store);
        let store = slot.get_or_insert_with(|| match std::fs::read(&self.path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|err| {
                // Keeps what cannot be read, so that nothing of the user is overwritten.
                tracing::warn!(error = %err, "New to you list is unreadable");
                let _ = std::fs::rename(&self.path, self.path.with_extension("unreadable.json"));
                Store::default()
            }),
            Err(_) => Store::default(),
        });
        f(store)
    }

    fn change<T>(&self, f: impl FnOnce(&mut Store) -> T) -> Result<T> {
        self.with(|store| {
            let result = f(store);
            write_atomically(&self.path, &serde_json::to_vec(store)?)
                .context("The New to you list could not be saved.")?;
            Ok(result)
        })
    }

    fn step(&self, stage: &'static str, fraction: f32) {
        let mut p = lock(&self.progress);
        p.stage = stage;
        p.fraction = fraction;
    }

    pub fn stop(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    pub async fn close(&self) {
        self.closing.store(true, Ordering::SeqCst);
        self.stop();
        let limit = Instant::now() + Duration::from_secs(3);
        while self.running.load(Ordering::SeqCst) && Instant::now() < limit {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

/// The databases with recent games: the reference, and the TWIC database if it is a separate one.
fn databases(state: &AppState) -> Vec<Arc<DbReader>> {
    let mut dbs: Vec<_> = state.current_db().into_iter().collect();
    let twic = state.kept_dbs().into_iter().find(|db| db.twic);
    if let Some(db) = twic.and_then(|t| state.kept.get(t.key, || state.kept_dbs()).ok()) {
        if dbs.iter().all(|d| kept_dbs::key_of(&d.dir) != kept_dbs::key_of(&db.dir)) {
            dbs.push(db);
        }
    }
    dbs
}

fn size(dbs: &[Arc<DbReader>]) -> u64 {
    dbs.iter().map(|db| db.total_games()).sum()
}

pub fn newest_day(state: &AppState, dbs: &[Arc<DbReader>]) -> Option<u32> {
    let live = state.live.read();
    let games = size(dbs) + live.len() as u64;
    let mut newest = lock(&state.new_to_you.newest);
    match *newest {
        Some((n, day)) if n == games => day,
        _ => {
            let refs: Vec<&DbReader> = dbs.iter().map(|d| &**d).collect();
            let day = ideas::newest_day(&refs, Some(&*live), today());
            *newest = Some((games, day));
            day
        }
    }
}

// ---- The user's own analysis ----

/// Calls `each` with every move of a game's text, side lines too: the board before it, the move,
/// how deep in side lines it is, and where its text is. Returns the number of side lines.
pub fn walk(text: &str, start: Board, mut each: impl FnMut(&Board, Move, usize, std::ops::Range<usize>)) -> usize {
    let bytes = text.as_bytes();
    let (mut now, mut before) = (start, start);
    let mut stack = Vec::new();
    let mut lines = 0;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => i = text[i..].find('}').map_or(bytes.len(), |n| i + n + 1),
            b'(' => {
                stack.push((now, before));
                now = before;
                lines += 1;
                i += 1;
            }
            b')' => {
                if let Some(saved) = stack.pop() {
                    (now, before) = saved;
                }
                i += 1;
            }
            b if b.is_ascii_whitespace() => i += 1,
            _ => {
                let start = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() && !b"{}()".contains(&bytes[i]) {
                    i += 1;
                }
                // A stray closing brace.
                if i == start {
                    i += 1;
                    continue;
                }
                let word = &text[start..i];
                let san = word.rsplit('.').next().unwrap_or("");
                if san.is_empty() || san.starts_with('$') || !san.starts_with(|c: char| c.is_ascii_alphabetic()) {
                    continue;
                }
                let san = san.trim_end_matches(['!', '?']);
                if let Some(mv) = san_to_move(&now, san) {
                    let mut next = now;
                    if next.play(mv).is_ok() {
                        each(&now, mv, stack.len(), start..i);
                        (before, now) = (now, next);
                    }
                }
            }
        }
    }
    lines
}

fn header<'a>(pgn: &'a str, name: &str) -> &'a str {
    pgn.lines()
        .map(str::trim)
        .take_while(|l| l.is_empty() || l.starts_with('['))
        .find_map(|l| l.strip_prefix('[')?.strip_prefix(name)?.strip_prefix(' ')?.trim().strip_prefix('"')?.strip_suffix("\"]"))
        .unwrap_or("")
}

/// Where the moves begin.
fn body(pgn: &str) -> usize {
    let mut at = 0;
    for line in pgn.split_inclusive('\n') {
        let t = line.trim();
        if !t.is_empty() && !(t.starts_with('[') && t.ends_with(']')) {
            break;
        }
        at += line.len();
    }
    at
}

fn start_of(pgn: &str) -> Option<Board> {
    match header(pgn, "FEN") {
        "" => Some(Board::startpos()),
        fen => parse_fen(fen).ok(),
    }
}

fn label(pgn: &str) -> String {
    let known = |name| Some(header(pgn, name)).filter(|v| !matches!(*v, "" | "?" | "Enter New Game"));
    match (known("White"), known("Black")) {
        (Some(w), Some(b)) => format!("{w} – {b}"),
        (Some(one), None) | (None, Some(one)) => one.to_string(),
        (None, None) => known("Event").unwrap_or("Untitled game").to_string(),
    }
}

/// One of the user's files, as the window to choose from shows it.
#[derive(Debug, Clone, Serialize)]
struct FileInfo {
    path: String,
    games: usize,
    /// Games with side lines, and side lines in the whole file.
    analysed: usize,
    lines: usize,
    /// Why Talon leaves it out by itself. Empty when it does not.
    why: &'static str,
    on: bool,
    size: u64,
    modified: u64,
}

fn is_analysed(pgn: &str) -> bool {
    pgn.bytes().filter(|b| *b == b'(').count() >= SIDE_LINES
}

fn look_at(path: &str, text: &str, size: u64, modified: u64) -> FileInfo {
    let mut info = FileInfo { path: path.to_string(), games: 0, analysed: 0, lines: 0, why: "", on: false, size, modified };
    let mut ideas = 0;
    for pgn in mywork::split_pgn_games(text) {
        info.games += 1;
        ideas += usize::from(!header(&pgn, "Idea").is_empty());
        info.analysed += usize::from(is_analysed(&pgn));
        info.lines += pgn[body(&pgn)..].bytes().filter(|b| *b == b'(').count();
    }
    let name = path.to_lowercase();
    info.why = if info.games == ideas {
        if ideas > 0 { "Saved ideas" } else { "Empty" }
    } else if ["download", "online"].iter().any(|w| name.contains(w)) {
        "Downloaded games"
    } else if (info.analysed as f64) < info.games as f64 * ANALYSED_SHARE {
        "Few variations"
    } else {
        ""
    };
    info
}

/// The user's files. Those with few variations are off until the user switches them on.
fn files(hub: &NewHub, root: &Path) -> Vec<FileInfo> {
    let mut paths = Vec::new();
    let _ = mywork::collect_pgn_files(root, &mut paths);
    let mut known = lock(&hub.files);
    let mut list: Vec<FileInfo> = Vec::new();
    for file in &paths {
        let Ok(meta) = std::fs::metadata(file) else { continue };
        let time = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
        let stamp = (meta.len(), time.map_or(0, |t| t.as_millis() as u64));
        let path = mywork::rel_slash(root, file);
        if known.get(&path).is_none_or(|k| k.0 != stamp) {
            let Ok(bytes) = std::fs::read(file) else { continue };
            let info = look_at(&path, &String::from_utf8_lossy(&bytes), stamp.0, stamp.1);
            known.insert(path.clone(), (stamp, info));
        }
        list.push(known[&path].1.clone());
    }
    drop(known);
    let chosen = hub.with(|s| s.settings.files.clone());
    // Someone without any analysis still has the openings of their games.
    let any = list.iter().any(|f| f.why.is_empty());
    for f in &mut list {
        if !any && f.why != "Empty" && f.why != "Saved ideas" {
            f.why = "";
        }
        f.on = f.games > 0 && chosen.get(&f.path).copied().unwrap_or(f.why.is_empty());
    }
    list
}

/// All moves in these files. Only analysed games count, except in files the user switched on and
/// when there are hardly any.
fn read_files(root: &Path, files: &[FileInfo], chosen: &BTreeMap<String, bool>, cancel: &AtomicBool) -> (Worked, Vec<Home>) {
    let mut games = Vec::new();
    for file in files.iter().filter(|f| f.on) {
        let path = &file.path;
        let Ok(bytes) = mywork::safe_resolve(root, path).and_then(|p| Ok(std::fs::read(p)?)) else { continue };
        for (index, pgn) in mywork::split_pgn_games(&String::from_utf8_lossy(&bytes)).into_iter().enumerate() {
            // What this page added is a played game, not the user's own analysis.
            if header(&pgn, "Idea").is_empty() {
                games.push((path.clone(), index, pgn));
            }
        }
    }
    // A file with few variations counts as a whole when the user asks for it.
    let whole: HashSet<&str> = files.iter().filter(|f| !f.why.is_empty() && chosen.get(&f.path) == Some(&true)).map(|f| f.path.as_str()).collect();
    let any = games.iter().filter(|g| is_analysed(&g.2)).count() >= 3;
    if any {
        games.retain(|g| whole.contains(g.0.as_str()) || is_analysed(&g.2));
    }
    let whole = &whole;
    let workers = std::thread::available_parallelism().map_or(2, |n| n.get()).min(8);
    let part = games.len().div_ceil(workers).max(1);
    let edges = std::thread::scope(|scope| {
        let jobs: Vec<_> = games
            .chunks(part)
            .enumerate()
            .map(|(n, part_games)| {
                scope.spawn(move || {
                    let mut edges = Vec::new();
                    for (i, (path, _, pgn)) in part_games.iter().enumerate() {
                        let Some(start) = start_of(pgn).filter(|_| !cancel.load(Ordering::SeqCst)) else { continue };
                        let game = (n * part + i) as u32;
                        let from = edges.len();
                        let lines = walk(&pgn[body(pgn)..], start, |before, mv, _, _| {
                            edges.push((before.zobrist(), game, mv.word()));
                            let mut after = *before;
                            if after.play(mv).is_ok() {
                                edges.push((after.zobrist(), game, 0));
                            }
                        });
                        if any && lines < SIDE_LINES && !whole.contains(path.as_str()) {
                            edges.truncate(from);
                        }
                    }
                    edges
                })
            })
            .collect();
        jobs.into_iter().flat_map(|j| j.join().unwrap_or_default()).collect()
    });
    let homes = games.iter().map(|(path, index, pgn)| Home { path: path.clone(), index: *index, name: label(pgn) });
    (Worked::new(edges), homes.collect())
}

/// What the user has worked on, in the files that count as their analysis.
pub fn read_analysis(state: &AppState) -> (Worked, Vec<Home>) {
    let hub = &*state.new_to_you;
    let chosen = hub.with(|s| s.settings.files.clone());
    read_files(&state.mywork_dir, &files(hub, &state.mywork_dir), &chosen, &AtomicBool::new(false))
}

// ---- A run ----

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Wanted {
    /// yyyy-mm-dd
    since: Option<String>,
    until: Option<String>,
    settings: Option<Settings>,
}

fn id_of(z: u64, word: u16) -> String {
    format!("{z:016x}{}", Move::from_word(word).to_uci_string())
}

/// How good the move and its player are together. Higher comes first.
fn rank(f: &Found, loss: f64) -> f64 {
    let rare = -((f.played as f64 + 0.5) / f.seen.max(20) as f64).log10();
    1.3 * (f.elo as f64 - 2400.0) / 100.0 + 0.8 * rare.min(3.5) - loss * 8.0
}

/// Hundredths that the move may lose. Better players get more trust.
fn allowed_loss(f: &Found, max: f64) -> i32 {
    // The user chose these players and sees the loss beside the move, so only blunders go.
    if f.followed {
        return 150;
    }
    let limit = match f.elo {
        0..2360 => 10,
        2360..2400 => 15,
        2400..2450 => 20,
        2450..2550 => 25,
        2550..2650 => 35,
        _ => 47,
    };
    let limit = match f.base {
        Some((ply, _)) if ply < f.ply => limit.min(25),
        // Hardly ever played, by one of the very best: that is worth a look even if it is risky.
        Some(_) if f.elo >= 2650 && f.all_played <= 10 => 70,
        Some(_) => limit,
        None => limit.min(30),
    };
    // Asking for more than the usual most makes all limits wider.
    if max > 0.7 { (limit as f64 * max / 0.7).round() as i32 } else { limit.min((max * 100.0).round() as i32) }
}

/// Castling is stored as "king takes rook" in some databases. This is what everyone else expects.
pub fn plain_uci(board: &Board, mv: Move) -> String {
    let uci = mv.to_uci_string();
    let san = move_to_san(board, mv).map(|s| s.to_string()).unwrap_or_default();
    let rank = if board.turn() == Color::White { '1' } else { '8' };
    match san.trim_end_matches(['+', '#']) {
        "O-O" => format!("e{rank}g{rank}"),
        "O-O-O" => format!("e{rank}c{rank}"),
        _ => uci,
    }
}

fn to_idea(f: &Found, openings: &Openings, worked: &Worked, homes: &[Home]) -> Option<Idea> {
    let mut board = Board::startpos();
    let mut at = None;
    let (mut moves, mut uci) = (Vec::new(), Vec::new());
    for (ply, word) in f.words.iter().enumerate() {
        if ply == f.ply {
            at = Some(board);
        }
        let mv = Move::from_word(*word);
        moves.push(move_to_san(&board, mv)?.to_string());
        uci.push(plain_uci(&board, mv));
        board.play(mv).ok()?;
    }
    let at = at?;
    let yours = worked.moves(f.zobrist).into_iter().take(3).filter_map(|w| {
        let mv = Move::from_word(w);
        Some(MoveOf { m: numbered(f.ply, &move_to_san(&at, mv)?.to_string()), u: plain_uci(&at, mv) })
    });
    let mut mine: Vec<Home> = f.base.map_or(Vec::new(), |(_, z)| {
        worked.games(z).into_iter().filter_map(|g| homes.get(g as usize).cloned()).collect()
    });
    let mut per_file: HashMap<String, usize> = HashMap::new();
    for h in &mine {
        *per_file.entry(h.path.clone()).or_default() += 1;
    }
    // The file with the most games on this position first.
    mine.sort_by_key(|h| (h.name == "Untitled game", std::cmp::Reverse(per_file[&h.path])));
    mine.truncate(12);
    let name = openings.name(&f.words, f.ply);
    let rec = &f.rec;
    let rec_eco = rec.eco_string();
    let mut idea = Idea {
        id: id_of(f.zobrist, f.words[f.ply]),
        by: if f.ply % 2 == 0 { f.white.clone() } else { f.black.clone() },
        white: f.white.clone(),
        black: f.black.clone(),
        we: rec.white_elo,
        be: rec.black_elo,
        elo: f.elo,
        res: rec.result_str().to_string(),
        event: f.event.clone(),
        site: f.site.clone(),
        date: format!("{:04}-{:02}-{:02}", rec.year, rec.month, rec.day),
        eco: if name.eco.is_empty() { rec_eco } else { name.eco },
        opening: name.short,
        full: name.full,
        ply: f.ply,
        mv: numbered(f.ply, &moves[f.ply]),
        yours: yours.collect(),
        moves,
        uci,
        base: f.base.map(|b| b.0),
        key: f.base.map_or(String::new(), |b| format!("{:016x}", b.1)),
        homes: mine,
        times: f.times,
        seen: f.seen,
        played: f.played,
        finished: f.finished,
        scored: 0.0,
        expected: 0.0,
        loss: None,
        ev: None,
        later: 0,
        seconds: 0,
        rank: rank(f, 0.0),
        run: 0,
    };
    if f.finished > 0 {
        idea.scored = (1000.0 * f.points / f.finished as f64).round() / 10.0;
        idea.expected = (1000.0 * f.expected / f.finished as f64).round() / 10.0;
    }
    Some(idea)
}

/// The engine the user has chosen. `None` when there is none on this computer.
pub async fn engine_of(state: &AppState) -> Option<EngineLaunchConfig> {
    let now = state.stockfish.config_snapshot().await;
    let lc0 = state.lc0.config_snapshot().await;
    let store = engine_profiles::load_or_seed_store(&state.data_dir, &now, &lc0);
    let chosen = store.active_stockfish_id.and_then(|id| store.profiles.into_iter().find(|p| p.id == id));
    chosen
        .and_then(|p| p.to_launch_config().ok())
        .into_iter()
        .chain([now])
        .find(|cfg| Path::new(cfg.binary.trim()).is_file())
}

fn run(state: &AppState, engine: Option<EngineLaunchConfig>, days: (Option<u32>, Option<u32>), settings: &Settings) -> Result<()> {
    let hub = &*state.new_to_you;
    let cancel = &hub.cancel;
    hub.step("Reading your files", 0.0);
    let dbs = databases(state);
    if dbs.is_empty() {
        bail!("There is no game database yet. Import one first, or get recent games with Sync.");
    }
    if let Some(db) = dbs.first() {
        state.live.sync_with_reference(db);
    }
    let refs: Vec<&DbReader> = dbs.iter().map(|d| &**d).collect();
    let newest = newest_day(state, &dbs).ok_or_else(|| anyhow!("The database has no dated games."))?;
    let to_day = days.1.unwrap_or(newest);
    let from_day = days.0.unwrap_or_else(|| days_before(to_day, 6));
    if from_day > to_day {
        bail!("The first date must come before the second one.");
    }
    let chosen = hub.with(|s| s.settings.files.clone());
    let (worked, homes) = read_files(&state.mywork_dir, &files(hub, &state.mywork_dir), &chosen, cancel);
    if cancel.load(Ordering::SeqCst) {
        return Ok(());
    }
    if worked.is_empty() && !settings.anywhere {
        bail!("There are no games to compare with. Choose other files under Compare with, or look in Any opening.");
    }
    let before = hub.read();
    let rules = Rules {
        from_day,
        to_day,
        min_elo: settings.min_elo,
        max_share: settings.max_share / 100.0,
        beyond: settings.beyond,
        anywhere: settings.anywhere,
        followed: before.followed.keys().cloned().collect(),
    };
    hub.step("Searching games", 0.05);
    let mut found = {
        let live = state.live.read();
        ideas::find(&refs, Some(&*live), &worked, &rules, cancel, |f| hub.step("Searching games", 0.05 + 0.25 * f))
    };
    if cancel.load(Ordering::SeqCst) {
        return Ok(());
    }
    // Only what the list has not had yet, so that a second search brings the next ideas.
    let listed: HashSet<&str> = before.ideas.iter().map(|i| i.id.as_str()).collect();
    found.retain(|f| {
        let id = id_of(f.zobrist, f.words[f.ply]);
        let refused = before.refused.get(&id).is_some_and(|&(seconds, loss)| {
            seconds >= settings.seconds && (loss * 100.0).round() as i32 > allowed_loss(f, settings.max_loss)
        });
        !listed.contains(id.as_str()) && !before.deleted.contains(&id) && !(refused && engine.is_some())
    });
    found.sort_by(|a, b| b.followed.cmp(&a.followed).then(rank(b, 0.0).total_cmp(&rank(a, 0.0))));
    limit(&mut found, TO_CHECK, |f| f.followed);

    let openings = Openings::load();
    let mut list: Vec<(Found, Idea)> = found
        .into_iter()
        .filter_map(|f| {
            let idea = to_idea(&f, &openings, &worked, &homes)?;
            Some((f, idea))
        })
        .collect();
    drop((worked, homes, openings));

    let mut note = None;
    let mut refused = BTreeMap::new();
    if let Some(engine) = &engine {
        let job = |i: &Idea, plies: usize| Job { moves: i.uci[..plies].join(" "), plies };
        let engines = engine_profiles::default_threads() as usize;
        let time = Duration::from_secs(settings.seconds.clamp(1, 60));
        // A short look first, so that no time goes into clearly bad moves.
        const SHORT: Duration = Duration::from_millis(250);
        let mut now = HashMap::new();
        for (time, spare, from, share) in [(SHORT, 40, 0.3, 0.1), (time, 0, 0.4, 0.4)] {
            let todo: Vec<usize> = (0..list.len()).filter(|&i| list[i].1.ev.is_none()).collect();
            let both = |&i: &usize| [0, 1].map(|n| job(&list[i].1, list[i].0.ply + n));
            let jobs: Vec<Job> = todo.iter().flat_map(both).collect();
            let all = jobs.len().max(1) as f32;
            let Some(evals) = uci_eval::eval_all(engine, engines, &jobs, time, cancel, |n| {
                hub.step("Checking with Stockfish", from + share * n as f32 / all)
            })?
            else {
                return Ok(());
            };
            for (n, &i) in todo.iter().enumerate() {
                let (best, after) = (evals[2 * n], evals[2 * n + 1]);
                let loss = if list[i].0.ply % 2 == 0 { best - after } else { after - best }.max(0);
                list[i].1.loss = Some(loss as f64 / 100.0);
                now.insert(list[i].1.id.clone(), after);
            }
            list.retain(|(f, i)| {
                let most = allowed_loss(f, settings.max_loss) + spare;
                let loss = i.loss.unwrap_or(0.0);
                let good = (loss * 100.0).round() as i32 <= most;
                if !good {
                    refused.insert(i.id.clone(), (settings.seconds, loss));
                }
                good
            });
        }

        let todo: Vec<usize> = (0..list.len()).filter(|&i| list[i].1.ev.is_none()).collect();
        let jobs: Vec<Job> = todo
            .iter()
            .map(|&i| job(&list[i].1, (list[i].0.ply + 1 + 2 * settings.later).min(list[i].1.uci.len())))
            .collect();
        let all = jobs.len().max(1) as f32;
        let Some(evals) = uci_eval::eval_all(engine, engines, &jobs, time, cancel, |n| {
            hub.step("Checking what came of them", 0.8 + 0.2 * n as f32 / all)
        })?
        else {
            return Ok(());
        };
        for (n, &i) in todo.iter().enumerate() {
            let idea = &mut list[i].1;
            idea.ev = Some([now[&idea.id], evals[n]]);
            (idea.later, idea.seconds) = (settings.later, settings.seconds);
        }
    } else {
        note = Some("No engine is set up, so bad moves are not filtered out. Add Stockfish in Settings.".to_string());
    }

    for (f, idea) in &mut list {
        idea.rank = rank(f, idea.loss.unwrap_or(0.0));
    }
    list.sort_by(|a, b| b.1.rank.total_cmp(&a.1.rank));
    limit(&mut list, TO_SHOW, |l| l.0.followed);
    let text = |day| as_date(day).map(|d| d.to_string()).unwrap_or_default();
    let id = chrono::Utc::now().timestamp().max(0) as u64;
    let id = id.max(before.runs.first().map_or(0, |r| r.id + 1));
    let info = RunInfo { id, from: text(from_day), to: text(to_day) };
    let found: Vec<Idea> = list.into_iter().map(|l| Idea { run: id, ..l.1 }).collect();
    let added = found.len();
    hub.change(|store| add_run(store, info, found, refused))?;
    let mut p = lock(&hub.progress);
    p.added = Some(added);
    p.note = note;
    Ok(())
}

/// New ideas go above the ones from earlier searches, which stay.
fn add_run(store: &mut Store, info: RunInfo, found: Vec<Idea>, refused: BTreeMap<String, (u64, f64)>) {
    store.refused.extend(refused);
    if !found.is_empty() {
        store.runs.insert(0, info);
    }
    let old = std::mem::replace(&mut store.ideas, found);
    store.ideas.extend(old);
    // Undo ends here for deleted ideas. Of hidden ones, the oldest go.
    let mut hidden = 0;
    let kept = |s: &Store, id: &String| s.saved.contains_key(id) || s.hearts.contains(id);
    let mut ideas = std::mem::take(&mut store.ideas);
    ideas.retain(|i| {
        if store.deleted.contains(&i.id) {
            return store.saved.contains_key(&i.id);
        }
        if !store.hidden.contains(&i.id) || kept(store, &i.id) {
            return true;
        }
        hidden += 1;
        if hidden > MOST_HIDDEN {
            store.hidden.remove(&i.id);
            store.deleted.insert(i.id.clone());
        }
        hidden <= MOST_HIDDEN
    });
    store.ideas = ideas;
    let used: HashSet<u64> = store.ideas.iter().map(|i| i.run).collect();
    store.runs.retain(|r| used.contains(&r.id));
}

fn limit<T>(list: &mut Vec<T>, most: usize, always: impl Fn(&T) -> bool) {
    let mut kept = 0;
    list.retain(|x| {
        let keep = always(x);
        kept += usize::from(!keep);
        keep || kept <= most
    });
}

// ---- Saving into the user's files ----

fn clean(text: &str) -> String {
    text.replace(['{', '}', '\n', '\r'], " ").trim().to_string()
}

fn quoted(text: &str) -> String {
    clean(text).replace('\\', "").replace('"', "'")
}

fn last_name(name: &str) -> &str {
    name.split(',').next().unwrap_or(name).trim()
}

/// The played game, with the idea marked in its headers and in a comment on the move.
fn idea_pgn(idea: &Idea, tag: &str) -> String {
    let result = match idea.res.as_str() {
        r @ ("1-0" | "0-1" | "1/2-1/2") => r,
        _ => "*",
    };
    let mut pgn = String::new();
    let (we, be) = (idea.we.to_string(), idea.be.to_string());
    let by = quoted(last_name(&idea.by));
    for (name, value) in [
        ("Event", idea.event.as_str()),
        ("Site", &idea.site),
        ("Date", &idea.date.replace('-', ".")),
        ("Round", "?"),
        ("White", &idea.white),
        ("Black", &idea.black),
        ("Result", result),
        ("WhiteElo", &we),
        ("BlackElo", &be),
        ("ECO", &idea.eco),
        ("Idea", tag),
        ("IdeaBy", &by),
    ] {
        let value = quoted(value);
        pgn += &format!("[{name} \"{}\"]\n", if value.is_empty() { "?" } else { &value });
    }
    pgn.push('\n');
    let mut line = String::new();
    for (i, san) in idea.moves.iter().enumerate() {
        let word = if i % 2 == 0 || i == idea.ply + 1 { numbered(i, san).replacen('.', ". ", usize::from(i % 2 == 0)) } else { san.clone() };
        let word = if i == idea.ply { format!("{word} {{{}}}", clean(tag)) } else { word };
        if line.len() + word.len() > 78 {
            pgn += line.trim_end();
            pgn.push('\n');
            line.clear();
        }
        line += &word;
        line.push(' ');
    }
    pgn + &line + result
}

/// Adds the idea as a side line where the user's game has the position. `None` if it has not.
fn merged(pgn: &str, idea: &Idea, tag: &str) -> Option<String> {
    let base = idea.base?;
    let key = u64::from_str_radix(&idea.key, 16).ok()?;
    let from = body(pgn);
    let text = &pgn[from..];
    // The end of a move there, and whether the line goes on from the position.
    let mut spot: Option<(usize, usize, bool)> = None;
    let mut number = 0;
    walk(text, start_of(pgn)?, |before, mv, depth, at| {
        let better = |goes_on: bool| spot.is_none_or(|s| (goes_on, std::cmp::Reverse(depth)) > (s.2, std::cmp::Reverse(s.1)));
        if before.zobrist() == key && better(true) {
            spot = Some((at.end, depth, true));
            number = before.fullmove_number() as usize;
            return;
        }
        let mut after = *before;
        if after.play(mv).is_ok() && after.zobrist() == key && better(false) {
            spot = Some((at.end, depth, false));
            number = after.fullmove_number() as usize;
        }
    });
    let (mut at, _, goes_on) = spot?;
    // Comments and signs belong to the move before them.
    loop {
        let rest = text[at..].trim_start();
        let skipped = text.len() - rest.len();
        if rest.starts_with('{') {
            at = skipped + rest.find('}')? + 1;
        } else if rest.starts_with('$') {
            at = skipped + 1 + rest[1..].bytes().take_while(|b| b.is_ascii_digit()).count();
        } else {
            break;
        }
    }
    let mut line = String::new();
    let last = (idea.ply + MERGED_PLIES).min(idea.moves.len());
    for i in base..last {
        // The user's game may have reached the position with other move numbers.
        let n = number + (i / 2) - base / 2;
        if i % 2 == 0 {
            line += &format!("{n}. ");
        } else if i == base || i == idea.ply + 1 {
            line += &format!("{n}... ");
        }
        line += &idea.moves[i];
        line.push(' ');
        if i == idea.ply {
            line += &format!("{{{}}} ", clean(tag));
        }
    }
    let year = idea.date.get(..4).filter(|y| !idea.event.contains(y)).map_or(String::new(), |y| format!(" {y}"));
    line += &format!(
        "{{{} – {}, {}, {}{year}}}",
        clean(last_name(&idea.white)), clean(last_name(&idea.black)), idea.res, clean(&idea.event)
    );
    let line = if goes_on { format!(" ({line})") } else { format!(" {line}") };
    let gap = if text[at..].starts_with([' ', '\n', '\r', ')']) { "" } else { " " };
    Some(format!("{}{line}{gap}{}", &pgn[..from + at], &text[at..]))
}

#[derive(Debug, Deserialize)]
struct SaveReq {
    id: String,
    how: String,
    path: Option<String>,
    index: Option<usize>,
    tag: Option<String>,
}

fn save(state: &AppState, req: SaveReq) -> Result<()> {
    let hub = &state.new_to_you;
    let store = hub.read();
    let idea = store.ideas.iter().find(|i| i.id == req.id).ok_or_else(|| anyhow!("This idea is no longer in the list."))?;
    if store.saved.contains_key(&req.id) {
        unsave(state, &req.id)?;
    }
    let root = &state.mywork_dir;
    let tag = req.tag.map(|t| clean(&t)).filter(|t| !t.is_empty());
    let tag = tag.unwrap_or_else(|| format!("{} · {}", idea.mv, last_name(&idea.by)));
    let home = |path: &str| idea.homes.iter().find(|h| h.path == path && req.index.is_none_or(|i| i == h.index));
    let path = req.path.clone().or_else(|| idea.homes.first().map(|h| h.path.clone())).unwrap_or_else(|| OWN_FILE.to_string());
    let saved = if req.how == "merge" {
        let games = mywork::split_pgn_games(&mywork::read_pgn(root, &path)?);
        let first = home(&path).map(|h| h.index);
        // The game may have moved within the file since the search.
        let (index, text) = first
            .into_iter()
            .chain(0..games.len())
            .filter_map(|i| Some((i, merged(games.get(i)?, idea, &tag)?)))
            .next()
            .ok_or_else(|| anyhow!("No game in this file has the position any more."))?;
        let print = mywork::game_fingerprint(&games[index]);
        let (path, index, fingerprint) = mywork::replace_game_in_pgn(root, &path, index, &text, Some(&print))?;
        Saved { how: "merge".into(), name: label(&text), path, index, tag, fingerprint, before: Some(games[index].clone()) }
    } else {
        let pgn = idea_pgn(idea, &tag);
        let (path, index, fingerprint) = mywork::append_pgn(root, &path, &pgn)?;
        Saved { how: "own".into(), name: label(&pgn), path, index, tag, fingerprint, before: None }
    };
    state.mywork_index.reindex_file(root, &saved.path);
    hub.change(|s| s.saved.insert(req.id, saved))?;
    Ok(())
}

fn unsave(state: &AppState, id: &str) -> Result<()> {
    let hub = &state.new_to_you;
    let store = hub.read();
    let Some(saved) = store.saved.get(id) else { return Ok(()) };
    let root = &state.mywork_dir;
    let mut removed = None;
    // Without the file there is nothing left to undo.
    if let Ok(text) = mywork::read_pgn(root, &saved.path) {
        let games = mywork::split_pgn_games(&text);
        let index = games.iter().position(|g| mywork::game_fingerprint(g) == saved.fingerprint);
        match (index, &saved.before) {
            (Some(index), Some(before)) => {
                mywork::replace_game_in_pgn(root, &saved.path, index, before, Some(&saved.fingerprint))?;
            }
            (Some(index), None) => {
                mywork::delete_games_in_pgn(root, &saved.path, &[index])?;
                removed = Some(index);
            }
            (None, _) if saved.how == "merge" => {
                bail!("The game was changed since, so this cannot be undone here. Open it to take the line out.")
            }
            // Deleted or changed by the user since. It is theirs now.
            (None, _) => {}
        }
        state.mywork_index.reindex_file(root, &saved.path);
    }
    hub.change(|s| {
        s.saved.remove(id);
        for other in s.saved.values_mut().filter(|o| o.path == saved.path) {
            if removed.is_some_and(|r| other.index > r) {
                other.index -= 1;
            }
        }
    })?;
    Ok(())
}

#[derive(Debug, Deserialize)]
struct ManyReq {
    ids: Vec<String>,
}

/// Adds the played games to the file for new ideas, except those that are in a file already.
fn save_all(state: &AppState, ids: &[String]) -> Result<Vec<String>> {
    let hub = &state.new_to_you;
    let root = &state.mywork_dir;
    let store = hub.read();
    let wanted: HashSet<&String> = ids.iter().collect();
    let ideas: Vec<&Idea> = store.ideas.iter().filter(|i| wanted.contains(&i.id) && !store.saved.contains_key(&i.id)).collect();
    if ideas.is_empty() {
        return Ok(Vec::new());
    }
    let tags: Vec<String> = ideas.iter().map(|i| format!("{} · {}", i.mv, last_name(&i.by))).collect();
    let pgns: Vec<String> = ideas.iter().zip(&tags).map(|(i, tag)| idea_pgn(i, tag)).collect();
    let (path, _) = mywork::append_pgns_batch(root, OWN_FILE, &pgns)?;
    state.mywork_index.reindex_file(root, &path);
    let games = mywork::split_pgn_games(&mywork::read_pgn(root, &path)?);
    let first = games.len().checked_sub(pgns.len()).ok_or_else(|| anyhow!("The ideas could not be read back from {path}."))?;
    hub.change(|s| {
        for (n, (idea, tag)) in ideas.iter().zip(tags).enumerate() {
            let pgn = &games[first + n];
            s.saved.insert(idea.id.clone(), Saved {
                how: "own".into(),
                name: label(pgn),
                path: path.clone(),
                index: first + n,
                tag,
                fingerprint: mywork::game_fingerprint(pgn),
                before: None,
            });
        }
    })?;
    Ok(ideas.iter().map(|i| i.id.clone()).collect())
}

// ---- Routes ----

pub type Answer<T> = Result<Json<T>, (StatusCode, String)>;

fn bad(err: impl std::fmt::Display) -> (StatusCode, String) {
    (StatusCode::BAD_REQUEST, err.to_string())
}

pub fn allow(state: &AppState, headers: &HeaderMap) -> Result<(), (StatusCode, String)> {
    state.check_auth(headers, None).map_err(|s| (s, "unauthorized".to_string()))
}

pub async fn work<T: Send + 'static>(
    state: &AppState,
    f: impl FnOnce(&AppState) -> Result<T> + Send + 'static,
) -> Result<T, (StatusCode, String)> {
    let state = state.clone();
    tokio::task::spawn_blocking(move || f(&state))
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(bad)
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/new-to-you", get(get_all))
        .route("/api/new-to-you/run", get(get_run).post(post_run).delete(delete_run))
        .route("/api/new-to-you/change", post(post_change))
        .route("/api/new-to-you/save", post(post_save))
        .route("/api/new-to-you/unsave", post(post_unsave))
        .route("/api/new-to-you/save-all", post(post_save_all))
        .route("/api/new-to-you/unsave-all", post(post_unsave_all))
        .route("/api/new-to-you/files", get(get_files))
        .route("/api/new-to-you/players", get(get_players))
}

#[derive(Serialize)]
struct Everything {
    running: bool,
    progress: Progress,
    /// Newest day with games, as yyyy-mm-dd.
    newest: Option<String>,
    since: Option<String>,
    #[serde(flatten)]
    store: Store,
}

#[derive(Serialize)]
struct RunStatus {
    running: bool,
    progress: Progress,
    /// Ideas in the list.
    count: usize,
    followed: BTreeMap<String, String>,
}

fn run_status(hub: &NewHub) -> RunStatus {
    let (count, followed) = hub.with(|s| {
        (s.ideas.iter().filter(|i| !s.deleted.contains(&i.id) && !s.hidden.contains(&i.id)).count(), s.followed.clone())
    });
    RunStatus { running: hub.running.load(Ordering::SeqCst), progress: lock(&hub.progress).clone(), count, followed }
}

fn everything(state: &AppState) -> Result<Everything> {
    let newest = newest_day(state, &databases(state));
    let text = |day| as_date(day).map(|d| d.to_string());
    let run = run_status(&state.new_to_you);
    let mut store = state.new_to_you.read();
    store.refused.clear();
    for saved in store.saved.values_mut() {
        saved.before = None;
    }
    Ok(Everything {
        running: run.running,
        progress: run.progress,
        since: newest.and_then(|d| text(days_before(d, 6))),
        newest: newest.and_then(text),
        store,
    })
}

async fn get_all(State(state): State<AppState>, headers: HeaderMap) -> Answer<Everything> {
    allow(&state, &headers)?;
    work(&state, everything).await.map(Json)
}

async fn get_run(State(state): State<AppState>, headers: HeaderMap) -> Answer<RunStatus> {
    allow(&state, &headers)?;
    Ok(Json(run_status(&state.new_to_you)))
}

async fn post_run(State(state): State<AppState>, headers: HeaderMap, Json(wanted): Json<Wanted>) -> Answer<RunStatus> {
    allow(&state, &headers)?;
    let hub = Arc::clone(&state.new_to_you);
    let date = |text: &Option<String>| match text.as_deref().filter(|s| !s.is_empty()) {
        Some(text) => text.parse::<NaiveDate>().map(Some).map_err(|_| bad("That date does not exist.")),
        None => Ok(None),
    };
    let (since, until) = (date(&wanted.since)?, date(&wanted.until)?);
    if let (Some(a), Some(b)) = (since, until) {
        if a > b {
            return Err(bad("The first date must come before the second one."));
        }
        if (b - a).num_days() > MOST_DAYS {
            return Err(bad("Choose at most one year at a time."));
        }
    }
    let days = (since.map(as_day), until.map(as_day));
    if hub.closing.load(Ordering::SeqCst) || hub.running.swap(true, Ordering::SeqCst) {
        return Ok(Json(run_status(&hub)));
    }
    hub.cancel.store(false, Ordering::SeqCst);
    *lock(&hub.progress) = Progress { stage: "Reading your files", ..Progress::default() };
    let engine = engine_of(&state).await;
    tokio::task::spawn_blocking(move || {
        let hub = Arc::clone(&state.new_to_you);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let now = hub.read().settings;
            let mut settings = wanted.settings.unwrap_or_else(|| now.clone());
            settings.files = now.files;
            settings.seconds = settings.seconds.clamp(1, 60);
            settings.max_loss = settings.max_loss.clamp(0.01, 10.0);
            settings.later = settings.later.clamp(1, 20);
            settings.max_share = settings.max_share.clamp(0.1, 100.0);
            hub.change(|s| s.settings = settings.clone())?;
            run(&state, engine, days, &settings)
        }));
        let result = result.unwrap_or_else(|_| Err(anyhow!("The search stopped unexpectedly. Try again.")));
        if let Err(err) = result {
            tracing::warn!(error = %err, "New to you ended early");
            lock(&hub.progress).error = Some(err.to_string());
        }
        hub.running.store(false, Ordering::SeqCst);
    });
    Ok(Json(run_status(&hub)))
}

async fn delete_run(State(state): State<AppState>, headers: HeaderMap) -> Answer<RunStatus> {
    allow(&state, &headers)?;
    state.new_to_you.stop();
    Ok(Json(run_status(&state.new_to_you)))
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Change {
    delete: Option<String>,
    restore: Option<String>,
    hide: Vec<String>,
    unhide: Vec<String>,
    /// Files to compare with: on, off, or back to Talon's own choice.
    files: BTreeMap<String, Option<bool>>,
    heart: Option<String>,
    unheart: Option<String>,
    follow: Option<String>,
    unfollow: Option<String>,
    /// An opening name and the one to show instead. An empty one brings the first one back.
    rename: Option<(String, String)>,
}

async fn post_change(State(state): State<AppState>, headers: HeaderMap, Json(c): Json<Change>) -> Answer<bool> {
    allow(&state, &headers)?;
    work(&state, move |state| {
        state.new_to_you.change(|s| {
            // Deleted ideas stay in the list, unseen, so that Undo works. The next run drops them.
            if let Some(id) = c.delete {
                s.deleted.insert(id);
            }
            if let Some(id) = c.restore {
                s.deleted.remove(&id);
            }
            s.hidden.extend(c.hide);
            for id in &c.unhide {
                s.hidden.remove(id);
            }
            for (path, on) in c.files {
                match on {
                    Some(on) => s.settings.files.insert(path, on),
                    None => s.settings.files.remove(&path),
                };
            }
            if let Some(id) = c.heart {
                s.hearts.insert(id);
            }
            if let Some(id) = c.unheart {
                s.hearts.remove(&id);
            }
            if let Some(name) = c.follow {
                s.followed.insert(player_key(&name), name);
            }
            if let Some(name) = c.unfollow {
                s.followed.remove(&player_key(&name));
            }
            if let Some((from, to)) = c.rename {
                let to = to.trim().to_string();
                if to.is_empty() || to == from {
                    s.renamed.remove(&from);
                } else {
                    s.renamed.insert(from, to);
                }
            }
        })?;
        Ok(Json(true))
    })
    .await
}

async fn post_save(State(state): State<AppState>, headers: HeaderMap, Json(req): Json<SaveReq>) -> Answer<Option<Saved>> {
    allow(&state, &headers)?;
    let saved = work(&state, move |state| {
        let id = req.id.clone();
        save(state, req)?;
        Ok(state.new_to_you.with(|s| s.saved.get(&id).cloned()))
    });
    saved.await.map(Json)
}

#[derive(Debug, Deserialize)]
struct IdReq {
    id: String,
}

async fn post_unsave(State(state): State<AppState>, headers: HeaderMap, Json(req): Json<IdReq>) -> Answer<bool> {
    allow(&state, &headers)?;
    work(&state, move |state| unsave(state, &req.id)).await?;
    Ok(Json(true))
}

async fn post_save_all(State(state): State<AppState>, headers: HeaderMap, Json(req): Json<ManyReq>) -> Answer<Vec<String>> {
    allow(&state, &headers)?;
    work(&state, move |state| save_all(state, &req.ids)).await.map(Json)
}

async fn post_unsave_all(State(state): State<AppState>, headers: HeaderMap, Json(req): Json<ManyReq>) -> Answer<bool> {
    allow(&state, &headers)?;
    // The last one first, so that the others keep their places in the file.
    work(&state, move |state| req.ids.iter().rev().try_for_each(|id| unsave(state, id))).await?;
    Ok(Json(true))
}

async fn get_files(State(state): State<AppState>, headers: HeaderMap) -> Answer<Vec<FileInfo>> {
    allow(&state, &headers)?;
    work(&state, |state| Ok(files(&state.new_to_you, &state.mywork_dir))).await.map(Json)
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct PlayersQuery {
    q: String,
}

#[derive(Serialize)]
struct Player {
    rank: usize,
    name: String,
    key: String,
    elo: u16,
    games: u32,
}

/// The best players of the last six months, or those with `q` in their name.
async fn get_players(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<PlayersQuery>,
) -> Answer<Vec<Player>> {
    allow(&state, &headers)?;
    work(&state, move |state| {
        let dbs = databases(state);
        let games = size(&dbs);
        let known = lock(&state.new_to_you.players).clone().filter(|p| p.0 == games).map(|p| p.1);
        let list = known.unwrap_or_else(|| {
            let refs: Vec<&DbReader> = dbs.iter().map(|d| &**d).collect();
            let newest = newest_day(state, &dbs).unwrap_or_else(today);
            let list = Arc::new(ideas::top_players(&refs, days_before(newest, 183), newest));
            *lock(&state.new_to_you.players) = Some((games, Arc::clone(&list)));
            list
        });
        let q = query.q.trim().to_lowercase();
        let players = list.iter().enumerate().filter(|(_, p)| q.is_empty() || p.0.to_lowercase().contains(&q)).take(100);
        Ok(Json(
            players
                .map(|(i, p)| Player { rank: i + 1, name: p.0.clone(), key: player_key(&p.0), elo: p.1, games: p.2 })
                .collect(),
        ))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn idea(moves: &str, base: usize, ply: usize) -> Idea {
        let mut board = Board::startpos();
        let mut words = Vec::new();
        let mut key = 0;
        for (i, san) in moves.split(' ').enumerate() {
            if i == base {
                key = board.zobrist();
            }
            let mv = san_to_move(&board, san).unwrap();
            words.push(mv.word());
            board.play(mv).unwrap();
        }
        let found = Found {
            white: "Duda, Jan-Krzysztof".into(),
            black: "Carlsen, Magnus".into(),
            event: "World {Rapid}".into(),
            site: "".into(),
            rec: chess_cloud_db::GameRecord::from_bytes(&[0; 40]),
            words,
            ply,
            zobrist: key,
            base: Some((base, key)),
            elo: 2700,
            followed: false,
            times: 1,
            all_seen: 0,
            all_played: 0,
            seen: 0,
            played: 0,
            finished: 0,
            points: 0.0,
            expected: 0.0,
        };
        to_idea(&found, &Openings::load(), &Worked::default(), &[]).unwrap()
    }

    #[test]
    fn a_merge_adds_a_side_line_and_keeps_the_rest() {
        let idea = idea("e4 e5 Nf3 Nc6 Bb5 a6", 2, 2);
        let game = "[White \"Lines\"]\n\n1. e4 {Good} e5 $1 {Solid} 2. Nc3 $5 {My move} (2. Bc4 Nf6) 2... Nf6 *";
        assert_eq!(
            merged(game, &idea, "2.Nf3 · Duda").unwrap(),
            "[White \"Lines\"]\n\n1. e4 {Good} e5 $1 {Solid} 2. Nc3 $5 {My move} (2. Nf3 {2.Nf3 · Duda} 2... Nc6 3. Bb5 a6 \
             {Duda – Carlsen, *, World  Rapid 0000}) (2. Bc4 Nf6) 2... Nf6 *"
        );
        // A line that ends in the position simply goes on.
        let ends = "[White \"Lines\"]\n\n1. d4 (1. e4 e5) 1... d5 *";
        assert!(merged(ends, &idea, "x").unwrap().contains("(1. e4 e5 2. Nf3 {x} 2... Nc6"));
        assert!(merged("[White \"Lines\"]\n\n1. d4 d5 *", &idea, "x").is_none());
    }

    #[test]
    fn castling_is_written_as_engines_read_it() {
        let idea = idea("e4 e5 Nf3 Nc6 Bc4 Bc5 O-O Nf6 d3 O-O d4", 2, 2);
        assert_eq!((idea.uci[6].as_str(), idea.uci[9].as_str()), ("e1g1", "e8g8"));
    }

    #[test]
    fn files_with_few_variations_are_left_out() {
        let lines = "[White \"Lines\"]\n\n1. e4 (1. d4) (1. c4) (1. Nf3) 1... e5 *\n\n";
        let played = "[White \"A\"]\n\n1. e4 e5 2. Nf3 Nc6 *\n\n";
        let why = |path, text: &str| look_at(path, text, 0, 0).why;
        assert_eq!(why("Repertoire.pgn", &(lines.to_string() + played)), "");
        assert_eq!(why("Club.pgn", &(lines.to_string() + &played.repeat(9))), "Few variations");
        assert_eq!(why("MyDownloads.pgn", lines), "Downloaded games");
        assert_eq!(why("Any.pgn", "[White \"A\"]\n[Idea \"x\"]\n\n1. e4 *\n"), "Saved ideas");
    }

    #[test]
    fn new_ideas_go_above_the_old_ones() {
        let with = |moves: &str, run| Idea { run, ..idea(moves, 1, 1) };
        let info = |id| RunInfo { id, from: String::new(), to: String::new() };
        let mut store = Store::default();
        add_run(&mut store, info(1), vec![with("e4 e5", 1), with("e4 c5", 1), with("e4 e6", 1)], BTreeMap::new());
        let (a, b, c) = (store.ideas[0].id.clone(), store.ideas[1].id.clone(), store.ideas[2].id.clone());
        store.hidden.insert(a.clone());
        store.deleted.insert(b);
        add_run(&mut store, info(2), vec![with("e4 d5", 2)], BTreeMap::new());
        let order: Vec<_> = store.ideas.iter().map(|i| i.id.clone()).collect();
        assert_eq!(order[1..], [a, c]);
        assert_eq!(store.runs.iter().map(|r| r.id).collect::<Vec<_>>(), [2, 1]);
    }

    #[test]
    fn a_saved_game_has_its_tag_and_reads_back() {
        let idea = idea("e4 e5 Nf3 Nc6 Bb5 a6", 3, 3);
        let pgn = idea_pgn(&idea, "2...Nc6 · Carlsen");
        assert_eq!(header(&pgn, "Idea"), "2...Nc6 · Carlsen");
        assert_eq!(header(&pgn, "IdeaBy"), "Carlsen");
        let mut sans = Vec::new();
        walk(&pgn[body(&pgn)..], Board::startpos(), |b, mv, _, _| sans.push(move_to_san(b, mv).unwrap().to_string()));
        assert_eq!(sans, idea.moves);
    }
}
