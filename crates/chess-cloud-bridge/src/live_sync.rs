//! Downloads the latest games from Lichess's official broadcasts into the live store.
//!
//! Runs only when asked. Lichess allows one request at a time and sends a round it has not
//! cached at about ten games a second, so the work is in asking for as little as possible:
//! events without strong players are skipped, finished rounds are never requested again,
//! rounds still being played are requested "only if changed", and a download stops once the
//! last wanted game has arrived. Games become searchable as they come in.

use anyhow::{anyhow, bail, Result};
use chess_cloud_db::live::{
    reference_covers_until, write_atomically, EventInfo, LiveDb, RoundState, Upsert,
};
use chess_cloud_db::DbReader;
use chrono::{DateTime, Datelike, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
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
/// Lichess counts a round as still downloading for about a tenth of a second per game, even
/// when it arrived at once, and refuses a third at that point. Asking slower avoids the
/// minute's wait that follows.
const PER_GAME: Duration = Duration::from_millis(110);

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
}

#[derive(Debug, Serialize)]
pub struct LiveStatus {
    #[serde(flatten)]
    pub progress: Progress,
    pub games: usize,
    pub last_updated: Option<i64>,
}

pub struct LiveHub {
    path: PathBuf,
    base: String,
    /// Read from disk on first use, so it costs nothing at startup.
    db: RwLock<Option<LiveDb>>,
    running: AtomicBool,
    progress: Mutex<Progress>,
}

pub struct LiveGuard<'a>(RwLockReadGuard<'a, Option<LiveDb>>);

impl std::ops::Deref for LiveGuard<'_> {
    type Target = LiveDb;
    fn deref(&self) -> &LiveDb {
        self.0.as_ref().expect("loaded before the guard is made")
    }
}

impl LiveHub {
    pub fn new(data_dir: &Path) -> Self {
        Self::with_base(data_dir, LICHESS)
    }

    fn with_base(data_dir: &Path, base: &str) -> Self {
        Self {
            path: data_dir.join("live").join("latest-games.bin"),
            base: base.to_string(),
            db: RwLock::new(None),
            running: AtomicBool::new(false),
            progress: Mutex::new(Progress::default()),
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
    pub fn start(self: &Arc<Self>, reference: Option<Arc<DbReader>>) {
        if self.running.swap(true, Ordering::SeqCst) {
            return;
        }
        self.note(|p| {
            *p = Progress {
                running: true,
                ..Default::default()
            }
        });
        let hub = Arc::clone(self);
        tokio::spawn(async move {
            let started = Instant::now();
            // Its own task, so even a panic ends in a finished state instead of a stuck button.
            let job = tokio::spawn(Sync::run(Arc::clone(&hub), reference));
            let error = match job.await {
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

fn is_engine_event(name: &str) -> bool {
    let name = name.to_lowercase();
    ["tcec", "ccrl", "cegt", "computer chess", "engine"]
        .iter()
        .any(|m| name.contains(m))
        || name.split(|c: char| !c.is_alphanumeric()).any(|w| w == "ccc")
}

/// A section open only to players below the rating limit, such as "U1800" or "FIDE U2200".
fn is_rating_capped(name: &str) -> bool {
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
}

impl Sync {
    async fn run(hub: Arc<LiveHub>, reference: Option<Arc<DbReader>>) -> Result<()> {
        let client = reqwest::Client::builder()
            .user_agent("chess-database-client")
            .connect_timeout(Duration::from_secs(8))
            .read_timeout(Duration::from_secs(30))
            .build()?;
        let now = Utc::now().timestamp();
        let mut sync = Self {
            hub,
            client,
            started: Instant::now(),
            last_save: Instant::now(),
            now,
            since: now - FIRST_DAYS * DAY,
            pauses: 0,
            next_round_at: Instant::now(),
        };
        // Goes first: it doubles as the connection check.
        let mut entries = Vec::new();
        let top: Top = sync.get_json("/api/broadcast/top?page=1").await?;

        if let Some(reference) = reference.clone() {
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
            if page.next_page.is_none() || oldest < page_back_to || number >= MAX_PAGES {
                break;
            }
            number += 1;
            let next: Top = sync
                .get_json(&format!("/api/broadcast/top?page={number}"))
                .await?;
            page = next.past;
        }

        entries.retain(|e| {
            !is_engine_event(&e.tour.name)
                && (e.round.begun(now) || e.round_to_link.as_ref().is_some_and(|r| r.begun(now)))
        });
        // The strongest events first, then the most recent.
        entries.sort_by_key(|e| {
            let latest = e.round.finished_at.or(e.round.starts_at).unwrap_or(0);
            std::cmp::Reverse((e.tour.tier, latest))
        });
        sync.hub.note(|p| p.events_total = entries.len());

        let mut failed = None;
        let mut left: Vec<&Entry> = entries.iter().collect();
        'download: for newest_only in [true, false] {
            for entry in std::mem::take(&mut left) {
                match sync.event(entry, newest_only).await {
                    Ok(true) => sync.hub.note(|p| p.events_done += 1),
                    Ok(false) => left.push(entry),
                    // One broken event must not cost the others. A lost connection ends the run.
                    Err(err) => {
                        let offline = err.downcast_ref::<Stop>().is_some();
                        warn!(event = %entry.tour.name, error = %err, "Event skipped");
                        failed = Some(err);
                        if offline {
                            break 'download;
                        }
                        sync.hub.note(|p| p.events_done += 1);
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
                if !stopped {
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
        let top = tour.tier.max(tier) >= TOP_TIER;
        let mut skip = is_engine_event(&tour.name) || (!top && is_rating_capped(&tour.name));
        let mut wanted: Vec<&Round> = {
            let db = self.hub.read();
            detail
                .rounds
                .iter()
                .filter(|r| r.begun(self.now) && r.starts().is_some_and(|s| s >= self.since))
                .filter(|r| !db.state.rounds.get(&r.id).is_some_and(|s| s.done))
                .collect()
        };
        wanted.sort_by_key(|r| std::cmp::Reverse(r.starts()));
        let mut older_left = false;
        for (n, round) in wanted.into_iter().enumerate() {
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
        let since = self
            .hub
            .read()
            .state
            .rounds
            .get(&round.id)
            .map(|r| r.last_modified.clone())
            .filter(|s| !s.is_empty());
        let path = format!("/api/broadcast/round/{}.pgn", round.id);
        tokio::time::sleep_until(self.next_round_at.into()).await;
        let asked = Instant::now();
        let mut received = 0;
        let Some(mut resp) = self.get(&path, since.as_deref()).await? else {
            self.hub.note(|p| p.unchanged_rounds += 1);
            self.finish_round(round, since.unwrap_or_default());
            return Ok(());
        };
        let modified = resp
            .headers()
            .get("last-modified")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let mut buf: Vec<u8> = Vec::new();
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
            if !games.is_empty() {
                let (added, updated) = self.hub.edit(|db| {
                    games.iter().fold((0, 0), |(a, u), pgn| match db.upsert_pgn(pgn, info) {
                        Upsert::Added => (a + 1, u),
                        Upsert::Updated => (a, u + 1),
                        _ => (a, u),
                    })
                });
                self.hub.note(|p| {
                    p.added += added;
                    p.updated += updated;
                });
            }
            let enough = last_wanted.is_some()
                && games.iter().any(|g| game_key(g) == last_wanted);
            if at_end || enough {
                break;
            }
        }
        // A download that was cut short may still count in full.
        self.next_round_at = asked + PER_GAME * received.max(boards) as u32;
        self.finish_round(round, modified);
        Ok(())
    }

    fn finish_round(&self, round: &Round, last_modified: String) {
        let state = RoundState {
            last_modified,
            done: round.over(self.now),
            seen: self.now,
        };
        self.hub.edit(|db| db.state.rounds.insert(round.id.clone(), state));
    }

    async fn get_json<T: serde::de::DeserializeOwned>(&mut self, path: &str) -> Result<T> {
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
            let mut req = self.client.get(format!("{}{path}", self.hub.base));
            if let Some(since) = modified_since {
                req = req.header("If-Modified-Since", since);
            }
            self.hub.note(|p| {
                p.requests += 1;
                p.elapsed_ms = self.started.elapsed().as_millis() as u64;
            });
            let resp = req.send().await.map_err(|_| anyhow!(Stop::Offline))?;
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
    Offline,
    Busy,
}

impl std::fmt::Display for Stop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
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
            .route("/api/broadcast/-/-/{id}", get(round))
            .route("/api/broadcast/round/{id}", get(pgn))
            .with_state(fake);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}")
    }

    async fn update(hub: &Arc<LiveHub>) -> LiveStatus {
        hub.start(None);
        hub.start(None); // A second press while running does nothing.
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
