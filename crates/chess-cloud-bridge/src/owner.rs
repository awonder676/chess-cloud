//! Ends the bridge when the desktop window that started it is gone.
//!
//! Closing Talon asks the bridge to stop. After a crash nobody does, so engines and an
//! auto-managed cloud rental would keep running. The bridge waits a moment for the next Talon
//! to take it over, then stops the same way as on a normal close.
use crate::watchdog::SessionWatchdog;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::runtime::Handle;

/// How long a restarted Talon has to take over before the bridge stops.
pub const TAKEOVER_TIME: Duration = Duration::from_secs(60);

/// When Windows shuts down it ends programs in order of level. Talon has the usual level, so this
/// keeps the bridge alive until Talon has had it end the cloud rentals.
#[cfg(windows)]
pub fn outlast_desktop() {
    const LAST_FOR_APPLICATIONS: u32 = 0x100;
    unsafe { SetProcessShutdownParameters(LAST_FOR_APPLICATIONS, 0) };
}

#[cfg(not(windows))]
pub fn outlast_desktop() {}

#[derive(Default)]
struct Current {
    /// Changes with every owner, so a watch on an earlier one knows it is out of date.
    turn: u64,
    stopping: bool,
}

pub struct Owner {
    current: Mutex<Current>,
    watchdog: SessionWatchdog,
    takeover_time: Duration,
}

impl Owner {
    pub fn new(watchdog: SessionWatchdog, takeover_time: Duration) -> Arc<Self> {
        Arc::new(Self { current: Mutex::default(), watchdog, takeover_time })
    }

    /// Makes `pid` the owner. Returns false if the bridge has already begun to stop.
    /// Must be called from the async runtime.
    pub fn set(self: &Arc<Self>, pid: u32) -> bool {
        let turn = {
            let mut current = self.current.lock().unwrap();
            if current.stopping {
                return false;
            }
            current.turn += 1;
            current.turn
        };
        // Opened now, so Windows cannot give the id to another program before the wait starts.
        let process = Process::open(pid);
        let (owner, runtime) = (self.clone(), Handle::current());
        // A plain thread that sleeps in the system: no polling, and it cannot hold up exit.
        std::thread::spawn(move || {
            if let Some(process) = process {
                process.wait();
            }
            std::thread::sleep(owner.takeover_time);
            {
                let mut current = owner.current.lock().unwrap();
                if current.turn != turn {
                    return;
                }
                current.stopping = true;
            }
            runtime.block_on(owner.watchdog.trigger_shutdown("Talon ended without closing"));
        });
        true
    }
}

#[cfg(windows)]
struct Process(isize);

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> isize;
    fn WaitForSingleObject(handle: isize, ms: u32) -> u32;
    fn CloseHandle(handle: isize) -> i32;
    fn SetProcessShutdownParameters(level: u32, flags: u32) -> i32;
}

#[cfg(windows)]
impl Process {
    /// None if the process has already ended.
    fn open(pid: u32) -> Option<Self> {
        const SYNCHRONIZE: u32 = 0x0010_0000;
        let handle = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
        (handle != 0).then_some(Self(handle))
    }

    fn wait(&self) {
        const INFINITE: u32 = u32::MAX;
        unsafe { WaitForSingleObject(self.0, INFINITE) };
    }
}

#[cfg(windows)]
impl Drop for Process {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

/// Only the Windows desktop program names an owner today. Elsewhere the watch never fires.
#[cfg(not(windows))]
struct Process;

#[cfg(not(windows))]
impl Process {
    fn open(_pid: u32) -> Option<Self> {
        Some(Self)
    }

    fn wait(&self) {
        loop {
            std::thread::park();
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::process::{Child, Command, Stdio};
    use tokio::sync::broadcast;
    use tokio::time::timeout;

    fn program() -> Child {
        Command::new("ping").args(["-n", "60", "127.0.0.1"]).stdout(Stdio::null()).spawn().unwrap()
    }

    fn end(mut child: Child) {
        child.kill().unwrap();
        child.wait().unwrap();
    }

    fn owner() -> (Arc<Owner>, SessionWatchdog) {
        let watchdog = SessionWatchdog::new(0, 5, broadcast::channel(8).0);
        (Owner::new(watchdog.clone(), Duration::from_millis(400)), watchdog)
    }

    async fn stops(watchdog: &SessionWatchdog, ms: u64) -> bool {
        timeout(Duration::from_millis(ms), watchdog.wait_for_shutdown()).await.is_ok()
    }

    #[tokio::test]
    async fn stops_only_after_its_owner_is_gone() {
        let (owner, watchdog) = owner();
        let talon = program();
        assert!(owner.set(talon.id()));
        assert!(!stops(&watchdog, 900).await);
        end(talon);
        assert!(stops(&watchdog, 3000).await);
        assert!(!owner.set(std::process::id()), "too late to take over");
    }

    #[tokio::test]
    async fn a_new_owner_keeps_it_running_and_is_watched_in_turn() {
        let (owner, watchdog) = owner();
        let (first, second) = (program(), program());
        assert!(owner.set(first.id()));
        end(first);
        assert!(owner.set(second.id()));
        assert!(!stops(&watchdog, 1000).await);
        end(second);
        assert!(stops(&watchdog, 3000).await);
    }
}
