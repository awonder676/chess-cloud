//! Adds the weekly games of The Week in Chess, one issue at a time, to the reference database or
//! to a TWIC database of its own. Only ever starts when the user asks.
use crate::kept_dbs;
use crate::live_sync::LiveHub;
use anyhow::{anyhow, bail, Context, Result};
use chess_cloud_db::{twic, DbMeta, DbReader};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

type Reference = Arc<RwLock<Option<Arc<DbReader>>>>;

const SITE: &str = "https://theweekinchess.com";
/// The oldest issue that has games to download.
const FIRST_ISSUE: u32 = 920;
/// Far more than an update writes. It keeps a nearly full disk usable.
const FREE_SPACE: u64 = 2 << 30;
/// New databases hold as many opening moves as the ones made from ChessBase files.
const MAX_PLY: usize = 40;

/// Where new issues go.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Target {
    Reference,
    Separate,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Wanted {
    /// Only the newest so many of the missing issues.
    pub weeks: Option<usize>,
    /// The answer when `Status::target` is empty.
    pub target: Option<Target>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Week {
    pub issue: u32,
    pub games: u64,
    pub duplicates: u64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Progress {
    pub total: usize,
    pub weeks: Vec<Week>,
    pub error: Option<String>,
    /// How much is done, from 0 to 1.
    pub fraction: f32,
    /// Where the added games are: the database's key (0 is the reference) and their ids.
    pub key: u32,
    pub first: u32,
    pub count: u32,
}

#[derive(Debug, Serialize)]
pub struct Status {
    pub running: bool,
    /// Empty when the user has to choose, because no database has any issue yet.
    pub target: Option<Target>,
    /// There is a reference of the user's own that issues could go into.
    pub can_use_reference: bool,
    pub newest_here: Option<u32>,
    /// Newest issue on the site. Empty when it could not be asked.
    pub newest: Option<u32>,
    /// How many issues are missing up to the newest. Zero when nothing was added yet.
    pub missing: usize,
    /// The first update changes how the database is stored.
    pub first_update: bool,
    #[serde(flatten)]
    pub progress: Progress,
}

pub struct TwicHub {
    site: String,
    data_dir: PathBuf,
    running: AtomicBool,
    closing: AtomicBool,
    cancel: Arc<AtomicBool>,
    stop: Notify,
    progress: Mutex<Progress>,
    newest: Mutex<Option<(Instant, u32)>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Issues between the first one here and the newest that are not here.
fn missing(have: &[u32], newest: u32) -> Vec<u32> {
    let have: BTreeSet<u32> = have.iter().copied().collect();
    match have.first() {
        Some(&first) => (first..=newest).filter(|i| !have.contains(i)).collect(),
        None => Vec::new(),
    }
}

fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .user_agent("chess-database-client")
        .connect_timeout(Duration::from_secs(8))
        .read_timeout(Duration::from_secs(30))
        .build()?)
}

#[cfg(windows)]
fn free_space(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    let path: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0u64;
    // Safety: `path` ends with a zero and `free` outlives the call.
    let ok = unsafe {
        windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
            path.as_ptr(),
            &mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(free)
}

#[cfg(not(windows))]
fn free_space(_: &Path) -> Option<u64> {
    None
}

impl TwicHub {
    pub fn new(data_dir: &Path) -> Self {
        Self::with_site(data_dir, SITE)
    }

    fn with_site(data_dir: &Path, site: &str) -> Self {
        Self {
            site: site.to_string(),
            data_dir: data_dir.to_path_buf(),
            running: AtomicBool::new(false),
            closing: AtomicBool::new(false),
            cancel: Arc::default(),
            stop: Notify::new(),
            progress: Mutex::default(),
            newest: Mutex::default(),
        }
    }

    fn separate_dir(&self) -> PathBuf {
        self.data_dir.join(kept_dbs::TWIC)
    }

    /// The database that gets new issues, and its details. `own` is the reference unless it is
    /// the sample.
    fn target(&self, own: Option<&DbReader>) -> (Option<Target>, Option<DbMeta>) {
        // From disk: the open reader does not see what was added after it was opened.
        let meta = |dir: &Path| DbMeta::load(dir).ok().filter(|m| !m.twic_issues.is_empty());
        if let Some(meta) = own.and_then(|db| meta(&db.dir)) {
            return (Some(Target::Reference), Some(meta));
        }
        match meta(&self.separate_dir()) {
            Some(meta) => (Some(Target::Separate), Some(meta)),
            None => (None, None),
        }
    }

    pub fn status(&self, own: Option<&DbReader>) -> Status {
        let (target, meta) = self.target(own);
        let newest = lock(&self.newest).map(|n| n.1);
        let have = meta.as_ref().map_or(&[][..], |m| &m.twic_issues);
        Status {
            running: self.running.load(Ordering::SeqCst),
            target,
            can_use_reference: own.is_some(),
            newest_here: have.iter().max().copied(),
            newest,
            missing: newest.map_or(0, |n| missing(have, n).len()),
            first_update: target != Some(Target::Separate)
                && own.is_some_and(|db| DbMeta::load(&db.dir).is_ok_and(|m| m.parts.is_none())),
            progress: lock(&self.progress).clone(),
        }
    }

    /// Asks the site for its newest issue, at most every ten minutes.
    pub async fn check(&self) -> Result<u32> {
        if let Some((at, issue)) = *lock(&self.newest) {
            if at.elapsed() < Duration::from_secs(600) {
                return Ok(issue);
            }
        }
        const OFFLINE: &str = "Could not reach The Week in Chess. Your saved games still work.";
        let page = client()?.get(format!("{}/twic", self.site)).send().await.context(OFFLINE)?;
        let page = page.error_for_status().context(OFFLINE)?.text().await.context(OFFLINE)?;
        let issue = twic::newest_issue(&page)
            .ok_or_else(|| anyhow!("The Week in Chess has changed its page, so Talon cannot find the newest issue."))?;
        *lock(&self.newest) = Some((Instant::now(), issue));
        Ok(issue)
    }

    pub fn start(self: &Arc<Self>, slot: Reference, own: Option<Arc<DbReader>>, live: Arc<LiveHub>, wanted: Wanted) {
        if self.closing.load(Ordering::SeqCst) || self.running.swap(true, Ordering::SeqCst) {
            return;
        }
        self.cancel.store(false, Ordering::SeqCst);
        *lock(&self.progress) = Progress::default();
        let hub = Arc::clone(self);
        tokio::spawn(async move {
            let job = tokio::spawn(Arc::clone(&hub).run(slot, own, live, wanted));
            let result = job.await.unwrap_or_else(|_| Err(anyhow!("The update stopped unexpectedly. Try again.")));
            if let Err(err) = result {
                if !hub.cancel.load(Ordering::SeqCst) {
                    tracing::warn!(error = %err, "TWIC update ended early");
                    lock(&hub.progress).error = Some(err.to_string());
                }
            }
            hub.running.store(false, Ordering::SeqCst);
        });
    }

    pub fn stop(&self) {
        if self.running.load(Ordering::SeqCst) {
            self.cancel.store(true, Ordering::SeqCst);
            self.stop.notify_waiters();
        }
    }

    /// For closing Talon. An issue that is half added does not count, so nothing is left broken
    /// even if this takes too long.
    pub async fn close(&self) {
        self.closing.store(true, Ordering::SeqCst);
        self.stop();
        let limit = Instant::now() + Duration::from_secs(3);
        while self.running.load(Ordering::SeqCst) && Instant::now() < limit {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    async fn run(self: Arc<Self>, slot: Reference, own: Option<Arc<DbReader>>, live: Arc<LiveHub>, wanted: Wanted) -> Result<()> {
        let newest = self.check().await?;
        let (known, meta) = self.target(own.as_deref());
        let target = known.or(wanted.target).ok_or_else(|| anyhow!("Choose where the games should go."))?;
        let dir = match (target, &own) {
            (Target::Reference, Some(db)) => db.dir.clone(),
            (Target::Reference, None) => bail!("There is no reference database to add to."),
            (Target::Separate, _) => self.separate_dir(),
        };
        drop(own);
        let mut issues = match &meta {
            Some(meta) => missing(&meta.twic_issues, newest),
            None => (FIRST_ISSUE..=newest).collect(),
        };
        // Without an answer a new database gets the last four weeks.
        let most = wanted.weeks.or(meta.is_none().then_some(4)).unwrap_or(usize::MAX);
        issues.drain(..issues.len().saturating_sub(most));
        if free_space(&self.data_dir_or(&dir)).is_some_and(|free| free < FREE_SPACE) {
            bail!("Adding games needs 2 GB of free disk space. Free some and try again.");
        }
        let first = DbMeta::load(&dir).map_or(0, |m| m.total_games as u32);
        {
            let mut p = lock(&self.progress);
            p.total = issues.len();
            p.first = first;
            p.key = if target == Target::Reference { 0 } else { kept_dbs::key_of(&dir) };
        }
        let client = client()?;
        let mut added = false;
        let mut result = Ok(());
        for (n, issue) in issues.into_iter().enumerate() {
            if n > 0 {
                // A small site, so there is no hurry between files.
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            if self.cancel.load(Ordering::SeqCst) {
                break;
            }
            match self.issue(&client, issue, &dir).await {
                Ok(week) => {
                    added = true;
                    let mut p = lock(&self.progress);
                    p.count += week.games as u32;
                    p.weeks.push(week);
                    drop(p);
                    self.advance(0.0);
                }
                Err(err) => {
                    result = Err(err);
                    break;
                }
            }
        }
        if added {
            let show = move || -> Result<()> {
                let reader = Arc::new(DbReader::open(&dir)?);
                if target == Target::Separate {
                    // The new folder has a key only now that it exists.
                    lock(&self.progress).key = kept_dbs::key_of(&dir);
                    return Ok(());
                }
                {
                    let mut slot = slot.write().unwrap_or_else(|e| e.into_inner());
                    // Someone may have chosen another reference meanwhile.
                    if slot.as_ref().is_some_and(|db| db.dir == dir) {
                        *slot = Some(Arc::clone(&reader));
                    }
                }
                live.sync_with_reference(&reader);
                Ok(())
            };
            tokio::task::spawn_blocking(show).await??;
        }
        result
    }

    /// The nearest folder that exists, for asking how much space there is.
    fn data_dir_or(&self, dir: &Path) -> PathBuf {
        if dir.is_dir() { dir.to_path_buf() } else { self.data_dir.clone() }
    }

    /// `part` is how far the current issue is.
    fn advance(&self, part: f32) {
        let mut p = lock(&self.progress);
        p.fraction = (p.weeks.len() as f32 + part) / p.total.max(1) as f32;
    }

    async fn issue(&self, client: &reqwest::Client, issue: u32, dir: &Path) -> Result<Week> {
        let url = format!("{}/zips/twic{issue}g.zip", self.site);
        let pgn = tokio::select! {
            pgn = twic::download(client, &url, |part| self.advance(part * 0.7)) => pgn.with_context(|| format!("TWIC {issue} could not be downloaded. Try again to get the rest."))?,
            _ = self.stop.notified() => bail!("cancelled"),
        };
        let (dir, cancel) = (dir.to_path_buf(), Arc::clone(&self.cancel));
        let stats = tokio::task::spawn_blocking(move || {
            twic::import_issue(&pgn, &dir, MAX_PLY, issue, Some(&cancel))
        })
        .await??;
        Ok(Week { issue, games: stats.games_added, duplicates: stats.duplicates_skipped })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{extract::Path as UrlPath, http::StatusCode, response::IntoResponse, routing::get, Router};

    fn pgn(issue: u32) -> String {
        // Names count as the same when only their digits differ.
        let tag = (b'a' + (issue % 26) as u8) as char;
        let game = |n: u32, moves: &str| {
            format!("[Event \"Week {tag}\"]\n[Site \"T\"]\n[Date \"2026.12.0{}\"]\n[White \"W{tag}\"]\n[Black \"B{n}\"]\n[Result \"1-0\"]\n\n{moves} 1-0\n\n", n + 1)
        };
        game(1, "1. e4 e5 2. Nf3") + &game(2, "1. d4 d5 2. c4")
    }

    /// A ZIP with one stored file, the least that is valid.
    fn zip(text: &str) -> Vec<u8> {
        let (n, name) = ((text.len() as u32).to_le_bytes(), b"a.pgn");
        let mut out = b"PK\x03\x04\x14\0\0\0\0\0\0\0\0\0\0\0\0\0".to_vec();
        out.extend([n, n].concat());
        out.extend([5, 0, 0, 0]);
        out.extend(name);
        out.extend(text.as_bytes());
        let at = (out.len() as u32).to_le_bytes();
        out.extend(b"PK\x01\x02\x14\0\x14\0\0\0\0\0\0\0\0\0\0\0\0\0");
        out.extend([n, n].concat());
        out.extend([5, 0]);
        out.extend([0; 16]);
        out.extend(name);
        out.extend(b"PK\x05\x06\0\0\0\0\x01\0\x01\0");
        out.extend(51u32.to_le_bytes());
        out.extend(at);
        out.extend([0, 0]);
        out
    }

    async fn fake_site() -> String {
        let page = || async { "<a href=/zips/twic1002g.zip>x</a> <a href=/zips/twic1003g.zip>x</a>" };
        let file = |UrlPath(name): UrlPath<String>| async move {
            let issue: u32 = name.trim_start_matches("twic").trim_end_matches("g.zip").parse().unwrap();
            if issue > 1003 { StatusCode::NOT_FOUND.into_response() } else { zip(&pgn(issue)).into_response() }
        };
        let app = Router::new().route("/twic", get(page)).route("/zips/{name}", get(file));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        address
    }

    async fn update(hub: &Arc<TwicHub>, slot: &Reference, live: &Arc<LiveHub>, wanted: Wanted) -> Status {
        let own = slot.read().unwrap().clone();
        hub.start(Arc::clone(slot), own.clone(), Arc::clone(live), wanted);
        drop(own);
        while hub.running.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        hub.status(slot.read().unwrap().as_deref())
    }

    #[tokio::test]
    async fn issues_go_where_the_user_wants_and_only_once() {
        let data = std::env::temp_dir().join(format!("talon-twic-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        let hub = Arc::new(TwicHub::with_site(&data, &fake_site().await));
        let live = Arc::new(LiveHub::new(&data));
        let slot: Reference = Arc::default();
        let last = |weeks| Wanted { weeks: Some(weeks), target: None };

        // Nothing is added before the user has chosen.
        let asked = update(&hub, &slot, &live, last(1)).await;
        assert!(asked.progress.error.unwrap().contains("Choose where") && asked.target.is_none());

        let first = Wanted { weeks: Some(1), target: Some(Target::Separate) };
        let own = update(&hub, &slot, &live, first).await;
        assert_eq!((own.target, own.newest_here, own.missing), (Some(Target::Separate), Some(1003), 0));
        assert_eq!((own.progress.first, own.progress.count, own.progress.error), (0, 2, None));
        let listed = kept_dbs::list(&data, None, &data.join("starter-db"));
        assert_eq!((listed[0].name.as_str(), listed[0].games, listed[0].key), ("TWIC", 2, own.progress.key));

        // A reference that has issues gets the missing ones, and is the one open afterwards.
        let dir = data.join("db");
        twic::import_issue(pgn(1001).as_bytes(), &dir, MAX_PLY, 1001, None).unwrap();
        *slot.write().unwrap() = Some(Arc::new(DbReader::open(&dir).unwrap()));
        let before = hub.status(slot.read().unwrap().as_deref());
        assert_eq!((before.target, before.missing), (Some(Target::Reference), 2));
        let done = update(&hub, &slot, &live, Wanted::default()).await;
        assert_eq!(done.progress.weeks.iter().map(|w| w.issue).collect::<Vec<_>>(), [1002, 1003]);
        assert_eq!((done.progress.key, done.progress.first, done.progress.count), (0, 2, 4));
        let open = slot.read().unwrap().clone().unwrap();
        assert_eq!(open.total_games(), 6);
        assert_eq!(open.games_added(2, 4, 10).games.iter().filter(|g| g.white == "Wo").count(), 2);
        assert!(update(&hub, &slot, &live, Wanted::default()).await.progress.weeks.is_empty());

        // Cancelled before the end: the issue does not count and the database still opens.
        let stop = AtomicBool::new(true);
        assert!(twic::import_issue(pgn(1004).as_bytes(), &dir, MAX_PLY, 1004, Some(&stop)).is_err());
        assert_eq!(DbReader::open(&dir).unwrap().total_games(), 6);
        drop(open);
        *slot.write().unwrap() = None;
        let _ = std::fs::remove_dir_all(&data);
    }
}
