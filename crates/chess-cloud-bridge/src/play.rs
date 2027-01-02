//! How one player plays: their tournament games with clocks and evaluations, from Lichess's
//! official broadcasts. The reference database has neither.
//!
//! Runs only when asked. Lichess has no list of a player's broadcasts, so Talon goes through its
//! calendar and asks each tournament around the player's known games whether they took part.
//! Each game is then downloaded by itself, and the user's Stockfish looks at the best three moves of each
//! position, which shows how hard it was. Everything is kept in one file for each player, so a
//! later run only gets what is new. The page works out the numbers.
use crate::dossier::{open, who, Wanted};
use crate::engine_profiles::default_threads;
use crate::lichess_account::LichessAccount;
use crate::live_sync::{is_engine_event, is_rating_capped};
use crate::new_to_you::{allow, as_date, as_day, engine_of, newest_day, plain_uci, walk, work, Answer};
use crate::online_sync::extract_pgn_tag;
use crate::routes::AppState;
use crate::uci_eval::{best_three, Job, Line};
use anyhow::{anyhow, bail, Context, Result};
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::routing::get;
use axum::{Json, Router};
use chess_cloud_db::dossier::{self, split_name};
use chess_cloud_db::live::write_atomically;
use chess_cloud_db::DbReader;
use chrono::{DateTime, Datelike, Months, NaiveDate, Utc};
use futures_util::FutureExt;
use gigachess::san::{move_to_san, san_to_move};
use gigachess::{Board, Color, Role};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const MONTHS: u32 = 12;
/// Days around a tournament in which a game of the player counts as a sign of it. Databases
/// sometimes have only the last day of an event.
const AROUND: i64 = 2;
/// Lichess's highest tier. Asked about in any case.
const TOP_TIER: u8 = 5;
const MOST_GAMES: usize = 800;
/// Shorter games say nothing about how someone plays.
const SHORTEST: usize = 20;
/// Before this half-move, both sides are often still in their preparation.
const FIRST_PLY: usize = 12;
/// Nobody needs to find good moves once a game is decided, in hundredths of a pawn.
const DECIDED: i32 = 700;
const NODES: u64 = 40_000;
/// Games checked before the file is saved again.
const BATCH: usize = 16;
/// The position index ends at move 20.
const INDEXED: usize = 40;

/// One game, as the page reads it. Lists have one entry for each position, the start included.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
struct Game {
    id: String,
    url: String,
    event: String,
    /// yyyy-mm-dd, and the time of day.
    date: String,
    time: String,
    white: bool,
    rival: String,
    elo: u16,
    rival_elo: u16,
    /// Half points: 2, 1 or 0.
    half: u8,
    opening: String,
    san: String,
    uci: String,
    /// Hundredths of a pawn from White's side.
    evals: Vec<i32>,
    /// Seconds left for the side that has just moved.
    clocks: Vec<Option<u32>>,
    /// 1: a capture led here. 2: check. 4 for each queen.
    marks: Vec<u8>,
    /// How many earlier games of the reference database had the position.
    earlier: Option<Vec<u32>>,
    /// Stockfish's three best moves. Empty until it has looked at the game.
    best: Vec<Option<Best>>,
}

/// The evaluations of the three best moves from White's side, and the best move.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
struct Best([i32; 3], String, String);

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Store {
    fide: Option<u32>,
    name: String,
    /// When Talon last looked, as yyyymmdd.
    until: u32,
    /// The first day it looked at.
    since: u32,
    /// Finished tournaments that were looked at completely.
    seen: BTreeSet<String>,
    /// Games without evaluations or with almost no moves.
    skipped: BTreeSet<String>,
    /// Newest first.
    games: Vec<Game>,
}

/// Someone on Lichess's list of FIDE players.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Candidate {
    id: u32,
    name: String,
    #[serde(default)]
    federation: Option<String>,
    #[serde(default)]
    year: Option<u16>,
    #[serde(default)]
    standard: Option<u16>,
}

#[derive(Debug, Clone, Default, Serialize)]
struct Progress {
    /// The file of the player that the run is for.
    key: String,
    stage: &'static str,
    done: usize,
    total: usize,
    found: usize,
    waiting: bool,
    error: Option<String>,
    /// Several people have the name. The page asks which one.
    choose: Vec<Candidate>,
}

pub struct PlayHub {
    dir: PathBuf,
    running: AtomicBool,
    closing: AtomicBool,
    cancel: AtomicBool,
    stop: tokio::sync::Notify,
    progress: Mutex<Progress>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl PlayHub {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            dir: data_dir.join("players"),
            running: AtomicBool::new(false),
            closing: AtomicBool::new(false),
            cancel: AtomicBool::new(false),
            stop: tokio::sync::Notify::new(),
            progress: Mutex::default(),
        }
    }

    fn path(&self, key: &str) -> PathBuf {
        self.dir.join(format!("{key}.json"))
    }

    fn read(&self, key: &str) -> Store {
        let path = self.path(key);
        let Ok(bytes) = std::fs::read(&path) else { return Store::default() };
        serde_json::from_slice(&bytes).unwrap_or_else(|err| {
            // All of it can be downloaded again. Keep the file for a look.
            tracing::warn!(error = %err, "The games of a player are unreadable");
            let _ = std::fs::rename(&path, path.with_extension("unreadable.json"));
            Store::default()
        })
    }

    fn save(&self, key: &str, store: &Store) -> Result<()> {
        write_atomically(&self.path(key), &serde_json::to_vec(store)?).context("The games could not be saved.")
    }

    fn note(&self, f: impl FnOnce(&mut Progress)) {
        f(&mut lock(&self.progress));
    }

    fn stage(&self, stage: &'static str, done: usize, total: usize) {
        self.note(|p| (p.stage, p.done, p.total) = (stage, done, total));
    }

    /// Ends a run. What it got so far is kept.
    fn stop(&self) {
        if self.running.load(Ordering::SeqCst) {
            self.cancel.store(true, Ordering::SeqCst);
            self.stop.notify_one();
        }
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

/// The name of a player's file: "keymer-vincent".
fn key_of(name: &str) -> String {
    let (last, first) = split_name(name);
    format!("{last}-{first}")
}

// ---- Lichess ----

struct Lichess<'a> {
    client: reqwest::Client,
    account: &'a LichessAccount,
    hub: &'a PlayHub,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Entry {
    tour: Tour,
    group: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Tour {
    id: String,
    name: String,
    tier: u8,
    /// First and last day, in milliseconds.
    dates: Vec<i64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Detail {
    group: Option<Group>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Group {
    tours: Vec<Tour>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Entrant {
    games: Vec<Played>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Played {
    round: String,
    id: String,
    /// Missing while the game is going on.
    points: Option<String>,
}

impl Lichess<'_> {
    /// One request. `None` when Lichess does not know the page.
    async fn get(&self, path: &str) -> Result<Option<String>> {
        let mut pauses = 0;
        loop {
            let request = || {
                let req = self.client.get(format!("{}{path}", self.account.base()));
                req.header("Accept", if path.ends_with(".pgn") { "application/x-chess-pgn" } else { "application/json" })
            };
            let offline = || anyhow!("Could not reach Lichess. The games that arrived are saved.");
            let _turn = self.account.turn.lock().await;
            let resp = if path.ends_with(".pgn") {
                self.account.send(request).await.map(|r| r.0)
            } else {
                request().send().await
            };
            let resp = resp.map_err(|_| offline())?;
            match resp.status().as_u16() {
                200..=299 => return Ok(Some(resp.text().await.map_err(|_| offline())?)),
                404 => return Ok(None),
                429 if pauses < 3 => {
                    // Lichess asks clients to wait a full minute after this answer.
                    pauses += 1;
                    self.hub.note(|p| p.waiting = true);
                    tokio::time::sleep(Duration::from_secs(60)).await;
                    self.hub.note(|p| p.waiting = false);
                }
                429 | 500..=599 => bail!("Lichess is busy. Try again in a few minutes."),
                code => bail!("Lichess answered {code}. Try again later."),
            }
        }
    }

    async fn json<T: DeserializeOwned>(&self, path: &str) -> Result<Option<T>> {
        Ok(match self.get(path).await? {
            Some(text) => Some(serde_json::from_str(&text).context("Lichess sent something Talon cannot read.")?),
            None => None,
        })
    }

    async fn find(&self, name: &str) -> Result<Vec<Candidate>> {
        let (last, first) = name.split_once(',').unwrap_or((name, ""));
        let text = format!("{} {}", last.trim(), first.trim());
        let url = reqwest::Url::parse_with_params("http://x/api/fide/player", [("q", text.trim())])?;
        let list: Vec<Candidate> = self.json(&format!("{}?{}", url.path(), url.query().unwrap_or(""))).await?.unwrap_or_default();
        Ok(list)
    }
}

/// Those who can be the player: the same full name if anyone has it, or else the same surname.
fn narrow(list: Vec<Candidate>, name: &str) -> Vec<Candidate> {
    let wanted = split_name(name);
    let (same, others): (Vec<_>, Vec<_>) = list.into_iter().partition(|c| split_name(&c.name) == wanted);
    if !same.is_empty() {
        return same;
    }
    others.into_iter().filter(|c| split_name(&c.name).0 == wanted.0).take(12).collect()
}

fn day_of(ms: i64) -> Option<NaiveDate> {
    Some(DateTime::from_timestamp_millis(ms)?.date_naive())
}

/// Days and months in which the player had games.
#[derive(Default)]
struct Calendar {
    days: HashSet<NaiveDate>,
    /// Games of which only the month is known.
    months: HashSet<(i32, u32)>,
    /// The database may not have anything after this.
    known_until: Option<NaiveDate>,
}

impl Calendar {
    fn near(&self, tour: &Tour) -> bool {
        let first = tour.dates.first().copied().and_then(day_of);
        let Some(first) = first else { return false };
        let last = tour.dates.last().copied().and_then(day_of).unwrap_or(first).max(first);
        if self.known_until.is_none_or(|known| last >= known) {
            return true;
        }
        if self.months.iter().any(|m| [first, last].iter().any(|d| (d.year(), d.month()) == *m)) {
            return true;
        }
        self.days.iter().any(|d| (*d - first).num_days() >= -AROUND && (*d - last).num_days() <= AROUND)
    }

    /// Nothing here can have a game of the player.
    fn empty_month(&self, year: i32, month: u32) -> bool {
        let Some(known) = self.known_until else { return false };
        let on = |d: &NaiveDate| (d.year(), d.month()) == (year, month);
        let close = |d: &NaiveDate| {
            on(d) || [-AROUND, AROUND].iter().any(|n| d.checked_add_signed(chrono::Duration::days(*n)).is_some_and(|d| on(&d)))
        };
        (year, month) < (known.year(), known.month()) && !self.months.contains(&(year, month)) && !self.days.iter().any(close)
    }
}

struct Plan {
    key: String,
    name: String,
    fide: Option<u32>,
    calendar: Calendar,
    since: NaiveDate,
}

/// What the database knows about the player.
fn plan(state: &AppState, wanted: &Ask) -> Result<Plan> {
    let db = open(state)?;
    let (key, name, ids) = person(&db, wanted);
    let found = dossier::games_of(&db, &ids, Some(&*state.live.read())).games;
    let mut calendar = Calendar::default();
    for g in found.iter().filter(|g| !g.online && g.speed != "corr") {
        match NaiveDate::from_ymd_opt(g.year.into(), g.month.into(), g.day.into()) {
            Some(day) => drop(calendar.days.insert(day)),
            None if g.month > 0 => drop(calendar.months.insert((g.year.into(), g.month.into()))),
            None => {}
        }
    }
    // A database can lack the last days before its newest game, and much of a name it hardly knows.
    if found.len() >= 20 {
        let newest = newest_day(state, std::slice::from_ref(&db)).and_then(as_date);
        calendar.known_until = newest.and_then(|d| d.checked_sub_days(chrono::Days::new(10)));
    }
    let months = wanted.months.unwrap_or(MONTHS).clamp(1, 48);
    let since = Utc::now().date_naive().checked_sub_months(Months::new(months)).unwrap_or_default();
    Ok(Plan { key, name, fide: wanted.fide, calendar, since })
}

/// The file of the player, the name to look for, and the ids in the database.
fn person(db: &DbReader, ask: &Ask) -> (String, String, Vec<u32>) {
    let wanted = Wanted { player: ask.player.clone(), ids: ask.ids.clone() };
    let (spellings, ids) = who(db, &wanted);
    // The spelling with the most letters is the one that Lichess is likely to have.
    let name = spellings.iter().filter(|s| s.same).max_by_key(|s| (split_name(&s.name).1.len(), s.games)).map_or(ask.player.clone(), |s| s.name.clone());
    (key_of(&name), name, ids)
}

/// Gets the games that are new. Returns false if the page has to ask who is meant.
async fn download(hub: &PlayHub, account: &LichessAccount, plan: &Plan, db: Option<Arc<DbReader>>) -> Result<bool> {
    let client = reqwest::Client::builder()
        .user_agent("chess-database-client")
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(60))
        .build()?;
    let lichess = Lichess { client, account, hub };
    let mut store = hub.read(&plan.key);
    if let Some(chosen) = plan.fide.filter(|f| store.fide.is_some_and(|old| old != *f)) {
        store = Store { fide: Some(chosen), ..Store::default() };
    }
    let fide = match store.fide.or(plan.fide) {
        Some(id) => id,
        None => {
            hub.stage("Looking for the player on Lichess", 0, 0);
            let list = narrow(lichess.find(&plan.name).await?, &plan.name);
            match &list[..] {
                [] => bail!("Lichess's list of FIDE players has nobody called {}.", plan.name),
                [one] => one.id,
                _ => {
                    hub.note(|p| p.choose = list);
                    return Ok(false);
                }
            }
        }
    };
    (store.fide, store.name) = (Some(fide), plan.name.clone());

    let today = Utc::now().date_naive();
    // Earlier runs cover their own time, apart from events that were still going on.
    let covered = as_date(store.since).filter(|d| *d <= plan.since).and(as_date(store.until));
    let since = covered.and_then(|d| d.checked_sub_days(chrono::Days::new(21))).unwrap_or(plan.since).max(plan.since);
    let mut months = Vec::new();
    let mut at = since.with_day(1).unwrap_or(since);
    while at <= today {
        months.push((at.year(), at.month()));
        at = at.checked_add_months(Months::new(1)).ok_or_else(|| anyhow!("no such month"))?;
    }
    months.retain(|&(y, m)| !plan.calendar.empty_month(y, m));
    let mut tours: Vec<Entry> = Vec::new();
    let mut known = HashSet::new();
    for (n, (year, month)) in months.iter().enumerate() {
        hub.stage("Reading Lichess's calendar", n, months.len());
        let list: Vec<Entry> = lichess.json(&format!("/api/broadcast/calendar/{year}/{month}")).await?.unwrap_or_default();
        tours.extend(list.into_iter().filter(|e| {
            let last = e.tour.dates.last().copied().and_then(day_of);
            last.is_some_and(|d| d >= since)
                && e.tour.dates.first().copied().and_then(day_of).is_some_and(|d| d <= today)
                && !is_engine_event(&e.tour.name)
                && !is_rating_capped(&e.tour.name)
                && (e.tour.tier >= TOP_TIER || plan.calendar.near(&e.tour))
                && known.insert(e.tour.id.clone())
        }));
    }

    let mut wanted: Vec<Played> = Vec::new();
    let all = tours.len();
    for (n, entry) in tours.into_iter().enumerate() {
        hub.stage("Looking for tournaments", n, all);
        let over = entry.tour.dates.last().copied().and_then(day_of).is_some_and(|d| (today - d).num_days() > 3);
        if store.seen.contains(&entry.tour.id) {
            continue;
        }
        let mut sections = vec![entry.tour.id.clone()];
        if entry.group.is_some() {
            let detail: Detail = lichess.json(&format!("/api/broadcast/{}", entry.tour.id)).await?.unwrap_or_default();
            let others = detail.group.unwrap_or_default().tours;
            sections.extend(others.into_iter().filter(|t| t.id != entry.tour.id && !is_rating_capped(&t.name)).map(|t| t.id));
        }
        let mut complete = true;
        for id in sections {
            let Some(entrant) = lichess.json::<Entrant>(&format!("/broadcast/{id}/players/{fide}")).await? else { continue };
            complete &= entrant.games.iter().all(|g| g.points.is_some());
            wanted.extend(entrant.games.into_iter().filter(|g| g.points.is_some()));
            hub.note(|p| p.found = wanted.len());
        }
        if over && complete {
            store.seen.insert(entry.tour.id);
        }
    }

    let mut have: HashSet<String> = store.games.iter().map(|g| g.id.clone()).chain(store.skipped.iter().cloned()).collect();
    wanted.retain(|g| !g.round.is_empty() && have.insert(g.id.clone()));
    let seen = std::mem::take(&mut store.seen);
    let all = wanted.len();
    for (n, game) in wanted.into_iter().enumerate() {
        hub.stage("Downloading games", n, all);
        // Broken or hidden games must not cost the others.
        let Some(pgn) = lichess.get(&format!("/api/study/{}/{}.pgn", game.round, game.id)).await? else { continue };
        match read_game(&game.id, &pgn, fide) {
            Some(mut new) => {
                new.earlier = db.as_deref().map(|db| earlier(db, &new));
                if !store.games.iter().any(|old| same_game(old, &new)) {
                    store.games.push(new);
                }
            }
            // Evaluations can come hours after the game.
            None if extract_pgn_tag(&pgn, "UTCDate").is_some_and(|d| is_old(&d, today)) => drop(store.skipped.insert(game.id)),
            None => {}
        }
        if n % BATCH == BATCH - 1 {
            tidy(&mut store);
            hub.save(&plan.key, &store)?;
        }
    }
    store.seen = seen;
    store.until = as_day(today);
    store.since = if covered.is_some() { store.since } else { as_day(plan.since) };
    tidy(&mut store);
    hub.save(&plan.key, &store)?;
    Ok(true)
}

fn is_old(date: &str, today: NaiveDate) -> bool {
    NaiveDate::parse_from_str(date, "%Y.%m.%d").is_ok_and(|d| (today - d).num_days() > 7)
}

fn tidy(store: &mut Store) {
    store.games.sort_by(|a, b| (&b.date, &b.time, &b.id).cmp(&(&a.date, &a.time, &a.id)));
    store.games.truncate(MOST_GAMES);
}

/// Some events are broadcast twice.
fn same_game(a: &Game, b: &Game) -> bool {
    let start = |g: &Game| g.uci.bytes().take(300).collect::<Vec<u8>>();
    a.white == b.white && a.half == b.half && a.date[..7] == b.date[..7] && split_name(&a.rival).0 == split_name(&b.rival).0 && start(a) == start(b)
}

// ---- One game ----

/// `[%name value]` in the comments after a move.
fn note<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let start = text.find(&format!("[%{name} "))? + name.len() + 3;
    text[start..].split([']', ' ', ',']).next()
}

fn eval_of(text: &str) -> Option<i32> {
    match text.strip_prefix('#') {
        Some(mate) => Some(if mate.starts_with('-') { -10_000 } else { 10_000 }),
        None => text.parse::<f64>().ok().map(|v| (v * 100.0).round() as i32),
    }
}

fn clock_of(text: &str) -> Option<u32> {
    text.split(':').try_fold(0u32, |sum, part| Some(sum * 60 + part.parse::<f64>().ok()? as u32))
}

fn over(board: &Board) -> bool {
    board.count_legal_moves() == 0
}

/// `None` if the game does not show how someone plays.
fn read_game(id: &str, pgn: &str, fide: u32) -> Option<Game> {
    let tag = |name: &str| extract_pgn_tag(pgn, name).unwrap_or_default();
    if !matches!(tag("Variant").as_str(), "" | "Standard") || !tag("FEN").is_empty() {
        return None;
    }
    let fide = fide.to_string();
    let white = tag("WhiteFideId") == fide;
    if white == (tag("BlackFideId") == fide) {
        return None;
    }
    let half = match (tag("Result").as_str(), white) {
        ("1-0", true) | ("0-1", false) => 2,
        ("1-0", false) | ("0-1", true) => 0,
        ("1/2-1/2", _) => 1,
        _ => return None,
    };
    let text = &pgn[pgn.find("\n\n").map_or(0, |n| n + 2)..];
    let mut moves = Vec::new();
    let mut last = Board::startpos();
    walk(text, Board::startpos(), |board, mv, depth, at| {
        if depth == 0 {
            moves.push((*board, mv, at));
            last = *board;
            let _ = last.play(mv);
        }
    });
    if moves.len() < SHORTEST - 1 {
        return None;
    }
    let queens = |b: &Board| [Color::White, Color::Black].iter().map(|c| b.piece_bb(*c, Role::Queen).count_ones() as u8).sum::<u8>();
    let marks = |b: &Board, capture: bool| capture as u8 + 2 * b.in_check() as u8 + 4 * queens(b);
    // The start counts as a small advantage for White.
    let (mut evals, mut clocks, mut all_marks) = (vec![20], vec![None], vec![marks(&Board::startpos(), false)]);
    let (mut san, mut uci, mut measured) = (Vec::new(), Vec::new(), 0);
    for (n, (board, mv, at)) in moves.iter().enumerate() {
        let end = moves.get(n + 1).map_or(text.len(), |next| next.2.start);
        let comment = &text[at.end..end];
        let after = moves.get(n + 1).map_or(last, |next| next.0);
        let eval = note(comment, "eval").and_then(eval_of);
        measured += eval.is_some() as usize;
        evals.push(eval.unwrap_or_else(|| match (over(&after), after.in_check()) {
            (true, true) => if after.turn() == Color::White { -10_000 } else { 10_000 },
            (true, false) => 0,
            _ => evals[n],
        }));
        clocks.push(note(comment, "clk").and_then(clock_of));
        all_marks.push(marks(&after, after.occupied().count_ones() < board.occupied().count_ones()));
        san.push(move_to_san(board, *mv)?.to_string());
        uci.push(plain_uci(board, *mv));
    }
    if measured < 30.min(moves.len() * 3 / 4) {
        return None;
    }
    let date = tag("UTCDate").replace('.', "-");
    NaiveDate::parse_from_str(&date, "%Y-%m-%d").ok()?;
    let (mine, other) = if white { ("White", "Black") } else { ("Black", "White") };
    let elo = |side: &str| tag(&format!("{side}Elo")).parse().unwrap_or(0);
    Some(Game {
        id: id.to_string(),
        url: tag("GameURL"),
        event: tag("BroadcastName").split(" | ").next().unwrap_or_default().to_string(),
        date,
        time: tag("UTCTime"),
        white,
        rival: tag(other),
        elo: elo(mine),
        rival_elo: elo(other),
        half,
        opening: tag("Opening"),
        san: san.join(" "),
        uci: uci.join(" "),
        evals,
        clocks,
        marks: all_marks,
        earlier: None,
        best: Vec::new(),
    })
}

/// The boards of a game, the start included.
fn boards(game: &Game) -> Vec<Board> {
    let mut board = Board::startpos();
    let mut list = vec![board];
    for san in game.san.split(' ') {
        let Some(mv) = san_to_move(&board, san) else { break };
        if board.play(mv).is_err() {
            break;
        }
        list.push(board);
    }
    list
}

/// Ends with the first position that no earlier game had.
fn earlier(db: &DbReader, game: &Game) -> Vec<u32> {
    let day = game.date.replace('-', "").parse().unwrap_or(0);
    let mut list = Vec::new();
    for board in boards(game).iter().take(INDEXED) {
        let n = db.games_before(board.zobrist(), day);
        list.push(n);
        if n == 0 {
            break;
        }
    }
    list
}

// ---- Stockfish ----

/// Looks at every position of these games in which there was something to choose.
fn check(cfg: &crate::engine::EngineLaunchConfig, games: &mut [Game], cancel: &AtomicBool, done: impl Fn(f32) + Sync) -> Result<bool> {
    let mut jobs = Vec::new();
    let mut places = Vec::new();
    for (n, game) in games.iter().enumerate() {
        let uci: Vec<&str> = game.uci.split(' ').collect();
        for (i, board) in boards(game).iter().enumerate().skip(FIRST_PLY) {
            if board.count_legal_moves() >= 3 && game.evals.get(i).is_some_and(|e| e.abs() < DECIDED) {
                jobs.push(Job { moves: uci[..i].join(" "), plies: i });
                places.push((n, i, *board));
            }
        }
    }
    let all = jobs.len().max(1) as f32;
    let Some(lines) = best_three(cfg, default_threads() as usize, &jobs, NODES, cancel, |n| done(n as f32 / all))? else {
        return Ok(false);
    };
    for game in games.iter_mut() {
        // Never empty, so that the game counts as checked.
        game.best = vec![None; game.evals.len()];
    }
    for ((n, i, board), lines) in places.into_iter().zip(lines) {
        let [a, b, c]: [Line; 3] = match lines.try_into() {
            Ok(lines) => lines,
            Err(_) => continue,
        };
        let best = board.legal_moves().into_iter().find(|m| plain_uci(&board, *m) == a.mv);
        let san = best.and_then(|m| move_to_san(&board, m)).map(|s| s.to_string()).unwrap_or_default();
        games[n].best[i] = Some(Best([a.score, b.score, c.score], a.mv, san));
    }
    Ok(true)
}

fn check_all(hub: &PlayHub, key: &str, cfg: &crate::engine::EngineLaunchConfig) -> Result<()> {
    let mut store = hub.read(key);
    let todo: Vec<usize> = (0..store.games.len()).filter(|&i| store.games[i].best.is_empty()).collect();
    for (n, batch) in todo.chunks(BATCH).enumerate() {
        let step = |part: f32| hub.stage("Checking with Stockfish", n * BATCH + (part * batch.len() as f32) as usize, todo.len());
        step(0.0);
        let mut games: Vec<Game> = batch.iter().map(|&i| store.games[i].clone()).collect();
        if !check(cfg, &mut games, &hub.cancel, step)? {
            return Ok(());
        }
        for (&i, game) in batch.iter().zip(games) {
            store.games[i] = game;
        }
        hub.save(key, &store)?;
    }
    Ok(())
}

// ---- Requests ----

#[derive(Debug, Clone, Deserialize)]
struct Ask {
    player: String,
    ids: Option<String>,
    fide: Option<u32>,
    months: Option<u32>,
}

#[derive(Serialize)]
struct Status {
    running: bool,
    progress: Progress,
    /// The run is for the player on the page.
    here: bool,
}

#[derive(Serialize)]
struct Everything {
    #[serde(flatten)]
    status: Status,
    /// As yyyymmdd. 0 if Talon has not looked yet.
    until: u32,
    since: u32,
    unchecked: usize,
    engine: bool,
    games: Vec<Game>,
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/dossier/play", get(get_all).post(post_run).delete(delete_run))
        .route("/api/dossier/play/run", get(get_run))
}

fn status(hub: &PlayHub, key: &str) -> Status {
    let progress = lock(&hub.progress).clone();
    Status { running: hub.running.load(Ordering::SeqCst), here: progress.key == key, progress }
}

async fn key_for(state: &AppState, ask: &Ask) -> Result<String, (axum::http::StatusCode, String)> {
    let ask = ask.clone();
    work(state, move |state| Ok(person(&*open(state)?, &ask).0)).await
}

async fn get_all(State(state): State<AppState>, headers: HeaderMap, Query(ask): Query<Ask>) -> Answer<Everything> {
    allow(&state, &headers)?;
    let key = key_for(&state, &ask).await?;
    let engine = engine_of(&state).await.is_some();
    let all = work(&state, move |state| {
        let store = state.play.read(&key);
        Ok(Everything {
            status: status(&state.play, &key),
            until: store.until,
            since: store.since,
            unchecked: store.games.iter().filter(|g| g.best.is_empty()).count(),
            engine,
            games: store.games,
        })
    });
    Ok(Json(all.await?))
}

async fn get_run(State(state): State<AppState>, headers: HeaderMap, Query(ask): Query<Ask>) -> Answer<Status> {
    allow(&state, &headers)?;
    let key = key_for(&state, &ask).await?;
    Ok(Json(status(&state.play, &key)))
}

async fn post_run(State(state): State<AppState>, headers: HeaderMap, Json(ask): Json<Ask>) -> Answer<Status> {
    allow(&state, &headers)?;
    let hub = Arc::clone(&state.play);
    let plan = work(&state, move |state| plan(state, &ask)).await?;
    let key = plan.key.clone();
    if hub.closing.load(Ordering::SeqCst) || hub.running.swap(true, Ordering::SeqCst) {
        return Ok(Json(status(&hub, &key)));
    }
    hub.cancel.store(false, Ordering::SeqCst);
    // Left over if the last run ended just as it was stopped.
    let _ = hub.stop.notified().now_or_never();
    *lock(&hub.progress) = Progress { key: key.clone(), stage: "Starting", ..Progress::default() };
    let engine = engine_of(&state).await;
    let now = status(&hub, &key);
    tokio::spawn(async move {
        // Its own task, so even a panic ends in a finished state instead of a stuck button.
        let (task_hub, task_state) = (Arc::clone(&hub), state.clone());
        let mut job = tokio::spawn(async move {
            let db = task_state.current_db();
            let found = download(&task_hub, &task_state.live.account, &plan, db).await;
            // Games that arrived before the connection broke are worth checking too.
            if let (Some(engine), Ok(true) | Err(_)) = (engine, &found) {
                let hub = Arc::clone(&task_hub);
                tokio::task::spawn_blocking(move || check_all(&hub, &plan.key, &engine)).await??;
            }
            found.map(|_| ())
        });
        let ended = tokio::select! {
            ended = &mut job => ended,
            _ = hub.stop.notified() => {
                // Stockfish stops by itself. A download ends at its next pause.
                match tokio::time::timeout(Duration::from_millis(1500), &mut job).await {
                    Ok(ended) => ended,
                    Err(_) => { job.abort(); let _ = job.await; Ok(Ok(())) }
                }
            }
        };
        let error = match ended {
            Ok(Ok(())) => None,
            Ok(Err(err)) => Some(err.to_string()),
            Err(_) => Some("The search stopped unexpectedly. Try again.".to_string()),
        };
        if let Some(error) = &error {
            tracing::warn!(error, "Getting a player's games ended early");
        }
        hub.note(|p| (p.error, p.waiting) = (error, false));
        hub.running.store(false, Ordering::SeqCst);
    });
    Ok(Json(now))
}

async fn delete_run(State(state): State<AppState>, headers: HeaderMap) -> Answer<bool> {
    allow(&state, &headers)?;
    state.play.stop();
    Ok(Json(true))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pgn(moves: &str) -> String {
        format!("[Event \"Open\"]\n[White \"A, B\"]\n[Black \"C, D\"]\n[Result \"1-0\"]\n[WhiteElo \"2500\"]\n[BlackElo \"2400\"]\n[WhiteFideId \"1\"]\n[BlackFideId \"2\"]\n[Variant \"Standard\"]\n[UTCDate \"2026.08.10\"]\n\n{moves} 1-0\n")
    }

    #[test]
    fn a_game_is_read_from_the_side_of_the_player() {
        let moves = "1. e4 { [%eval 0.18] [%clk 1:30:56] } 1... d5 { [%eval 0.5] } { [%clk 1:29:00] } 2. exd5 { [%eval 0.4] } 2... Qxd5 { [%eval 0.4] } 3. Nc3 { [%eval #-3] } ";
        let mut text = moves.to_string();
        for (i, m) in "Qa5 d4 Nf6 Nf3 c6 Bc4 Bf5 Bd2 e6 Nd5 Qd8 Nxf6+ Qxf6 Qe2 Nd7".split(' ').enumerate() {
            let number = if i % 2 == 0 { format!("{}...", 3 + i / 2) } else { format!("{}.", 4 + i / 2) };
            text += &format!("{number} {m} {{ [%eval 0.3] }} ");
        }
        let g = read_game("x", &pgn(&text), 2).expect("a game");
        assert_eq!((g.white, g.half, g.elo, g.rival_elo, g.rival.as_str()), (false, 0, 2400, 2500, "A, B"));
        assert_eq!(g.evals[..6], [20, 18, 50, 40, 40, -10_000]);
        assert_eq!(g.clocks[..3], [None, Some(5456), Some(5340)]);
        // Two queens, a capture after 2.exd5, and a check later.
        assert_eq!(g.marks[..4], [8, 8, 8, 9]);
        assert_eq!(g.marks.iter().filter(|m| **m & 2 > 0).count(), 1);
        assert_eq!(g.evals.len(), g.uci.split(' ').count() + 1);
        assert_eq!(read_game("x", &pgn(&text), 3), None);
        assert_eq!(read_game("x", &pgn("1. e4 e5"), 2), None);
    }

    #[test]
    fn tournaments_are_asked_only_around_known_games() {
        let day = |y, m, d| NaiveDate::from_ymd_opt(y, m, d).unwrap();
        let tour = |from: NaiveDate, to: NaiveDate| Tour { dates: [from, to].map(|d| d.and_hms_opt(12, 0, 0).unwrap().and_utc().timestamp_millis()).to_vec(), ..Tour::default() };
        let calendar = Calendar { days: [day(2026, 8, 12)].into(), months: [(2026, 5)].into(), known_until: Some(day(2026, 12, 1)) };
        assert!(calendar.near(&tour(day(2026, 8, 1), day(2026, 8, 10))));
        assert!(!calendar.near(&tour(day(2026, 8, 1), day(2026, 8, 9))));
        assert!(calendar.near(&tour(day(2026, 5, 20), day(2026, 5, 21))));
        assert!(calendar.near(&tour(day(2026, 12, 20), day(2026, 12, 21))));
        assert!(calendar.empty_month(2026, 7) && !calendar.empty_month(2026, 8) && !calendar.empty_month(2026, 12));
        assert!(Calendar::default().near(&tour(day(2026, 7, 1), day(2026, 7, 2))));
    }

    #[test]
    fn a_full_name_decides_who_is_meant() {
        let person = |id, name: &str| Candidate { id, name: name.into(), federation: None, year: None, standard: None };
        let list = vec![person(1, "Sevian, Samuel"), person(2, "Sevian, Armen")];
        assert_eq!(narrow(list.clone(), "Sevian,Samuel").iter().map(|c| c.id).collect::<Vec<_>>(), [1]);
        assert_eq!(narrow(list, "Sevian, S").len(), 2);
    }
}
