//! Reopens the SSH tunnel to a cloud box when it drops after it had worked.
//!
//! It only ever touches the `ssh` process. Every disconnect or new connection changes the
//! tunnel's generation, which ends the watcher of the old one for good.
use crate::box_guard::Order;
use crate::host_keys::{self, Trust};
use crate::vast::{self, ManagedMode, TunnelState};
use chess_cloud_core::VastInstance;
use serde::Serialize;
use std::future::Future;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use tokio::time::sleep;
use tracing::{info, warn};

/// What the page shows while the connection is down. None when there is nothing to say.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LinkNotice {
    /// False once Talon has given up, so the person has to connect again.
    pub retrying: bool,
    /// The rental no longer exists, which is nothing to repair.
    pub ended: bool,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoxState {
    Running,
    NotReady,
    Stopped,
    Gone,
    /// The provider did not answer. This says nothing about the box.
    Unknown,
}

#[derive(Debug, Clone, Copy)]
pub struct WatchConfig {
    pub poll: Duration,
    pub first_wait: Duration,
    pub max_wait: Duration,
    /// How long a new `ssh` may take until the box answers through it.
    pub open_limit: Duration,
    /// A connection that lasted this long starts again with the shortest wait.
    pub settled: Duration,
    /// Failed tries before the provider is asked about the box.
    pub lookup_after: u32,
    pub lookup_gap: Duration,
    pub max_tries: u32,
    /// Between questions to the provider after that.
    pub ask_later: Duration,
}

impl Default for WatchConfig {
    fn default() -> Self {
        Self {
            poll: Duration::from_millis(500),
            first_wait: Duration::from_secs(1),
            max_wait: Duration::from_secs(15),
            open_limit: Duration::from_secs(20),
            settled: Duration::from_secs(30),
            lookup_after: 3,
            lookup_gap: Duration::from_secs(15),
            max_tries: 40, // At least ten minutes.
            ask_later: Duration::from_secs(60),
        }
    }
}

impl WatchConfig {
    fn wait_before(&self, failed_tries: u32) -> Duration {
        self.first_wait.saturating_mul(1 << failed_tries.min(10)).min(self.max_wait)
    }
}

/// Reads the state of one box out of the account's list.
pub fn box_state(instances: &[VastInstance], id: u64) -> BoxState {
    let Some(inst) = instances.iter().find(|i| i.id == id) else {
        return BoxState::Gone;
    };
    if inst.intended_status.as_deref() == Some("stopped") {
        return BoxState::Stopped;
    }
    match inst.actual_status.as_deref() {
        Some("running") => BoxState::Running,
        _ => BoxState::NotReady,
    }
}

/// Watches the tunnel that was just opened, until it is closed on purpose or replaced.
/// `now` is the locked state, so this can only be about that one connection.
pub fn start(now: &TunnelState, tunnel: Arc<Mutex<TunnelState>>, api_key: Option<String>) {
    let (generation, id, port) = (now.generation, now.instance_id, now.local_port);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .no_proxy()
        .build()
        .unwrap_or_default();
    let answers = move || {
        let request = client.get(format!("http://127.0.0.1:{port}/health"));
        async move { request.send().await.is_ok_and(|r| r.status().is_success()) }
    };
    let look_up = move || {
        let api_key = api_key.clone();
        async move {
            let (Some(key), Some(id)) = (api_key, id) else {
                return BoxState::Unknown;
            };
            match tokio::time::timeout(Duration::from_secs(8), vast::list_instances(&key)).await {
                Ok(Ok(list)) => match box_state(&list, id) {
                    BoxState::Gone if !vast::is_gone(vast::VAST_API_BASE, &key, id).await => BoxState::Unknown,
                    state => state,
                },
                _ => BoxState::Unknown,
            }
        }
    };
    tokio::spawn(watch(tunnel, generation, WatchConfig::default(), answers, look_up));
}

enum Tick {
    Closed,
    Busy,
    Up,
    Down,
}

/// Being stopped or destroyed, or due for it because the provider has not confirmed it yet.
fn is_ending(t: &TunnelState) -> bool {
    t.instance_id.is_some_and(|id| {
        t.in_flight_ops.contains(&id)
            || t.managed.get(&id).is_some_and(|r| {
                r.pending_destroy || r.pending_stop || r.mode == ManagedMode::StoppedSaved
            })
    })
}

/// The lock is held only to look, never while waiting.
async fn tick(tunnel: &Mutex<TunnelState>, generation: u64) -> Tick {
    let mut t = tunnel.lock().await;
    if t.generation != generation {
        Tick::Closed
    } else if is_ending(&t) {
        Tick::Busy
    } else if t.is_running() {
        Tick::Up
    } else {
        Tick::Down
    }
}

async fn set_notice(
    tunnel: &Mutex<TunnelState>,
    generation: u64,
    retrying: bool,
    message: impl Into<String>,
) {
    let mut t = tunnel.lock().await;
    if t.generation == generation {
        t.notice = Some(LinkNotice { retrying, ended: false, message: message.into() });
    }
}

async fn watch<A, AF, L, LF>(
    tunnel: Arc<Mutex<TunnelState>>,
    generation: u64,
    cfg: WatchConfig,
    answers: A,
    look_up: L,
) where
    A: Fn() -> AF,
    AF: Future<Output = bool>,
    L: Fn() -> LF,
    LF: Future<Output = BoxState>,
{
    // The page itself retries while a box boots, so this waits until the tunnel has worked.
    loop {
        match tick(&tunnel, generation).await {
            Tick::Closed | Tick::Down => return,
            Tick::Up if answers().await => break,
            _ => sleep(cfg.poll).await,
        }
    }

    {
        let t = tunnel.lock().await;
        if let (true, Some(dir), Some(id)) = (t.generation == generation, &t.keys_dir, t.instance_id) {
            Trust::confirm(dir, id);
        }
    }

    let mut up_since = Instant::now();
    let mut failed = 0u32;
    loop {
        match tick(&tunnel, generation).await {
            Tick::Closed => return,
            Tick::Busy | Tick::Up => {
                sleep(cfg.poll).await;
                continue;
            }
            Tick::Down => {}
        }
        if up_since.elapsed() >= cfg.settled {
            failed = 0;
        }
        warn!("Cloud tunnel dropped; reopening it");
        set_notice(&tunnel, generation, true, "Connection lost. Reconnecting…").await;
        if !reopen(&tunnel, generation, &cfg, &mut failed, &answers, &look_up).await {
            return;
        }
        up_since = Instant::now();
    }
}

/// True once the box answers again. False when the tunnel was closed or it is no use to go on.
async fn reopen<A, AF, L, LF>(
    tunnel: &Mutex<TunnelState>,
    generation: u64,
    cfg: &WatchConfig,
    failed: &mut u32,
    answers: &A,
    look_up: &L,
) -> bool
where
    A: Fn() -> AF,
    AF: Future<Output = bool>,
    L: Fn() -> LF,
    LF: Future<Output = BoxState>,
{
    let mut last_look: Option<Instant> = None;
    let dropped = Instant::now();
    loop {
        sleep(cfg.wait_before(*failed)).await;
        {
            let mut t = tunnel.lock().await;
            if t.generation != generation {
                return false;
            }
            if is_ending(&t) {
                continue;
            }
            // The last try may have reported this only after it had ended.
            if t.wrong_key.load(Ordering::SeqCst) {
                drop(t);
                give_up(tunnel, generation, host_keys::CHANGED).await;
                return false;
            }
            if let Err(err) = t.open_ssh().await {
                warn!(error = %err, "Could not start ssh again");
            }
        }
        *failed += 1;

        let opened = Instant::now();
        while opened.elapsed() < cfg.open_limit {
            match tick(tunnel, generation).await {
                Tick::Closed => return false,
                Tick::Down => break,
                Tick::Up if answers().await => {
                    let mut t = tunnel.lock().await;
                    if t.generation != generation {
                        return false;
                    }
                    t.notice = None;
                    if let Ok(mut e) = t.last_error.lock() {
                        *e = None;
                    }
                    info!(tries = *failed, "Cloud tunnel is back");
                    return true;
                }
                _ => sleep(cfg.poll).await,
            }
        }

        sleep(Duration::from_millis(50)).await; // Lets the last words of ssh arrive.
        if tunnel.lock().await.wrong_key.load(Ordering::SeqCst) {
            give_up(tunnel, generation, host_keys::CHANGED).await;
            return false;
        }
        if *failed >= cfg.max_tries {
            if silent_too_long(tunnel, dropped).await {
                give_up(tunnel, generation, PROBABLY_ENDED).await;
                find_out_later(tunnel, generation, cfg, look_up).await;
                return false;
            }
            let text = "Could not reconnect. Press Connect in My Instances to try again.";
            give_up(tunnel, generation, text).await;
            return false;
        }
        if *failed < cfg.lookup_after || last_look.is_some_and(|at| at.elapsed() < cfg.lookup_gap) {
            continue;
        }
        let state = look_up().await;
        last_look = Some(Instant::now());
        match state {
            BoxState::Gone => {
                has_ended(tunnel, generation).await;
                return false;
            }
            BoxState::Stopped => {
                has_stopped(tunnel, generation).await;
                return false;
            }
            BoxState::NotReady => {
                let text = "The box is offline on Vast.ai. Still trying…";
                set_notice(tunnel, generation, true, text).await;
            }
            BoxState::Running => {
                set_notice(tunnel, generation, true, "Connection lost. Reconnecting…").await;
            }
            BoxState::Unknown => {
                if silent_too_long(tunnel, dropped).await {
                    set_notice(tunnel, generation, true, PROBABLY_ENDED).await;
                }
            }
        }
    }
}

const PROBABLY_ENDED: &str =
    "No contact for too long, so the box has probably ended itself. Talon checks once Vast.ai can be reached.";

/// The box counts from the last signal, which came before the connection dropped.
async fn silent_too_long(tunnel: &Mutex<TunnelState>, dropped: Instant) -> bool {
    let t = tunnel.lock().await;
    let (guarded, signal) = (*t.guarded.lock().unwrap_or_else(|e| e.into_inner()), *t.signal.borrow());
    guarded == Some(true) && matches!(signal.order, Order::End(_)) && dropped.elapsed() >= signal.silence
}

async fn has_ended(tunnel: &Mutex<TunnelState>, generation: u64) {
    let text = "This box no longer exists on Vast.ai, so it costs nothing more.";
    let mut t = tunnel.lock().await;
    if let (true, Some(id), Some(dir)) = (t.generation == generation, t.instance_id, t.keys_dir.clone()) {
        t.close_ssh().await;
        t.confirm_gone(id, &dir);
        t.notice = Some(LinkNotice { retrying: false, ended: true, message: text.into() });
    }
}

async fn has_stopped(tunnel: &Mutex<TunnelState>, generation: u64) {
    give_up(tunnel, generation, "This box is stopped. Start it in My Instances.").await;
    let mut t = tunnel.lock().await;
    if let (true, Some(id), Some(dir)) = (t.generation == generation, t.instance_id, t.keys_dir.clone()) {
        t.stopped_itself(id, &dir);
    }
}

/// The internet was away for longer than the box waits. Only asks what became of it.
async fn find_out_later<L, LF>(tunnel: &Mutex<TunnelState>, generation: u64, cfg: &WatchConfig, look_up: &L)
where
    L: Fn() -> LF,
    LF: Future<Output = BoxState>,
{
    loop {
        sleep(cfg.ask_later).await;
        if tunnel.lock().await.generation != generation {
            return;
        }
        match look_up().await {
            BoxState::Unknown => continue,
            BoxState::Gone => has_ended(tunnel, generation).await,
            BoxState::Stopped => has_stopped(tunnel, generation).await,
            BoxState::Running | BoxState::NotReady => {
                let text = "The box is still on. Press Connect in My Instances.";
                give_up(tunnel, generation, text).await;
            }
        }
        return;
    }
}

async fn give_up(tunnel: &Mutex<TunnelState>, generation: u64, message: &str) {
    let mut t = tunnel.lock().await;
    if t.generation == generation {
        warn!(message, "Stopped reopening the cloud tunnel");
        t.close_ssh().await;
        t.notice = Some(LinkNotice { retrying: false, ended: false, message: message.into() });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
    use tokio::process::Command;

    /// Stands in for ssh and the box. No network, no windows.
    #[derive(Clone)]
    struct Fake {
        tunnel: Arc<Mutex<TunnelState>>,
        opened: Arc<AtomicU32>,
        looked: Arc<AtomicU32>,
        reachable: Arc<AtomicBool>,
        /// The box shows a key that ssh refuses.
        impostor: Arc<AtomicBool>,
        dir: PathBuf,
    }

    fn quick() -> WatchConfig {
        let ms = Duration::from_millis;
        WatchConfig {
            poll: ms(10),
            first_wait: ms(60),
            max_wait: ms(120),
            open_limit: ms(3000),
            settled: ms(0),
            lookup_after: 2,
            lookup_gap: ms(0),
            max_tries: 5,
            ask_later: ms(50),
        }
    }

    fn stand_in(stays: bool) -> Command {
        let (program, args): (&str, &[&str]) = match (cfg!(windows), stays) {
            (true, true) => ("ping", &["-n", "60", "127.0.0.1"]),
            (true, false) => ("cmd", &["/c", "exit 255"]),
            (false, true) => ("sleep", &["60"]),
            (false, false) => ("false", &[]),
        };
        let mut cmd = Command::new(program);
        cmd.args(args);
        cmd
    }

    fn new_folder() -> PathBuf {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let n = COUNT.fetch_add(1, SeqCst);
        let dir = std::env::temp_dir().join(format!("talon-watch-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn refuses_the_key() -> Command {
        let (shell, flag, sep) = if cfg!(windows) { ("cmd", "/c", "&") } else { ("sh", "-c", ";") };
        let script = ["echo @@@@@@@@", "echo REMOTE HOST IDENTIFICATION HAS CHANGED", "echo Host key verification failed.", "exit 255"]
            .join(&format!(">&2{sep}"));
        let mut cmd = Command::new(shell);
        cmd.args([flag, &script]);
        cmd
    }

    impl Fake {
        async fn connected() -> Self {
            let fake = Self {
                tunnel: Arc::new(Mutex::new(TunnelState::default())),
                opened: Arc::default(),
                looked: Arc::default(),
                reachable: Arc::new(AtomicBool::new(true)),
                impostor: Arc::default(),
                dir: new_folder(),
            };
            let (opened, reachable) = (fake.opened.clone(), fake.reachable.clone());
            let impostor = fake.impostor.clone();
            let mut t = fake.tunnel.lock().await;
            t.make_ssh = Arc::new(move |_, _, _, _| {
                opened.fetch_add(1, SeqCst);
                if impostor.load(SeqCst) {
                    return refuses_the_key();
                }
                stand_in(reachable.load(SeqCst))
            });
            t.connect("box".into(), 22, Some(7), 1, &fake.dir).await.unwrap();
            drop(t);
            fake
        }

        async fn watch(&self, cfg: WatchConfig, state: BoxState) -> tokio::task::JoinHandle<()> {
            let generation = self.tunnel.lock().await.generation;
            let (reachable, looked) = (self.reachable.clone(), self.looked.clone());
            let task = tokio::spawn(watch(
                self.tunnel.clone(),
                generation,
                cfg,
                move || std::future::ready(reachable.load(SeqCst)),
                move || {
                    looked.fetch_add(1, SeqCst);
                    std::future::ready(state)
                },
            ));
            sleep(Duration::from_millis(80)).await; // It has seen the tunnel work.
            task
        }

        async fn drop_link(&self) {
            let mut t = self.tunnel.lock().await;
            t.child.as_mut().unwrap().kill().await.unwrap();
        }

        async fn until(&self, what: impl Fn(&mut TunnelState) -> bool) {
            for _ in 0..800 {
                if what(&mut *self.tunnel.lock().await) {
                    return;
                }
                sleep(Duration::from_millis(10)).await;
            }
            panic!("did not happen in time");
        }

        fn count(&self) -> u32 {
            self.opened.load(SeqCst)
        }
    }

    async fn ends(task: tokio::task::JoinHandle<()>) {
        tokio::time::timeout(Duration::from_secs(8), task).await.expect("watcher ends").unwrap();
    }

    #[tokio::test]
    async fn reopens_the_same_connection_after_every_unexpected_exit() {
        let fake = Fake::connected().await;
        let _task = fake.watch(quick(), BoxState::Running).await;
        for n in 2..=3 {
            fake.drop_link().await;
            fake.until(|t| t.notice.as_ref().is_some_and(|n| n.retrying)).await;
            fake.until(|t| t.notice.is_none() && t.is_running()).await;
            assert_eq!(fake.count(), n);
        }
        let mut t = fake.tunnel.lock().await;
        assert_eq!((t.ssh_host.as_deref(), t.ssh_port, t.instance_id), (Some("box"), Some(22), Some(7)));
        t.disconnect().await;
    }

    #[tokio::test]
    async fn leaves_a_booting_box_to_the_page() {
        let fake = Fake::connected().await;
        fake.reachable.store(false, SeqCst);
        let task = fake.watch(quick(), BoxState::Running).await;
        fake.drop_link().await;
        ends(task).await;
        assert_eq!(fake.count(), 1);
        assert!(fake.tunnel.lock().await.notice.is_none());
    }

    #[tokio::test]
    async fn never_reopens_after_disconnect_even_while_waiting_to_retry() {
        for drop_first in [false, true] {
            let fake = Fake::connected().await;
            let task = fake.watch(quick(), BoxState::Running).await;
            if drop_first {
                fake.drop_link().await;
                fake.until(|t| t.notice.is_some()).await;
            }
            // Stop, destroy, timer expiry and closing Talon all end in this call.
            fake.tunnel.lock().await.disconnect().await;
            ends(task).await;
            let mut t = fake.tunnel.lock().await;
            assert!(!t.is_running() && t.notice.is_none());
            assert_eq!(fake.count(), 1);
        }
    }

    #[tokio::test]
    async fn waits_while_the_box_is_being_stopped_or_destroyed() {
        let fake = Fake::connected().await;
        let task = fake.watch(quick(), BoxState::Running).await;
        fake.tunnel.lock().await.in_flight_ops.insert(7);
        fake.drop_link().await;
        sleep(Duration::from_millis(300)).await;
        assert_eq!(fake.count(), 1);
        // The provider did not confirm it, so it will be tried again.
        {
            let mut t = fake.tunnel.lock().await;
            t.register_rented(7, None, &fake.dir);
            t.managed.get_mut(&7).unwrap().pending_destroy = true;
            t.in_flight_ops.remove(&7);
        }
        sleep(Duration::from_millis(300)).await;
        assert_eq!(fake.count(), 1);
        // The box is kept after all, so the connection is wanted.
        fake.tunnel.lock().await.managed.get_mut(&7).unwrap().pending_destroy = false;
        fake.until(|t| t.is_running()).await;
        assert_eq!(fake.count(), 2);
        fake.tunnel.lock().await.disconnect().await;
        ends(task).await;
    }

    #[tokio::test]
    async fn leaves_a_newer_connection_alone() {
        let fake = Fake::connected().await;
        let task = fake.watch(quick(), BoxState::Running).await;
        fake.drop_link().await;
        fake.until(|t| t.notice.is_some()).await;
        let pid = {
            let mut t = fake.tunnel.lock().await;
            t.connect("other".into(), 23, Some(8), 1, &fake.dir).await.unwrap();
            t.child.as_ref().unwrap().id()
        };
        ends(task).await;
        let mut t = fake.tunnel.lock().await;
        assert!(t.is_running() && t.notice.is_none());
        assert_eq!(t.child.as_ref().unwrap().id(), pid);
        assert_eq!(t.ssh_host.as_deref(), Some("other"));
        t.disconnect().await;
    }

    #[tokio::test]
    async fn stops_when_the_box_is_gone_or_stopped_but_not_when_the_provider_is_silent() {
        for (state, tries, words) in [
            (BoxState::Gone, 2, "no longer exists"),
            (BoxState::Stopped, 2, "is stopped"),
            (BoxState::Unknown, 5, "Could not reconnect"),
            (BoxState::NotReady, 5, "Could not reconnect"),
        ] {
            let fake = Fake::connected().await;
            fake.tunnel.lock().await.register_rented(7, None, &fake.dir);
            let task = fake.watch(quick(), state).await;
            fake.reachable.store(false, SeqCst);
            fake.drop_link().await;
            ends(task).await;
            assert_eq!(fake.count(), 1 + tries, "{state:?}");
            let notice = fake.tunnel.lock().await.notice.clone().unwrap();
            assert!(!notice.retrying && notice.message.contains(words), "{notice:?}");
            // Only a box that is gone for sure is forgotten.
            assert_eq!(notice.ended, state == BoxState::Gone);
            let t = fake.tunnel.lock().await;
            assert_eq!(t.managed.contains_key(&7), !notice.ended);
            assert_eq!(t.ended.contains(&7), notice.ended);
        }
    }

    #[tokio::test]
    async fn after_a_long_silence_it_finds_out_that_the_box_has_ended() {
        for (later, left) in [(BoxState::Gone, false), (BoxState::Stopped, true), (BoxState::Running, true)] {
            let fake = Fake::connected().await;
            {
                let mut t = fake.tunnel.lock().await;
                t.register_rented(7, None, &fake.dir);
                t.update_signal();
                t.signal.send_modify(|s| s.silence = Duration::from_millis(100));
                *t.guarded.lock().unwrap() = Some(true);
            }
            // The internet is away, so the provider is silent too, and comes back at last.
            let (looked, online) = (fake.looked.clone(), Arc::new(AtomicBool::new(false)));
            let (reachable, back) = (fake.reachable.clone(), online.clone());
            let generation = fake.tunnel.lock().await.generation;
            let task = tokio::spawn(watch(
                fake.tunnel.clone(),
                generation,
                quick(),
                move || std::future::ready(reachable.load(SeqCst)),
                move || {
                    looked.fetch_add(1, SeqCst);
                    std::future::ready(if back.load(SeqCst) { later } else { BoxState::Unknown })
                },
            ));
            sleep(Duration::from_millis(80)).await;
            fake.reachable.store(false, SeqCst);
            fake.drop_link().await;
            // Opening ssh again repeats the saved limit, so it is shortened after that too.
            let shorten = |t: &mut TunnelState| {
                t.signal.send_modify(|s| s.silence = Duration::from_millis(100));
                t.notice.as_ref().is_some_and(|n| !n.retrying && n.message == PROBABLY_ENDED)
            };
            fake.until(shorten).await;
            assert_eq!(fake.count(), 6);
            online.store(true, SeqCst);
            ends(task).await;
            assert_eq!(fake.count(), 6, "it must not go on connecting");
            let t = fake.tunnel.lock().await;
            assert_eq!(t.notice.as_ref().unwrap().ended, !left);
            assert_eq!(t.managed.contains_key(&7), left);
        }
    }

    #[tokio::test]
    async fn asks_the_provider_only_after_failed_tries_and_not_too_often() {
        let fake = Fake::connected().await;
        let cfg = WatchConfig { lookup_gap: Duration::from_secs(60), ..quick() };
        let task = fake.watch(cfg, BoxState::Running).await;
        fake.drop_link().await;
        fake.until(|t| t.is_running() && t.notice.is_none()).await;
        assert_eq!(fake.looked.load(SeqCst), 0);
        fake.reachable.store(false, SeqCst);
        fake.drop_link().await;
        ends(task).await;
        assert_eq!(fake.looked.load(SeqCst), 1);
    }

    #[tokio::test]
    async fn a_box_that_changed_its_key_ends_the_reconnecting_at_once() {
        let fake = Fake::connected().await;
        let cfg = WatchConfig { max_tries: 40, lookup_after: 40, ..quick() };
        let task = fake.watch(cfg, BoxState::Running).await;
        fake.impostor.store(true, SeqCst);
        std::fs::write(fake.dir.join("cloud_known_hosts"), "talon-7 ssh-ed25519 AAAA\n").unwrap();
        fake.drop_link().await;
        ends(task).await;
        assert_eq!(fake.count(), 2);
        let mut t = fake.tunnel.lock().await;
        assert_eq!(t.last_error_string().as_deref(), Some(host_keys::CHANGED));
        let notice = t.notice.clone().unwrap();
        assert!(!notice.retrying && notice.message == host_keys::CHANGED);
        // Nothing carries over to the next box.
        t.connect("next".into(), 22, Some(9), 1, &fake.dir).await.unwrap();
        assert!(!t.wrong_key.load(SeqCst));
        t.disconnect().await;
    }

    #[tokio::test]
    async fn a_booting_box_that_still_shows_the_key_of_its_image_is_only_not_ready() {
        let fake = Fake::connected().await;
        std::fs::write(fake.dir.join("cloud_known_hosts"), "talon-7 ssh-ed25519 AAAA waiting\n").unwrap();
        fake.impostor.store(true, SeqCst);
        fake.tunnel.lock().await.open_ssh().await.unwrap();
        fake.until(|t| t.last_error_string().is_some_and(|e| e == host_keys::NOT_YET)).await;
        fake.until(|t| !t.is_running()).await;
        assert!(!fake.tunnel.lock().await.wrong_key.load(SeqCst));
        // Once it works, its key is final.
        fake.impostor.store(false, SeqCst);
        fake.tunnel.lock().await.open_ssh().await.unwrap();
        let _task = fake.watch(quick(), BoxState::Running).await;
        assert_eq!(host_keys::known(&fake.dir, 7), host_keys::Known::Confirmed);
        let mut t = fake.tunnel.lock().await;
        t.disconnect().await;
        t.confirm_destroyed(7, &fake.dir);
        assert_eq!(host_keys::known(&fake.dir, 7), host_keys::Known::Missing);
    }

    #[test]
    fn waits_grow_from_one_second_to_fifteen() {
        let cfg = WatchConfig::default();
        let waits: Vec<u64> = (0..7).map(|n| cfg.wait_before(n).as_secs()).collect();
        assert_eq!(waits, [1, 2, 4, 8, 15, 15, 15]);
        assert_eq!(cfg.wait_before(u32::MAX).as_secs(), 15);
    }

    #[test]
    fn reads_the_state_of_the_right_box() {
        let list: Vec<VastInstance> = serde_json::from_value(serde_json::json!([
            { "id": 1, "actual_status": "running", "intended_status": "running" },
            { "id": 2, "actual_status": "exited", "intended_status": "stopped" },
            { "id": 3, "actual_status": "offline", "intended_status": "running" },
            { "id": 4 },
        ]))
        .unwrap();
        let states: Vec<_> = (1..=5).map(|id| box_state(&list, id)).collect();
        use BoxState::*;
        assert_eq!(states, [Running, Stopped, NotReady, NotReady, Gone]);
    }
}
