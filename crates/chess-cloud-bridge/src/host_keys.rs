//! Gives every rented box its own SSH host key, and lets Talon connect only to a box that has it.
//!
//! Talon makes the key and sends it with the rent request over HTTPS, so it knows the right key
//! before the first connection. Keys are kept in Talon's own file, by rental number: the provider
//! reuses addresses, and the user's own known_hosts is left alone.
use anyhow::{anyhow, Context, Result};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;
use tokio::process::Command;

/// The public half of the key inside the engine image published until December 2026. Anyone can
/// download the other half, so a box that shows this key proves nothing.
const SHARED_KEY: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIB7I7GKEXvw4Jles7192vdhsNoFFQHy/hYA9uucJHCy0";

pub const CHANGED: &str = "This box's identity changed, so Talon did not connect.";
pub const NO_KEY: &str =
    "This box was rented with an older Talon and has no key of its own. Please rent a new box.";
/// The page keeps trying on this one while a box boots.
pub const NOT_YET: &str = "The box is not showing its own key yet";

/// Marks a key that no connection has confirmed yet.
const WAITING: &str = "waiting";

const ONSTART: &str = r#"(
umask 077
cd /etc/ssh || exit
cat > .talon_key <<'TALON'
{private}
TALON
ssh-keygen -y -f .talon_key > .talon_pub && rm -f ssh_host_* &&
mv .talon_key ssh_host_ed25519_key && mv .talon_pub ssh_host_ed25519_key.pub
)
(
cd /etc/ssh || exit
want=$(cut -d' ' -f2 ssh_host_ed25519_key.pub)
for i in $(seq 60); do
  has=$(ssh-keyscan -T 2 -t ed25519 127.0.0.1 2>/dev/null | cut -d' ' -f3)
  [ "$has" = "$want" ] && break
  if [ -n "$has" ]; then pkill -HUP -o -x sshd
  elif [ "$i" -gt 8 ] && ! pgrep -x sshd >/dev/null; then mkdir -p /run/sshd; /usr/sbin/sshd; fi
  sleep 0.25
done
) &
{then}"#;

static FILE: Mutex<()> = Mutex::new(());

pub struct HostKey {
    private: String,
    public: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Known {
    Missing,
    /// Sent to the box, which may still show the image's key for a moment.
    Waiting,
    Confirmed,
}

/// What `ssh` needs to check one rented box.
#[derive(Debug, Clone)]
pub struct Trust {
    data_dir: PathBuf,
    id: u64,
    pub known: Known,
}

fn file(data_dir: &Path) -> PathBuf {
    data_dir.join("cloud_known_hosts")
}

fn alias(id: u64) -> String {
    format!("talon-{id}")
}

impl HostKey {
    /// Uses `ssh-keygen`, which comes with the `ssh` that Talon needs anyway.
    pub async fn create(data_dir: &Path) -> Result<Self> {
        let nanos = chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default();
        let dir = data_dir.join(format!(".cloud-key-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let made = Self::create_in(&dir).await;
        let removed = std::fs::remove_dir_all(&dir);
        let key = made?;
        removed.context("could not remove the temporary cloud key")?;
        Ok(key)
    }

    async fn create_in(dir: &Path) -> Result<Self> {
        let path = dir.join("key");
        let mut cmd = Command::new("ssh-keygen");
        cmd.args(["-q", "-t", "ed25519", "-N", "", "-C", "talon", "-f"])
            .arg(&path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000);
        let status = cmd
            .status()
            .await
            .context("ssh-keygen is missing. Install the Windows OpenSSH Client to rent a box")?;
        if !status.success() {
            return Err(anyhow!("ssh-keygen could not make a key for the box"));
        }
        let public = std::fs::read_to_string(path.with_extension("pub"))?;
        let mut parts = public.split_whitespace();
        let (Some(kind), Some(key)) = (parts.next(), parts.next()) else {
            return Err(anyhow!("ssh-keygen wrote an unexpected key"));
        };
        Ok(Self { private: std::fs::read_to_string(&path)?, public: format!("{kind} {key}") })
    }

    /// Runs on the box at every start. The provider starts the SSH server at the same moment, so
    /// this puts the key in place and then checks what the server shows. A server that still has
    /// the image's key reads the file again, which leaves open logins alone.
    pub fn onstart(&self, then: &str) -> String {
        let private = self.private.replace("\r\n", "\n");
        ONSTART.replace("{private}", private.trim_end()).replace("{then}", then)
    }

    /// Takes the private key out of a text that may be shown or logged.
    pub fn redact(&self, text: &str) -> String {
        let mut out = text.to_string();
        for line in self.private.lines().filter(|l| l.len() > 16 && !l.starts_with('-')) {
            out = out.replace(line, "…");
        }
        out
    }

    pub fn save(&self, data_dir: &Path, id: u64) -> Result<()> {
        rewrite(data_dir, id, Some(format!("{} {} {WAITING}", alias(id), self.public)))
    }
}

/// Replaces the line of one rental, or removes it.
fn rewrite(data_dir: &Path, id: u64, line: Option<String>) -> Result<()> {
    let _guard = FILE.lock().unwrap_or_else(|e| e.into_inner());
    let path = file(data_dir);
    let old = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(err.into()),
    };
    let shared = format!("@revoked talon-* {SHARED_KEY}");
    let name = alias(id);
    let mut lines = vec![shared.as_str()];
    lines.extend(old.lines().filter(|l| {
        *l != shared && !l.trim().is_empty() && l.split_whitespace().next() != Some(name.as_str())
    }));
    lines.extend(line.as_deref());
    let new = lines.join("\n") + "\n";
    if new == old {
        return Ok(());
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, new)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

pub fn forget(data_dir: &Path, id: u64) {
    if file(data_dir).is_file() {
        if let Err(err) = rewrite(data_dir, id, None) {
            tracing::warn!(instance_id = id, error = %err, "Could not remove the key of a rental");
        }
    }
}

fn line_of(data_dir: &Path, id: u64) -> Option<String> {
    let text = std::fs::read_to_string(file(data_dir)).ok()?;
    let name = alias(id);
    text.lines().find(|l| l.split_whitespace().next() == Some(name.as_str())).map(str::to_string)
}

pub fn known(data_dir: &Path, id: u64) -> Known {
    match line_of(data_dir, id) {
        None => Known::Missing,
        Some(line) if line.ends_with(WAITING) => Known::Waiting,
        Some(_) => Known::Confirmed,
    }
}

impl Trust {
    pub fn of(data_dir: &Path, id: u64) -> Result<Self> {
        let known = known(data_dir, id);
        if known == Known::Missing {
            rewrite(data_dir, id, None)?; // So the file names the shared key.
        }
        Ok(Self { data_dir: data_dir.to_path_buf(), id, known })
    }

    /// The box has shown its key and works, so another key is never right again.
    pub fn confirm(data_dir: &Path, id: u64) {
        let Some(line) = line_of(data_dir, id) else { return };
        if let Some(rest) = line.strip_suffix(WAITING) {
            if let Err(err) = rewrite(data_dir, id, Some(rest.trim_end().to_string())) {
                tracing::warn!(instance_id = id, error = %err, "Could not confirm a box's key");
            }
        }
    }

    pub fn ssh_options(&self) -> Vec<String> {
        let path = std::path::absolute(file(&self.data_dir)).unwrap_or_else(|_| file(&self.data_dir));
        let path = path.to_string_lossy().replace('\\', "/").replace('%', "%%");
        // A box that Talon did not rent has no key on file. It is learned once, as ssh does.
        let strict = if self.known == Known::Missing { "accept-new" } else { "yes" };
        vec![
            format!("HostKeyAlias={}", alias(self.id)),
            format!("UserKnownHostsFile=\"{path}\""),
            format!("StrictHostKeyChecking={strict}"),
            "HostKeyAlgorithms=ssh-ed25519".into(),
            "UpdateHostKeys=no".into(),
        ]
    }

    /// What a refused key means, and whether that is final.
    pub fn refused(&self) -> (&'static str, bool) {
        match self.known {
            Known::Waiting => (NOT_YET, false),
            Known::Confirmed => (CHANGED, true),
            Known::Missing => (NO_KEY, true),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("talon keys {name} {}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn key(text: &str) -> HostKey {
        HostKey { private: format!("-----BEGIN\n{text}{text}{text}\n"), public: format!("ssh-ed25519 {text}") }
    }

    #[test]
    fn a_rental_goes_from_waiting_to_confirmed_to_forgotten() {
        let dir = folder("life");
        assert_eq!(known(&dir, 7), Known::Missing);
        key("AAAAseven").save(&dir, 7).unwrap();
        key("AAAAseventy").save(&dir, 70).unwrap();
        assert_eq!(known(&dir, 7), Known::Waiting);
        assert_eq!(Trust::of(&dir, 7).unwrap().refused(), (NOT_YET, false));
        Trust::confirm(&dir, 7);
        assert_eq!(known(&dir, 7), Known::Confirmed);
        assert_eq!(Trust::of(&dir, 7).unwrap().refused(), (CHANGED, true));
        forget(&dir, 7);
        assert_eq!((known(&dir, 7), known(&dir, 70)), (Known::Missing, Known::Waiting));
        let text = std::fs::read_to_string(file(&dir)).unwrap();
        assert_eq!(text, format!("@revoked talon-* {SHARED_KEY}\ntalon-70 ssh-ed25519 AAAAseventy waiting\n"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn boxes_are_told_apart_by_rental_and_only_unknown_ones_are_learned() {
        let dir = folder("options");
        key("AAAA").save(&dir, 1).unwrap();
        let own = Trust::of(&dir, 1).unwrap().ssh_options();
        assert!(own.contains(&"HostKeyAlias=talon-1".into()) && own.contains(&"StrictHostKeyChecking=yes".into()));
        let other = Trust::of(&dir, 2).unwrap();
        assert!(other.ssh_options().contains(&"StrictHostKeyChecking=accept-new".into()));
        assert_eq!(other.refused(), (NO_KEY, true));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn makes_a_different_key_each_time_and_leaves_no_copy() {
        let dir = folder("make");
        let (a, b) = (HostKey::create(&dir).await.unwrap(), HostKey::create(&dir).await.unwrap());
        assert!(a.public.starts_with("ssh-ed25519 AAAA") && a.public != b.public);
        assert!(a.private.contains("BEGIN OPENSSH PRIVATE KEY"));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        let script = a.onstart("run &");
        assert!(script.len() < 2000 && script.ends_with("\nrun &") && !script.contains('\r'));
        let secret = a.private.lines().nth(1).unwrap();
        assert!(script.contains(secret) && !a.redact(&script).contains(secret));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Asks the real `ssh` which key it would accept, without connecting anywhere.
    #[tokio::test]
    async fn ssh_reads_the_file_the_way_it_is_written() {
        let dir = folder("ssh %h");
        HostKey::create(&dir).await.unwrap().save(&dir, 5).unwrap();
        let mut cmd = Command::new("ssh");
        for option in Trust::of(&dir, 5).unwrap().ssh_options() {
            cmd.args(["-o", &option]);
        }
        let out = cmd.args(["-G", "root@box"]).output().await.unwrap();
        let text = String::from_utf8_lossy(&out.stdout).to_lowercase();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert!(text.contains("hostkeyalias talon-5") && text.contains("cloud_known_hosts"), "{text}");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
