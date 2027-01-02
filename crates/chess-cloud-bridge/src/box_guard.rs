//! Lets a rented box end itself when Talon is gone, for example after a power cut.
//!
//! A small script on the box waits for a line from Talon every few seconds. The line goes
//! through the tunnel's own `ssh`, so it stops when the PC, the network or Talon stops. An open
//! connection alone proves nothing: after a power cut nobody closes it.
use crate::vast::{self, EndAction};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::watch;

pub const BEAT: Duration = Duration::from_secs(15);
const DIR: &str = "/opt/talon-guard";

/// In seconds.
struct Times {
    /// For the first contact after every start of the box.
    first: u32,
    tick: f32,
    /// Before the second try to end the box. Doubles up to 32 times this.
    retry: u32,
}

const TIMES: Times = Times { first: 300, tick: 5.0, retry: 30 };

/// What the box does once Talon has been silent for too long.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Order {
    /// What it was told before. For a box that this Talon has no record of.
    #[default]
    Keep,
    Stay,
    End(EndAction),
}

/// What Talon keeps telling the box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Signal {
    pub order: Order,
    /// How long the box waits for the next signal.
    pub silence: Duration,
}

impl Default for Signal {
    fn default() -> Self {
        Self { order: Order::Keep, silence: Duration::from_secs(60 * vast::DEFAULT_SILENCE) }
    }
}

impl Signal {
    fn line(self) -> String {
        format!("{} {}\n", self.order.word(), self.silence.as_secs())
    }
}

impl Order {
    fn word(self) -> &'static str {
        match self {
            Order::Keep => "keep",
            Order::Stay => "stay",
            Order::End(EndAction::Destroy) => "destroy",
            Order::End(EndAction::Stop) => "stop",
        }
    }
}

/// Counts with the uptime, because the clock can be set. `mode` outlives a stop and start, and
/// the countdown does not. The key is the one that the provider gives every box for itself.
const GUARD: &str = r#"cd "$(dirname "$0")" || exit
[ -n "$CONTAINER_API_KEY" ] && [ -n "$CONTAINER_ID" ] && command -v curl >/dev/null || exit
api() {
  printf 'Authorization: Bearer %s' "$CONTAINER_API_KEY" |
    curl -s -m 30 -X "$1" -H @- -H 'Content-Type: application/json' -d "$2" \
      "https://console.vast.ai/api/v0/instances/$CONTAINER_ID/" | grep -q '"success": *true'
}
now() { read -r t _ < /proc/uptime; t=${t%.*}; }
echo $$ > pid
now; last=$t; limit=@FIRST@; tries=0; next=0
while sleep @TICK@; do
  now
  if mv beat seen 2>/dev/null; then
    read -r m s < seen
    case $m in destroy|stop|stay) echo "$m" > mode;; esac
    [ "$s" -gt 0 ] && limit=$s
    last=$t; tries=0; next=0
  fi
  read -r m < mode
  [ "$m" = stay ] && continue
  [ $((t - last)) -ge $limit ] && [ "$t" -ge "$next" ] || continue
  tries=$((tries + 1))
  next=$((t + (@RETRY@ << (tries < 6 ? tries - 1 : 5))))
  if [ "$m" = stop ]; then api PUT '{"state":"stopped"}'
  else api DELETE '{}' || { [ $tries -ge 3 ] && api PUT '{"state":"stopped"}'; }
  fi
done
"#;

fn guard(times: &Times) -> String {
    GUARD
        .replace("@FIRST@", &times.first.to_string())
        .replace("@TICK@", &times.tick.to_string())
        .replace("@RETRY@", &times.retry.to_string())
}

/// Part of the rent request. The provider runs it at every start of the box.
pub fn onstart(end: EndAction) -> String {
    let (script, word) = (guard(&TIMES), Order::End(end).word());
    format!(
        "mkdir -p {DIR}; rm -f {DIR}/pid {DIR}/beat\n\
         [ -e {DIR}/mode ] || echo {word} > {DIR}/mode\n\
         cat > {DIR}/run <<'GUARD'\n{script}GUARD\n\
         bash {DIR}/run >/dev/null 2>&1 &\n"
    )
}

/// What the tunnel's `ssh` runs on the box: passes the lines on and answers whether the guard
/// runs. It ends with its input, and the tunnel with it.
pub fn remote_command() -> String {
    remote_command_in(DIR)
}

fn remote_command_in(dir: &str) -> String {
    format!(
        r#"cd {dir} 2>/dev/null || {{ echo guard off; exec cat >/dev/null; }}
on() {{ kill -0 "$(cat pid)"; }} 2>/dev/null
while read -r m; do echo "$m" > new && mv new beat; on || sleep 3; on && echo guard on || echo guard off; done"#
    )
}

/// Sends the current signal at once, at every change and once per `every`, until `ssh` has ended
/// or the tunnel is dropped.
pub async fn feed(mut to: impl AsyncWrite + Unpin, mut signal: watch::Receiver<Signal>, every: Duration) {
    loop {
        let line = signal.borrow_and_update().line();
        if to.write_all(line.as_bytes()).await.is_err() || to.flush().await.is_err() {
            return;
        }
        tokio::select! {
            _ = tokio::time::sleep(every) => {}
            changed = signal.changed() => if changed.is_err() { return },
        }
    }
}

pub async fn listen(from: impl AsyncRead + Unpin, runs: Arc<Mutex<Option<bool>>>) {
    let mut lines = BufReader::new(from).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let answer = match line.trim() {
            "guard on" => true,
            "guard off" => false,
            _ => continue, // A greeting.
        };
        *runs.lock().unwrap_or_else(|e| e.into_inner()) = Some(answer);
    }
}

/// These run the real script, with a stand-in for `curl`.
#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::process::Stdio;
    use tokio::process::{Child, Command};
    use tokio::time::{sleep, Instant};

    const QUICK: Times = Times { first: 5, tick: 0.2, retry: 1 };
    const SILENCE: Duration = Duration::from_secs(4);

    fn bash() -> Option<PathBuf> {
        if !cfg!(windows) {
            return Some("bash".into());
        }
        // Plain `bash` can be the one of WSL.
        let out = std::process::Command::new("git").arg("--exec-path").output().ok()?;
        let git = PathBuf::from(String::from_utf8(out.stdout).ok()?.trim());
        git.ancestors().map(|dir| dir.join("bin/bash.exe")).find(|path| path.is_file())
    }

    struct Box {
        dir: PathBuf,
        bash: PathBuf,
        guard: Child,
    }

    impl Box {
        /// None without bash.
        fn start(name: &str, mode: &str, times: &Times) -> Option<Self> {
            let bash = bash().or_else(|| {
                eprintln!("skipped: no bash");
                None
            })?;
            let dir = std::env::temp_dir().join(format!("talon-guard-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let curl = "#!/bin/bash\nread -r _\necho \"$5 ${12}\" >> calls\ncat \"$5\" 2>/dev/null\n";
            std::fs::write(dir.join("curl"), curl).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(dir.join("curl"), std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            std::fs::write(dir.join("run"), guard(times)).unwrap();
            std::fs::write(dir.join("mode"), format!("{mode}\n")).unwrap();
            let guard = Self::run(&bash, &dir, "secret");
            Some(Self { dir, bash, guard })
        }

        fn run(bash: &Path, dir: &Path, key: &str) -> Child {
            Command::new(bash)
                .args(["-c", "PATH=\"$PWD:$PATH\" exec bash run"])
                .current_dir(dir)
                .env("CONTAINER_API_KEY", key)
                .env("CONTAINER_ID", "7")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .spawn()
                .unwrap()
        }

        /// Git's bash is a launcher, so ending the child alone would leave the script behind.
        fn stop_guard(&self) {
            for _ in 0..100 {
                if self.dir.join("pid").is_file() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50)); // It is still starting.
            }
            let mut kill = std::process::Command::new(&self.bash);
            kill.args(["-c", "kill $(cat pid); rm pid"]).current_dir(&self.dir).stderr(Stdio::null());
            let _ = kill.status();
        }

        fn answers(&self, method: &str, text: &str) {
            std::fs::write(self.dir.join(method), text).unwrap();
        }

        fn calls(&self) -> Vec<String> {
            let text = std::fs::read_to_string(self.dir.join("calls")).unwrap_or_default();
            text.lines().map(|l| l.split(' ').next().unwrap().to_string()).collect()
        }

        async fn until_calls(&self, count: usize) -> Duration {
            let from = Instant::now();
            while self.calls().len() < count {
                assert!(from.elapsed() < Duration::from_secs(40), "only {:?}", self.calls());
                sleep(Duration::from_millis(50)).await;
            }
            from.elapsed()
        }

        /// The real line from Talon to the box, without the network.
        fn connect(&self, signal: &watch::Sender<Signal>) -> (Child, Arc<Mutex<Option<bool>>>) {
            let mut child = Command::new(&self.bash)
                .args(["-c", &remote_command_in(".")])
                .current_dir(&self.dir)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            let runs = Arc::new(Mutex::new(None));
            let every = Duration::from_millis(500);
            tokio::spawn(feed(child.stdin.take().unwrap(), signal.subscribe(), every));
            tokio::spawn(listen(child.stdout.take().unwrap(), runs.clone()));
            (child, runs)
        }
    }

    impl Drop for Box {
        fn drop(&mut self) {
            self.stop_guard();
            std::thread::sleep(Duration::from_millis(300)); // Windows keeps its files until then.
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    const fn say(order: Order) -> Signal {
        Signal { order, silence: SILENCE }
    }

    const DESTROY: Signal = say(Order::End(EndAction::Destroy));

    #[tokio::test]
    async fn a_box_that_nobody_connects_to_destroys_itself() {
        let Some(b) = Box::start("alone", "destroy", &QUICK) else { return };
        b.answers("DELETE", r#"{"success": true}"#);
        assert!(b.until_calls(1).await > Duration::from_secs(1));
        assert_eq!(b.calls(), ["DELETE"]);
        let call = std::fs::read_to_string(b.dir.join("calls")).unwrap();
        assert!(call.trim_end().ends_with("/api/v0/instances/7/"), "{call}");
    }

    #[tokio::test]
    async fn lines_from_talon_keep_it_on_and_it_ends_after_they_stop() {
        let Some(b) = Box::start("lines", "stop", &QUICK) else { return };
        let (order, _) = watch::channel(DESTROY);
        let (mut ssh, runs) = b.connect(&order);
        sleep(Duration::from_secs(10)).await; // Twice the limits.
        assert!(b.calls().is_empty());
        assert_eq!(*runs.lock().unwrap(), Some(true));
        drop(order); // Talon crashed: its end of the line is gone, so `ssh` ends too.
        tokio::time::timeout(Duration::from_secs(5), ssh.wait()).await.expect("ssh ends").unwrap();
        assert!(b.until_calls(1).await > Duration::from_secs(1));
        assert_eq!(b.calls(), ["DELETE"]);
    }

    #[tokio::test]
    async fn a_box_that_is_left_on_stays_on_even_after_a_restart() {
        let Some(mut b) = Box::start("stay", "destroy", &QUICK) else { return };
        let (order, _) = watch::channel(DESTROY);
        let (ssh, _) = b.connect(&order);
        sleep(Duration::from_secs(1)).await;
        order.send(say(Order::Stay)).unwrap(); // Sent at once, and Talon closes right after.
        sleep(Duration::from_millis(400)).await;
        drop((order, ssh));
        sleep(Duration::from_secs(7)).await;
        b.stop_guard();
        b.guard.wait().await.unwrap();
        b.guard = Box::run(&b.bash, &b.dir, "secret");
        sleep(Duration::from_secs(8)).await;
        assert!(b.calls().is_empty());
        // A Talon without a record of it changes nothing. One that wants it ended does.
        let (_ssh, _) = b.connect(&watch::channel(say(Order::Keep)).0);
        sleep(Duration::from_secs(6)).await;
        assert!(b.calls().is_empty());
        let (_ssh, _) = b.connect(&watch::channel(DESTROY).0);
        b.until_calls(1).await;
    }

    #[tokio::test]
    async fn a_new_limit_applies_to_the_box_in_use() {
        let Some(b) = Box::start("limit", "destroy", &QUICK) else { return };
        let (signal, _) = watch::channel(DESTROY);
        let (ssh, _) = b.connect(&signal);
        sleep(Duration::from_secs(1)).await;
        signal.send(Signal { silence: Duration::from_secs(12), ..DESTROY }).unwrap();
        sleep(Duration::from_millis(600)).await;
        drop((signal, ssh));
        sleep(Duration::from_secs(8)).await; // Twice the old limit.
        assert!(b.calls().is_empty());
        b.until_calls(1).await;
    }

    #[tokio::test]
    async fn a_short_reconnect_does_not_end_it() {
        let Some(b) = Box::start("again", "destroy", &QUICK) else { return };
        for _ in 0..4 {
            let line = b.connect(&watch::channel(DESTROY).0); // Says one line and drops.
            sleep(Duration::from_secs(2)).await;
            drop(line);
        }
        assert!(b.calls().is_empty());
    }

    #[tokio::test]
    async fn a_box_that_is_to_be_stopped_is_never_destroyed() {
        let Some(b) = Box::start("stop", "stop", &QUICK) else { return };
        b.until_calls(4).await; // No answer, so it goes on trying.
        assert!(b.calls().iter().all(|c| c == "PUT"), "{:?}", b.calls());
    }

    #[tokio::test]
    async fn a_failed_destroy_is_tried_again_with_growing_waits_until_talon_is_back() {
        let Some(b) = Box::start("retry", "destroy", &QUICK) else { return };
        b.answers("DELETE", r#"{"success": false, "msg": "try later"}"#);
        b.until_calls(1).await;
        let second = b.until_calls(2).await;
        let third = b.until_calls(4).await;
        assert_eq!(b.calls(), ["DELETE", "DELETE", "DELETE", "PUT"]);
        assert!(third > second, "{second:?} {third:?}");
        let (order, _) = watch::channel(DESTROY);
        let _line = b.connect(&order);
        sleep(Duration::from_secs(1)).await;
        let before = b.calls().len();
        sleep(Duration::from_secs(6)).await;
        assert_eq!(b.calls().len(), before);
    }

    #[tokio::test]
    async fn talon_learns_that_a_box_has_no_guard() {
        let Some(mut b) = Box::start("none", "destroy", &QUICK) else { return };
        b.stop_guard();
        b.guard.wait().await.unwrap();
        let mut without_key = Box::run(&b.bash, &b.dir, "");
        tokio::time::timeout(Duration::from_secs(20), without_key.wait()).await.expect("ends").unwrap();
        let (order, _) = watch::channel(DESTROY);
        let (mut ssh, runs) = b.connect(&order);
        sleep(Duration::from_secs(5)).await;
        assert_eq!(*runs.lock().unwrap(), Some(false));
        assert!(ssh.try_wait().unwrap().is_none(), "the tunnel must work without it");
    }

    #[test]
    fn the_rent_request_has_the_real_times_and_fits() {
        let script = onstart(EndAction::Stop);
        assert!(script.contains("echo stop > ") && script.contains("limit=300;"));
        assert!(!script.contains('@') || script.matches('@').count() == 1, "{script}"); // `-H @-`
        assert!(script.len() < 2300, "{}", script.len()); // The provider allows 4048 with the key.
        let signal = Signal::default();
        assert_eq!(signal.line(), "keep 180\n");
        assert!(signal.silence >= BEAT * 10, "a few late signals must not end a box");
    }
}
