//! Downloads the latest games from Lichess's official broadcasts into the live store.
//!
//! Runs only when asked. Lichess allows one request at a time and sends a round it has not
//! cached at about ten games a second, or thirty to a user who signed in, so the work is in asking for as little as possible:
//! events without strong players are skipped, finished rounds are never requested again,
//! rounds still being played are requested "only if changed", and a download stops once the
//! last wanted game has arrived. Games become searchable as they come in.

use crate::lichess_account::LichessAccount;
use anyhow::{anyhow, bail, Result};
use chess_cloud_db::live::{
    reference_covers_until, write_atomically, EventInfo, LiveDb, RoundState, Upsert,
};
use chess_cloud_db::DbReader;
use chrono::{DateTime, Datelike, Utc};
use futures_util::FutureExt;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard};
use std::time::{Duration, Instant};
use tracing::{info, warn};

const LICHESS: &str = "https://lichess.org";
/// Outside top events, one player must have this rating.
const MIN_ELO: u16 = 2200;
/// Lichess's highest tier: world championships, Olympiads and similar. All games are kept.
const TOP_TIER: u8 = 5;
const DAY: i64 = 86_400;
/// How far back the first download goes.
const FIRST_DAYS: i64 = 10;
/// This many of the newest rounds of every event come before the older rounds of any, so one
/// huge event does not keep today's games of the others waiting.
const NEWEST_ROUNDS: usize = 2;
const MAX_PAGES: u32 = 4;
const SAVE_EVERY: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Default, Serialize)]
pub struct Progress {
    pub running: bool,
    pub events_done: usize,
    pub events_total: usize,
    pub added: usize,
    pub updated: usize,
    pub requests: usize,
    pub unchanged_rounds: usize,
    pub bytes: u64,
    pub elapsed_ms: u64,
    /// Lichess asked for a break; the download goes on by itself afterwards.
    pub waiting: bool,
    pub error: Option<String>,
    /// What this download changed, event by event.
    pub events: Vec<EventCount>,
    /// Games that arrived, also those that were saved already.
    pub received: usize,
    /// About how many will arrive. Zero when that is not known.
    pub expected: usize,
    /// How much is done, from 0 to 1. Never goes down.
    pub fraction: f32,
    pub seconds_left: Option<u32>,
    #[serde(skip)]
    steps: usize,
}

impl Progress {
    /// Works out `fraction`. `part` is how far the event being read is.
    fn advance(&mut self, max_games: Option<usize>, part: f32) {
        let share = |done: usize, all: usize| if all == 0 { 0.0 } else { done as f32 / all as f32 };
        let done = match (self.expected, max_games) {
            (0, max) => {
                let events = (self.steps as f32 + part) / (2 * self.events_total).max(1) as f32;
                events.max(max.map_or(0.0, |max| share(self.added, max)))
            }
            (all, _) => share(self.received, all),
        };
        self.fraction = self.fraction.max(done.min(0.99));
    }
}

/// What a tournament would download.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct Estimate {
    pub games: usize,
    pub seconds: u32,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct EventCount {
    pub name: String,
    pub added: usize,
    pub updated: usize,
}

/// What the user asked for. The default is everything that is new.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Wanted {
    /// Stop after this many games.
    pub max_games: Option<usize>,
    /// Lichess id of the one event to get, with all its rounds and players.
    pub event: Option<String>,
}

/// An event the user can choose.
#[derive(Debug, Clone, Serialize)]
pub struct EventChoice {
    pub id: String,
    pub name: String,
    pub playing: bool,
}

#[derive(Debug, Serialize)]
pub struct LiveStatus {
    #[serde(flatten)]
    pub progress: Progress,
    pub games: usize,
    pub last_updated: Option<i64>,
}

pub struct LiveHub {
    pub account: LichessAccount,
    path: PathBuf,
    /// Read from disk on first use, so it costs nothing at startup.
    db: RwLock<Option<LiveDb>>,
    running: AtomicBool,
    progress: Mutex<Progress>,
    stop: tokio::sync::Notify,
    closing: AtomicBool,
    saving: Mutex<()>,
    /// The events Lichess listed last, and when.
    choices: Mutex<Option<(Instant, Vec<EventChoice>)>>,
    /// Estimates made so far, by event. One is used up by its download.
    estimates: Mutex<HashMap<String, (Instant, usize)>>,
    /// Seconds a game took in the last download, and the speed Lichess allowed then.
    pace: Mutex<Option<(Duration, f32)>>,
}

pub struct LiveGuard<'a>(RwLockReadGuard<'a, Option<LiveDb>>);

impl std::ops::Deref for LiveGuard<'_> {
    type Target = LiveDb;
    fn deref(&self) -> &LiveDb {
        self.0.as_ref().expect("loaded before the guard is made")
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl LiveHub {
    pub fn new(data_dir: &Path) -> Self {
        Self::with_base(data_dir, LICHESS)
    }

    fn with_base(data_dir: &Path, base: &str) -> Self {
        Self {
            path: data_dir.join("live").join("latest-games.bin"),
            account: LichessAccount::new(data_dir, base),
            db: RwLock::new(None),
            running: AtomicBool::new(false),
            progress: Mutex::new(Progress::default()),
            stop: tokio::sync::Notify::new(),
            closing: AtomicBool::new(false),
            saving: Mutex::new(()),
            choices: Mutex::new(None),
            estimates: Mutex::default(),
            pace: Mutex::default(),
        }
    }

    pub fn read(&self) -> LiveGuard<'_> {
        loop {
            let guard = self.db.read().unwrap_or_else(|e| e.into_inner());
            if guard.is_some() {
                return LiveGuard(guard);
            }
            drop(guard);
            let mut slot = self.db.write().unwrap_or_else(|e| e.into_inner());
            if slot.is_none() {
                *slot = Some(LiveDb::load(&self.path).unwrap_or_else(|err| {
                    // Everything in it can be downloaded again. Keep the file for a look.
                    warn!(error = %err, "Starting with empty latest games");
                    let _ = std::fs::rename(&self.path, self.path.with_extension("damaged"));
                    LiveDb::default()
                }));
            }
        }
    }

    fn edit<T>(&self, f: impl FnOnce(&mut LiveDb) -> T) -> T {
        drop(self.read());
        let mut slot = self.db.write().unwrap_or_else(|e| e.into_inner());
        f(slot.get_or_insert_with(LiveDb::default))
    }

    fn save(&self) -> Result<()> {
        let _one = self.saving.lock().unwrap_or_else(|e| e.into_inner());
        let bytes = self.read().to_bytes()?;
        write_atomically(&self.path, &bytes)
    }

    fn note(&self, f: impl FnOnce(&mut Progress)) {
        f(&mut self.progress.lock().unwrap_or_else(|e| e.into_inner()));
    }

    pub fn status(&self) -> LiveStatus {
        let progress = self.progress.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let db = self.read();
        LiveStatus {
            progress,
            games: db.visible_len(),
            last_updated: db.state.last_updated,
        }
    }

    /// Number of saved games. Reads only the start of the file until something needs the games.
    pub fn saved_games(&self) -> usize {
        if let Some(db) = self.db.read().unwrap_or_else(|e| e.into_inner()).as_ref() {
            return db.len();
        }
        LiveDb::count_in(&self.path).unwrap_or(0)
    }

    /// Ends a running download. Games that arrived are kept, and the next one goes on from there.
    pub fn stop(&self) {
        if self.running.load(Ordering::SeqCst) {
            self.stop.notify_one();
        }
    }

    /// For closing Talon: ends a download and waits until its games are saved.
    pub async fn close(&self) {
        self.closing.store(true, Ordering::SeqCst);
        self.stop();
        let limit = Instant::now() + Duration::from_secs(3);
        while self.running.load(Ordering::SeqCst) && Instant::now() < limit {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Events that can be chosen. Asks Lichess at most every five minutes.
    pub async fn choices(self: &Arc<Self>) -> Result<Vec<EventChoice>> {
        let known = || {
            let known = self.choices.lock().unwrap_or_else(|e| e.into_inner());
            known.as_ref().filter(|(at, _)| at.elapsed() < Duration::from_secs(300)).map(|k| k.1.clone())
        };
        if let Some(known) = known() {
            return Ok(known);
        }
        let mut sync = Sync::new(Arc::clone(self), Wanted::default())?;
        let top: Top = sync.get_json("/api/broadcast/top?page=1").await?;
        let entries: Vec<Entry> = top.active.into_iter().chain(top.past.current_page_results).collect();
        self.offer(&entries);
        Ok(known().unwrap_or_default())
    }

    /// About how many games a tournament would download now, and how long that takes.
    pub async fn estimate(self: &Arc<Self>, event: &str) -> Result<Estimate> {
        let known = lock(&self.estimates).get(event).copied();
        let games = match known.filter(|(at, _)| at.elapsed() < Duration::from_secs(300)) {
            Some((_, games)) => games,
            None => {
                let games = Sync::new(Arc::clone(self), Wanted::default())?.count_games(event).await?;
                lock(&self.estimates).insert(event.to_string(), (Instant::now(), games));
                games
            }
        };
        Ok(Estimate { games, seconds: (games as f32 * self.pace()).ceil() as u32 })
    }

    /// Seconds for each game: as measured last time, or else what Lichess allows.
    fn pace(&self) -> f32 {
        let allowed = self.account.per_game();
        let measured = lock(&self.pace).filter(|(then, _)| *then == allowed);
        measured.map_or(allowed.as_secs_f32(), |m| m.1)
    }

    fn offer(&self, entries: &[Entry]) {
        let now = Utc::now().timestamp();
        let mut seen = HashSet::new();
        let choices = entries
            .iter()
            .filter(|e| e.wanted(now) && seen.insert(e.tour.id.clone()))
            .map(|e| EventChoice {
                id: e.tour.id.clone(),
                name: e.group.clone().unwrap_or_else(|| e.tour.name.clone()),
                playing: e.round.ongoing,
            })
            .collect();
        *self.choices.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), choices));
    }

    /// Hides live copies of games that a newer reference database now has.
    pub fn sync_with_reference(&self, reference: &DbReader) {
        let stamp = reference.meta.updated_at.to_rfc3339();
        let stale = {
            let db = self.read();
            !db.is_empty() && db.state.reference_stamp != stamp
        };
        if stale {
            self.edit(|db| db.hide_official(reference));
            if let Err(err) = self.save() {
                warn!(error = %err, "Could not save latest games");
            }
        }
    }

    /// Starts a download unless one is already running.
    pub fn start(self: &Arc<Self>, reference: Option<Arc<DbReader>>, wanted: Wanted) {
        if self.closing.load(Ordering::SeqCst) || self.running.swap(true, Ordering::SeqCst) {
            return;
        }
        self.note(|p| {
            *p = Progress {
                running: true,
                ..Default::default()
            }
        });
        // Left over if the last download ended just as it was stopped.
        let _ = self.stop.notified().now_or_never();
        let hub = Arc::clone(self);
        tokio::spawn(async move {
            let started = Instant::now();
            // Its own task, so even a panic ends in a finished state instead of a stuck button.
            let (sync_hub, known) = (Arc::clone(&hub), reference.clone());
            let mut job = tokio::spawn(Sync::run(sync_hub, known, wanted));
            let ended = tokio::select! {
                ended = &mut job => ended,
                _ = hub.stop.notified() => {
                    // Dropped at its next pause, which also closes the connection to Lichess.
                    job.abort();
                    let _ = job.await;
                    let hub = Arc::clone(&hub);
                    tokio::task::spawn_blocking(move || {
                        let reference = reference.filter(|_| !hub.closing.load(Ordering::SeqCst));
                        if let Some(reference) = reference {
                            hub.edit(|db| db.hide_official(&reference));
                        }
                        hub.save()
                    })
                    .await
                }
            };
            let error = match ended {
                Ok(Ok(())) => None,
                Ok(Err(err)) => Some(err.to_string()),
                Err(_) => Some("The download stopped unexpectedly.".to_string()),
            };
            hub.note(|p| {
                p.running = false;
                p.waiting = false;
                p.elapsed_ms = started.elapsed().as_millis() as u64;
                p.error = error;
                info!(progress = ?p, "Latest games download finished");
            });
            hub.running.store(false, Ordering::SeqCst);
        });
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct TourInfo {
    #[serde(rename = "fideTC")]
    fide_tc: String,
    location: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct Tour {
    id: String,
    name: String,
    tier: u8,
    info: TourInfo,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Round {
    id: String,
    ongoing: bool,
    finished: bool,
    starts_at: Option<i64>,
    finished_at: Option<i64>,
}

impl Round {
    fn starts(&self) -> Option<i64> {
        self.starts_at.or(self.finished_at).map(|ms| ms / 1000)
    }
    /// A round that was abandoned without being closed counts as over after two days.
    fn over(&self, now: i64) -> bool {
        self.finished || self.starts().is_some_and(|s| !self.ongoing && now - s > 2 * DAY)
    }
    fn begun(&self, now: i64) -> bool {
        self.finished || self.ongoing || self.starts().is_some_and(|s| s <= now)
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Entry {
    tour: Tour,
    round: Round,
    group: Option<String>,
    round_to_link: Option<Round>,
}

impl Entry {
    fn wanted(&self, now: i64) -> bool {
        !is_engine_event(&self.tour.name)
            && (self.round.begun(now) || self.round_to_link.as_ref().is_some_and(|r| r.begun(now)))
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Page {
    current_page_results: Vec<Entry>,
    next_page: Option<u32>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Top {
    active: Vec<Entry>,
    past: Page,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Group {
    tours: Vec<GroupTour>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct GroupTour {
    id: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct TourDetail {
    tour: Tour,
    rounds: Vec<Round>,
    group: Option<Group>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RoundDetail {
    games: Vec<Board>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Board {
    id: String,
    players: Vec<Player>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Player {
    rating: Option<u16>,
}

pub fn is_engine_event(name: &str) -> bool {
    let name = name.to_lowercase();
    ["tcec", "ccrl", "cegt", "computer chess", "engine"]
        .iter()
        .any(|m| name.contains(m))
        || name.split(|c: char| !c.is_alphanumeric()).any(|w| w == "ccc")
}

/// A section open only to players below the rating limit, such as "U1800" or "FIDE U2200".
pub fn is_rating_capped(name: &str) -> bool {
    name.split(|c: char| !c.is_alphanumeric()).any(|w| {
        w.strip_prefix(['U', 'u', '<'])
            .filter(|n| n.len() == 4)
            .and_then(|n| n.parse::<u16>().ok())
            .is_some_and(|n| n <= MIN_ELO)
    })
}

fn ymd(secs: i64) -> (u16, u8, u8) {
    DateTime::<Utc>::from_timestamp(secs, 0)
        .map(|d| (d.year() as u16, d.month() as u8, d.day() as u8))
        .unwrap_or_default()
}

fn day_key(secs: i64) -> u32 {
    let (y, m, d) = ymd(secs);
    y as u32 * 10_000 + m as u32 * 100 + d as u32
}

/// Takes the complete games off the front of a PGN stream, leaving the unfinished tail.
fn drain_games(buf: &mut Vec<u8>, at_end: bool) -> Vec<String> {
    const START: &[u8] = b"\n[Event ";
    let mut games = Vec::new();
    let mut from = 0;
    let mut search = 1;
    while search < buf.len() {
        let Some(hit) = buf[search..].windows(START.len()).position(|w| w == START) else {
            break;
        };
        let end = search + hit;
        games.push(String::from_utf8_lossy(&buf[from..end]).into_owned());
        from = end + 1;
        search = from + 1;
    }
    if at_end {
        games.push(String::from_utf8_lossy(&buf[from..]).into_owned());
        buf.clear();
    } else {
        buf.drain(..from);
    }
    games.retain(|g| !g.trim().is_empty());
    games
}

fn game_key(pgn: &str) -> Option<&str> {
    let line = pgn.lines().find(|l| l.starts_with("[GameURL "))?;
    line.trim_end_matches(['"', ']']).rsplit('/').next()
}

struct Sync {
    hub: Arc<LiveHub>,
    client: reqwest::Client,
    started: Instant,
    last_save: Instant,
    now: i64,
    /// Rounds before this are not wanted.
    since: i64,
    /// Refusals in a row.
    pauses: u8,
    next_round_at: Instant,
    /// Lichess counts a round as still downloading for this long per game, even when it arrived at
    /// once, and refuses a third at that point. Asking slower avoids the minute's wait that follows.
    per_game: Duration,
    wanted: Wanted,
}

impl Sync {
    fn new(hub: Arc<LiveHub>, wanted: Wanted) -> Result<Self> {
        let client = reqwest::Client::builder()
            .user_agent("chess-database-client")
            .connect_timeout(Duration::from_secs(8))
            .read_timeout(Duration::from_secs(30))
            .build()?;
        let now = Utc::now().timestamp();
        Ok(Self {
            hub,
            client,
            started: Instant::now(),
            last_save: Instant::now(),
            now,
            since: now - FIRST_DAYS * DAY,
            pauses: 0,
            next_round_at: Instant::now(),
            per_game: Duration::ZERO,
            wanted,
        })
    }

    async fn run(hub: Arc<LiveHub>, reference: Option<Arc<DbReader>>, wanted: Wanted) -> Result<()> {
        let mut sync = Self::new(hub, wanted)?;
        let now = sync.now;
        let one_event = sync.wanted.event.clone();
        // Goes first: it doubles as the connection check.
        let mut entries = Vec::new();
        let top: Top = sync.get_json("/api/broadcast/top?page=1").await?;

        if one_event.is_some() {
            sync.since = 0;
        } else if let Some(reference) = reference.clone() {
            let from = day_key(sync.since);
            let today = day_key(now);
            let covered = tokio::task::spawn_blocking(move || {
                reference_covers_until(&reference, from, today)
            })
            .await?;
            if let Some(day) = covered {
                // The weekly file can miss games of its last days, so overlap a little.
                let day = chrono::NaiveDate::from_ymd_opt(
                    (day / 10_000) as i32,
                    day / 100 % 100,
                    day % 100,
                )
                .and_then(|d| d.and_hms_opt(0, 0, 0))
                .map_or(sync.since, |d| d.and_utc().timestamp());
                sync.since = sync.since.max(day - DAY);
            }
        }

        // Later downloads only page back to the previous one.
        let page_back_to = {
            let db = sync.hub.read();
            sync.since
                .max(db.state.last_updated.map_or(0, |t| t - DAY))
        };
        entries.extend(top.active);
        let mut page = top.past;
        let mut number = 1;
        loop {
            let oldest = page
                .current_page_results
                .last()
                .and_then(|e| e.round.finished_at)
                .map_or(0, |ms| ms / 1000);
            entries.append(&mut page.current_page_results);
            let found = one_event.as_ref().is_some_and(|id| entries.iter().any(|e| e.tour.id == *id));
            if found || page.next_page.is_none() || oldest < page_back_to || number >= MAX_PAGES {
                break;
            }
            number += 1;
            let next: Top = sync
                .get_json(&format!("/api/broadcast/top?page={number}"))
                .await?;
            page = next.past;
        }

        sync.hub.offer(&entries);
        entries.retain(|e| e.wanted(now) && one_event.as_ref().is_none_or(|id| e.tour.id == *id));
        if entries.is_empty() && one_event.is_some() {
            bail!("Lichess no longer lists this event. Choose another.");
        }
        // The strongest events first, then the most recent.
        entries.sort_by_key(|e| {
            let latest = e.round.finished_at.or(e.round.starts_at).unwrap_or(0);
            std::cmp::Reverse((e.tour.tier, latest))
        });
        sync.hub.note(|p| p.events_total = entries.len());
        if let Some(id) = &one_event {
            // Without a count the bar goes by events instead.
            let games = sync.hub.estimate(id).await.map_or(0, |e| e.games);
            lock(&sync.hub.estimates).remove(id);
            let most = sync.wanted.max_games.unwrap_or(usize::MAX);
            sync.hub.note(|p| p.expected = games.min(most));
        }

        // Then this was not everything, and the next download must look back as far again.
        let mut limited = one_event.is_some();
        let mut failed = None;
        let mut left: Vec<&Entry> = entries.iter().collect();
        'download: for newest_only in [true, false] {
            for entry in std::mem::take(&mut left) {
                match sync.event(entry, newest_only).await {
                    Ok(true) => sync.finished(if newest_only { 2 } else { 1 }, true),
                    Ok(false) => {
                        sync.finished(1, false);
                        left.push(entry);
                    }
                    // One broken event must not cost the others. A lost connection ends the run.
                    Err(err) => {
                        if matches!(err.downcast_ref(), Some(Stop::Enough)) {
                            limited = true;
                            break 'download;
                        }
                        let offline = err.downcast_ref::<Stop>().is_some();
                        warn!(event = %entry.tour.name, error = %err, "Event skipped");
                        failed = Some(err);
                        if offline {
                            break 'download;
                        }
                        sync.finished(if newest_only { 2 } else { 1 }, true);
                    }
                }
            }
        }

        let hub = Arc::clone(&sync.hub);
        let stopped = failed.as_ref().is_some_and(|e| e.downcast_ref::<Stop>().is_some());
        tokio::task::spawn_blocking(move || {
            hub.edit(|db| {
                if let Some(reference) = &reference {
                    db.hide_official(reference);
                }
                db.prune(now);
                if !stopped && !limited {
                    db.state.last_updated = Some(now);
                }
            });
            hub.save()
        })
        .await??;
        match failed {
            Some(err) if stopped => Err(err),
            Some(_) => bail!("Some events could not be read. The next update tries them again."),
            None => Ok(()),
        }
    }

    /// Each event has two steps: its newest rounds, then the older ones.
    fn finished(&self, steps: usize, whole: bool) {
        self.hub.note(|p| {
            p.steps += steps;
            p.events_done += whole as usize;
            p.advance(self.wanted.max_games, 0.0);
        });
    }

    /// Adds up what Lichess says each player has played. A little high because of byes.
    async fn count_games(&mut self, event: &str) -> Result<usize> {
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct Played {
            played: usize,
        }
        let detail: TourDetail = self.get_json(&format!("/api/broadcast/{event}")).await?;
        let mut sections = vec![event.to_string()];
        let others = detail.group.iter().flat_map(|g| &g.tours).map(|t| t.id.clone());
        sections.extend(others.filter(|id| id != event));
        let mut rounds: Vec<String> = detail.rounds.into_iter().map(|r| r.id).collect();
        let mut played = 0;
        for id in &sections {
            let players: Vec<Played> = self.get_json(&format!("/broadcast/{id}/players")).await?;
            played += players.iter().map(|p| p.played).sum::<usize>();
            let been_here = self.hub.read().state.tours.contains_key(id);
            if id != event && been_here {
                let detail: TourDetail = self.get_json(&format!("/api/broadcast/{id}")).await?;
                rounds.extend(detail.rounds.into_iter().map(|r| r.id));
            }
        }
        let saved = self.hub.read().games_of_done_rounds(rounds.iter().map(String::as_str));
        Ok((played / 2).saturating_sub(saved))
    }

    async fn save_sometimes(&mut self) -> Result<()> {
        if self.last_save.elapsed() >= SAVE_EVERY {
            let hub = Arc::clone(&self.hub);
            tokio::task::spawn_blocking(move || hub.save()).await??;
            self.last_save = Instant::now();
        }
        Ok(())
    }

    /// Returns false if older rounds are still to be downloaded.
    async fn event(&mut self, entry: &Entry, newest_only: bool) -> Result<bool> {
        let mark = |r: &Round| format!("{}{}{:?}", r.id, r.ongoing, r.finished_at);
        let key = format!(
            "{}|{}",
            mark(&entry.round),
            entry.round_to_link.as_ref().map(mark).unwrap_or_default()
        );
        // An event with several sections is listed once, so remember its other sections.
        let mut sections = vec![entry.tour.id.clone()];
        let (known, listed_changed) = {
            let db = self.hub.read();
            let known = entry.group.as_ref().and_then(|g| db.state.groups.get(g)).cloned();
            let changed = db.state.tours.get(&entry.tour.id).is_none_or(|t| t.key != key);
            (known, changed)
        };
        let known_group = known.is_some();
        for id in known.unwrap_or_default() {
            if !sections.contains(&id) {
                sections.push(id);
            }
        }
        let mut complete = true;
        let mut at = 0;
        while at < sections.len() {
            let id = sections[at].clone();
            let listed = at == 0;
            at += 1;
            let due = {
                let db = self.hub.read();
                match db.state.tours.get(&id) {
                    None => true,
                    Some(_) if listed && listed_changed => true,
                    Some(_) if self.wanted.event.is_some() => true,
                    Some(t) => !t.skip && self.now >= t.next_check,
                }
            };
            let need_sections = listed && entry.group.is_some() && !known_group;
            if !due && !need_sections {
                continue;
            }
            let detail: TourDetail = self.get_json(&format!("/api/broadcast/{id}")).await?;
            if let (true, Some(name), Some(group)) = (listed, &entry.group, &detail.group) {
                let ids: Vec<String> = group.tours.iter().map(|t| t.id.clone()).collect();
                sections.extend(ids.iter().filter(|i| **i != id).cloned());
                let mut seen = HashSet::new();
                sections.retain(|i| seen.insert(i.clone()));
                self.hub.edit(|db| db.state.groups.insert(name.clone(), ids));
            }
            complete &= self
                .section(&detail, entry.tour.tier, listed.then_some(&key), newest_only)
                .await?;
        }
        Ok(complete)
    }

    /// Downloads what is new in one section of an event. Returns false if older rounds are left.
    async fn section(
        &mut self,
        detail: &TourDetail,
        tier: u8,
        key: Option<&String>,
        newest_only: bool,
    ) -> Result<bool> {
        let tour = &detail.tour;
        // A chosen event comes in full, like a top one.
        let top = tour.tier.max(tier) >= TOP_TIER || self.wanted.event.is_some();
        let mut skip = is_engine_event(&tour.name) || (!top && is_rating_capped(&tour.name));
        let mut wanted: Vec<&Round> = {
            let db = self.hub.read();
            detail
                .rounds
                .iter()
                .filter(|r| r.begun(self.now) && r.starts().is_some_and(|s| s >= self.since))
                .filter(|r| !db.state.rounds.get(&r.id).is_some_and(|s| s.done && (s.all || !top)))
                .collect()
        };
        wanted.sort_by_key(|r| std::cmp::Reverse(r.starts()));
        let mut older_left = false;
        let rounds = wanted.len().min(if newest_only { NEWEST_ROUNDS } else { usize::MAX });
        for (n, round) in wanted.into_iter().enumerate() {
            let part = n as f32 / rounds.max(1) as f32;
            self.hub.note(|p| p.advance(self.wanted.max_games, part));
            if skip {
                break;
            }
            if newest_only && n >= NEWEST_ROUNDS {
                older_left = true;
                break;
            }
            let mut last_wanted = None;
            let mut boards = 0;
            let first_time = !self.hub.read().state.rounds.contains_key(&round.id);
            if !top && first_time {
                // Small and quick, unlike the games: shows who is playing.
                let r: RoundDetail = self
                    .get_json(&format!("/api/broadcast/-/-/{}", round.id))
                    .await?;
                let rated = r.games.iter().any(|b| b.players.iter().any(|p| p.rating.is_some()));
                let strong = |b: &&Board| b.players.iter().any(|p| p.rating.unwrap_or(0) >= MIN_ELO);
                boards = r.games.len();
                last_wanted = r.games.iter().rfind(strong).map(|b| b.id.clone());
                if last_wanted.is_none() {
                    skip = rated;
                    continue;
                }
            }
            let info = EventInfo {
                name: tour.name.clone(),
                location: tour.info.location.clone(),
                speed: tour.info.fide_tc.clone(),
                start_day: round.starts().map(ymd).unwrap_or_default(),
                round_id: round.id.clone(),
                min_elo: if top { 0 } else { MIN_ELO },
            };
            self.round(round, &info, last_wanted.as_deref(), boards).await?;
            self.save_sometimes().await?;
        }
        if older_left {
            return Ok(false);
        }

        // Nothing can happen before the next round starts.
        let next_check = detail
            .rounds
            .iter()
            .filter(|r| !r.over(self.now))
            .map(|r| match r.starts() {
                Some(s) if s > self.now => s,
                Some(_) => 0,
                None => self.now + 1800,
            })
            .min()
            // Lichess can take ten minutes to list a round it added later.
            .unwrap_or(self.now + DAY);
        self.hub.edit(|db| {
            let t = db.state.tours.entry(tour.id.clone()).or_default();
            t.skip = skip;
            t.next_check = next_check;
            t.seen = self.now;
            if let Some(key) = key {
                t.key = key.clone();
            }
        });
        Ok(true)
    }

    async fn round(
        &mut self,
        round: &Round,
        info: &EventInfo,
        last_wanted: Option<&str>,
        boards: usize,
    ) -> Result<()> {
        let all = info.min_elo == 0;
        let since = self
            .hub
            .read()
            .state
            .rounds
            .get(&round.id)
            // Asking "only if changed" would leave out the games below the rating limit.
            .filter(|r| r.all || !all)
            .map(|r| r.last_modified.clone())
            .filter(|s| !s.is_empty());
        if self.wanted.event.is_some() {
            self.hub.edit(|db| db.state.asked_for.insert(round.id.clone()));
        }
        let path = format!("/api/broadcast/round/{}.pgn", round.id);
        tokio::time::sleep_until(self.next_round_at.into()).await;
        let hub = Arc::clone(&self.hub);
        let _turn = hub.account.turn.lock().await;
        let asked = Instant::now();
        let mut received = 0;
        let Some(mut resp) = self.get(&path, since.as_deref()).await? else {
            self.hub.note(|p| p.unchanged_rounds += 1);
            self.finish_round(round, since.unwrap_or_default(), all);
            return Ok(());
        };
        let modified = resp
            .headers()
            .get("last-modified")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let mut buf: Vec<u8> = Vec::new();
        let pace = self.hub.pace();
        loop {
            let chunk = resp.chunk().await.map_err(|_| anyhow!(Stop::Offline))?;
            let at_end = chunk.is_none();
            if let Some(chunk) = chunk {
                self.hub.note(|p| {
                    p.bytes += chunk.len() as u64;
                    p.elapsed_ms = self.started.elapsed().as_millis() as u64;
                });
                buf.extend_from_slice(&chunk);
            }
            let games = drain_games(&mut buf, at_end);
            received += games.len();
            self.hub.note(|p| {
                p.received += games.len();
                // The real count can be a little higher than the estimate.
                if p.expected > 0 {
                    p.expected = p.expected.max(p.received);
                    p.advance(self.wanted.max_games, 0.0);
                    p.seconds_left = Some(((p.expected - p.received) as f32 * pace).ceil() as u32);
                }
            });
            if !games.is_empty() {
                let so_far = self.hub.progress.lock().unwrap_or_else(|e| e.into_inner()).added;
                let left = self.wanted.max_games.unwrap_or(usize::MAX).saturating_sub(so_far);
                let (added, updated) = self.hub.edit(|db| {
                    let (mut added, mut updated) = (0, 0);
                    for pgn in games.iter() {
                        if added >= left {
                            break;
                        }
                        match db.upsert_pgn(pgn, info) {
                            Upsert::Added => added += 1,
                            Upsert::Updated => updated += 1,
                            _ => {}
                        }
                    }
                    (added, updated)
                });
                self.hub.note(|p| {
                    p.added += added;
                    p.updated += updated;
                    if added + updated > 0 {
                        let at = p.events.iter().position(|e| e.name == info.name).unwrap_or_else(|| {
                            p.events.push(EventCount { name: info.name.clone(), ..Default::default() });
                            p.events.len() - 1
                        });
                        p.events[at].added += added;
                        p.events[at].updated += updated;
                    }
                });
                if added >= left {
                    // The round stays unfinished, so the next download gets the rest of it.
                    bail!(Stop::Enough);
                }
            }
            let enough = last_wanted.is_some()
                && games.iter().any(|g| game_key(g) == last_wanted);
            if at_end || enough {
                break;
            }
        }
        if received >= 10 {
            let took = asked.elapsed().as_secs_f32() / received as f32;
            *lock(&self.hub.pace) = Some((self.per_game, took));
        }
        // A download that was cut short may still count in full.
        self.next_round_at = asked + self.per_game * received.max(boards) as u32;
        self.finish_round(round, modified, all);
        Ok(())
    }

    fn finish_round(&self, round: &Round, last_modified: String, all: bool) {
        let state = RoundState {
            last_modified,
            done: round.over(self.now),
            all,
            seen: self.now,
        };
        self.hub.edit(|db| db.state.rounds.insert(round.id.clone(), state));
    }

    async fn get_json<T: serde::de::DeserializeOwned>(&mut self, path: &str) -> Result<T> {
        let hub = Arc::clone(&self.hub);
        let _turn = hub.account.turn.lock().await;
        let resp = self
            .get(path, None)
            .await?
            .ok_or_else(|| anyhow!("unexpected empty answer"))?;
        let body = resp.bytes().await.map_err(|_| anyhow!(Stop::Offline))?;
        self.hub.note(|p| p.bytes += body.len() as u64);
        Ok(serde_json::from_slice(&body)?)
    }

    /// One request. `None` means the page did not change since `modified_since`.
    async fn get(&mut self, path: &str, modified_since: Option<&str>) -> Result<Option<reqwest::Response>> {
        loop {
            let account = &self.hub.account;
            let request = || {
                let req = self.client.get(format!("{}{path}", account.base()));
                match modified_since {
                    Some(since) => req.header("If-Modified-Since", since),
                    None => req,
                }
            };
            self.hub.note(|p| {
                p.requests += 1;
                p.elapsed_ms = self.started.elapsed().as_millis() as u64;
            });
            // Only game downloads are faster signed in, so only they say who is asking.
            let resp = if path.ends_with(".pgn") {
                let sent = account.send(request).await;
                sent.map(|(resp, per_game)| {
                    self.per_game = per_game;
                    resp
                })
            } else {
                request().send().await
            };
            let resp = resp.map_err(|_| anyhow!(Stop::Offline))?;
            match resp.status().as_u16() {
                304 => return Ok(None),
                200..=299 => {
                    self.pauses = 0;
                    return Ok(Some(resp));
                }
                429 => {
                    // Lichess asks clients to wait a full minute after this answer.
                    if self.pauses >= 3 {
                        bail!(Stop::Busy);
                    }
                    self.pauses += 1;
                    self.hub.note(|p| p.waiting = true);
                    tokio::time::sleep(Duration::from_secs(60)).await;
                    self.hub.note(|p| p.waiting = false);
                }
                500..=599 => bail!(Stop::Busy),
                code => bail!("Lichess answered {code} for {path}"),
            }
        }
    }
}

/// Reasons to end the whole download. Everything received so far is kept.
#[derive(Debug)]
enum Stop {
    /// As many games as the user wanted.
    Enough,
    Offline,
    Busy,
}

impl std::fmt::Display for Stop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Stop::Enough => "Got as many games as wanted.",
            Stop::Offline => "Could not reach Lichess. Saved games still work.",
            Stop::Busy => "Lichess is busy. Try again in a few minutes.",
        })
    }
}

impl std::error::Error for Stop {}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::{Path as UrlPath, Query, State};
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::IntoResponse;
    use axum::routing::get;
    use axum::Json;
    use serde_json::json;
    use std::collections::HashMap;

    #[test]
    fn names_decide_what_is_never_requested() {
        assert!(is_engine_event("TCEC Leagues Season 30 | League 2"));
        assert!(!is_engine_event("Succcess Open"));
        assert!(is_rating_capped("54th Rilton Cup | U1800"));
        assert!(is_rating_capped("III. MiniMasters FIDE U1800 - 2027"));
        assert!(!is_rating_capped("Marshall Monthly U2400"));
        assert!(!is_rating_capped("Finnish Youth Championship 2027, U20"));
    }

    #[test]
    fn games_are_cut_from_a_stream_at_any_byte() {
        let pgn = "[Event \"A\"]\n[GameURL \"https://x/r/AAAA\"]\n\n1. e4 *\n\n\n[Event \"B\"]\n[White \"Ž\"]\n\n1. d4 *\n";
        for cut in 1..pgn.len() {
            let mut buf = pgn.as_bytes()[..cut].to_vec();
            let mut games = drain_games(&mut buf, false);
            buf.extend_from_slice(&pgn.as_bytes()[cut..]);
            games.extend(drain_games(&mut buf, true));
            assert_eq!(games.len(), 2, "cut at {cut}");
            assert_eq!(game_key(&games[0]), Some("AAAA"));
            assert!(games[1].contains("Ž") && games[1].contains("d4"));
        }
    }

    /// Requested paths, and whether the round in progress has moved on.
    #[derive(Default)]
    struct Fake {
        log: Mutex<Vec<String>>,
        later: AtomicBool,
    }

    fn game(round: &str, key: &str, elo: u16, body: &str) -> String {
        format!("[Event \"x\"]\n[Date \"2026.01.01\"]\n[White \"White, {key}\"]\n[Black \"Black, B\"]\n[Result \"{}\"]\n[WhiteElo \"{elo}\"]\n[GameURL \"https://lichess.org/broadcast/t/r/{round}/{key}\"]\n\n{body}\n\n\n", body.rsplit(' ').next().unwrap())
    }

    async fn fake_lichess(fake: Arc<Fake>) -> String {
        // Fixed, so a round does not seem to change between two updates.
        let start = Utc::now().timestamp();
        let ms = move |hours: i64| (start + hours * 3600) * 1000;
        let done = move |id: &str| json!({"id": id, "finished": true, "startsAt": ms(-30), "finishedAt": ms(-26)});
        let old = move |id: &str| json!({"id": id, "finished": true, "startsAt": ms(-100), "finishedAt": ms(-96)});
        let playing = move || json!({"id": "roundTwo", "ongoing": true, "startsAt": ms(-1)});
        let top = move |State(f): State<Arc<Fake>>, Query(_): Query<HashMap<String, String>>| async move {
            f.log.lock().unwrap().push("top".into());
            Json(json!({
                "active": [
                    {"tour": {"id": "engines0", "name": "TCEC Season 30", "tier": 3}, "round": playing()},
                    {"tour": {"id": "openAAAA", "name": "Open A", "tier": 4}, "round": playing(), "group": "Open"},
                ],
                "past": {"currentPageResults": [
                    {"tour": {"id": "weakclub", "name": "Club", "tier": 3}, "round": done("weakrnd1")},
                ], "nextPage": null},
            }))
        };
        let tour = move |State(f): State<Arc<Fake>>, UrlPath(id): UrlPath<String>| async move {
            f.log.lock().unwrap().push(id.clone());
            let rounds = match id.as_str() {
                "openAAAA" => json!([old("roundOld"), done("roundOne"), playing(), {"id": "roundTre", "startsAt": ms(20)}]),
                "weakclub" => json!([done("weakrnd1"), done("weakrnd2")]),
                _ => json!([done("sideRnd1")]),
            };
            Json(json!({
                "tour": {"id": id, "name": format!("Tour {id}"), "tier": if id == "weakclub" { 3 } else { 4 }},
                "rounds": rounds,
                "group": if id == "weakclub" { json!(null) } else { json!({"tours": [{"id": "openAAAA"}, {"id": "openBBBB"}]}) },
            }))
        };
        let round = |State(f): State<Arc<Fake>>, UrlPath(id): UrlPath<String>| async move {
            f.log.lock().unwrap().push(format!("who {id}"));
            let rating = if id.starts_with("weak") { 1900 } else { 2500 };
            Json(json!({"games": [{"id": "g1", "players": [{"rating": rating}, {}]}, {"id": "g2", "players": [{"rating": 1500}]}]}))
        };
        let pgn = |State(f): State<Arc<Fake>>, UrlPath(id): UrlPath<String>, h: HeaderMap| async move {
            let id = id.trim_end_matches(".pgn").to_string();
            let later = f.later.load(Ordering::SeqCst) && id == "roundTwo";
            let stamp = if later { "v2" } else { "v1" };
            let same = h.get("if-modified-since").is_some_and(|v| v == stamp);
            f.log.lock().unwrap().push(format!("{} {id}", if same { "same" } else { "pgn" }));
            if same {
                return StatusCode::NOT_MODIFIED.into_response();
            }
            let body = match (id.as_str(), later) {
                ("roundTwo", false) => "1. e4 e5 *",
                ("roundTwo", true) => "1. e4 e5 2. Nf3 1-0",
                _ => "1. d4 d5 1/2-1/2",
            };
            let text = game(&id, &format!("{id}1"), 2500, body) + &game(&id, &format!("{id}2"), 1500, body);
            ([("last-modified", stamp)], text).into_response()
        };
        let app = axum::Router::new()
            .route("/api/broadcast/top", get(top))
            .route("/api/broadcast/{id}", get(tour))
            .route("/broadcast/{id}/players", get(|| async { Json(json!([{"played": 5}, {"played": 4}, {}])) }))
            .route("/api/broadcast/-/-/{id}", get(round))
            .route("/api/broadcast/round/{id}", get(pgn))
            .with_state(fake);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}")
    }

    async fn update(hub: &Arc<LiveHub>) -> LiveStatus {
        update_with(hub, Wanted::default()).await
    }

    async fn update_with(hub: &Arc<LiveHub>, wanted: Wanted) -> LiveStatus {
        hub.start(None, wanted.clone());
        hub.start(None, wanted); // A second press while running does nothing.
        while hub.status().progress.running {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        hub.status()
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("talon_live_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[tokio::test]
    async fn second_download_asks_only_for_what_can_have_changed() {
        let dir = temp("sync");
        let fake = Arc::new(Fake::default());
        let base = fake_lichess(fake.clone()).await;
        let hub = Arc::new(LiveHub::with_base(&dir, &base));

        let first = update(&hub).await;
        assert_eq!(first.progress.error, None);
        // Four rounds with one strong player each. Engine and club games are left out.
        assert_eq!((first.games, first.progress.added), (4, 4));
        assert!(first.last_updated.is_some());
        let log = std::mem::take(&mut *fake.log.lock().unwrap());
        // The newest games of every event come before older rounds.
        assert_eq!(log.iter().rfind(|l| l.starts_with("pgn")).unwrap(), "pgn roundOld");
        assert!(!log.iter().any(|l| l.contains("engines0") || l.contains("pgn weak")));
        assert!(!log.contains(&"who weakrnd2".to_string()) || !log.contains(&"who weakrnd1".to_string()));

        // From the saved file, as after a restart.
        let hub = Arc::new(LiveHub::with_base(&dir, &base));
        assert_eq!(hub.status().games, 4);
        let second = update(&hub).await;
        assert_eq!((second.games, second.progress.added, second.progress.updated), (4, 0, 0));
        assert_eq!(*fake.log.lock().unwrap(), ["top", "openAAAA", "same roundTwo"]);

        fake.log.lock().unwrap().clear();
        fake.later.store(true, Ordering::SeqCst);
        let third = update(&hub).await;
        assert_eq!((third.games, third.progress.added, third.progress.updated), (4, 0, 1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_number_or_one_event_can_be_chosen_and_the_rest_comes_later() {
        let dir = temp("wanted");
        let fake = Arc::new(Fake::default());
        let hub = Arc::new(LiveHub::with_base(&dir, &fake_lichess(fake.clone()).await));
        let choices = hub.choices().await.unwrap();
        hub.choices().await.unwrap();
        assert_eq!(*fake.log.lock().unwrap(), ["top"]);
        assert_eq!(choices.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["Open", "Club"]);

        let two = update_with(&hub, Wanted { max_games: Some(2), event: None }).await;
        assert_eq!((two.games, two.progress.added, two.progress.error), (2, 2, None));
        assert_eq!(two.progress.events.iter().map(|e| e.added).sum::<usize>(), 2);
        // Not everything, so the next download may not count as "since the last one".
        assert_eq!(two.last_updated, None);

        // A chosen event comes whole, also the players below the limit.
        let club = Wanted { max_games: None, event: Some("weakclub".into()) };
        assert_eq!(hub.estimate("weakclub").await.unwrap().games, 4);
        let whole = update_with(&hub, club.clone()).await.progress;
        assert_eq!((whole.added, whole.received, whole.expected), (4, 4, 4));
        assert!(whole.fraction > 0.9);
        assert_eq!(hub.estimate("weakclub").await.unwrap().games, 0, "saved games counted again");
        assert_eq!(update_with(&hub, club).await.progress.added, 0);
        let gone = Wanted { event: Some("gone".into()), ..Default::default() };
        assert!(update_with(&hub, gone).await.progress.error.unwrap().contains("no longer lists"));

        let rest = update(&hub).await;
        assert_eq!((rest.games, rest.progress.added), (8, 2));
        assert!(rest.last_updated.is_some());
        // The number of games is known without opening the store.
        assert_eq!(LiveHub::with_base(&dir, "").saved_games(), 8);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn stopping_or_closing_ends_a_download_and_keeps_its_games() {
        let dir = temp("stop");
        let hub = Arc::new(LiveHub::with_base(&dir, &fake_lichess(Arc::new(Fake::default())).await));
        let start = Instant::now();
        hub.start(None, Wanted::default());
        while hub.status().games == 0 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        hub.close().await;
        assert!(!hub.status().progress.running && start.elapsed() < Duration::from_secs(3));
        let kept = hub.status().games;
        assert!((1..4).contains(&kept));
        hub.start(None, Wanted::default());
        assert!(!hub.status().progress.running, "started while closing");

        let hub = Arc::new(LiveHub::with_base(&dir, &fake_lichess(Arc::new(Fake::default())).await));
        assert_eq!(hub.saved_games(), kept);
        hub.stop();
        assert_eq!(update(&hub).await.games, 4);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn offline_keeps_saved_games_and_says_so() {
        let dir = temp("offline");
        let base = fake_lichess(Arc::new(Fake::default())).await;
        let hub = Arc::new(LiveHub::with_base(&dir, &base));
        let before = update(&hub).await;
        // Nothing listens on port 1.
        let hub = Arc::new(LiveHub::with_base(&dir, "http://127.0.0.1:1"));
        let after = update(&hub).await;
        assert_eq!(after.games, before.games);
        assert_eq!(after.last_updated, before.last_updated);
        assert!(after.progress.error.unwrap().contains("Could not reach Lichess"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
