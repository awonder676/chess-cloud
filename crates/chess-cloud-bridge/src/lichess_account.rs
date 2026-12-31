//! The optional Lichess sign-in, which only makes downloads faster.
//!
//! The user signs in on lichess.org in their own browser (OAuth with PKCE) and Lichess sends the
//! browser back to this computer with a one-time code. The token it is traded for is encrypted on
//! disk, never reaches the web page or the log, and is sent only with game downloads. Without it,
//! or once Lichess stops accepting it, every download still works at the anonymous speed.
use crate::key_store;
use anyhow::{anyhow, Context, Result};
use axum::http::StatusCode;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use reqwest::{RequestBuilder, Response, Url};
use ring::digest::{digest, SHA256};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tracing::warn;

/// Lichess lets a program choose any name and asks for no registration.
const CLIENT_ID: &str = "Talon";
/// Lichess refuses a token without it on the page that sends one round. Nothing can be changed
/// with it.
const SCOPE: &str = "study:read";
/// How long a started sign-in can still be finished.
const PATIENCE: Duration = Duration::from_secs(600);

#[derive(Serialize, Deserialize)]
struct Account {
    token: String,
    name: String,
    /// Lichess gives this badge to a few accounts, and lets them download faster still.
    #[serde(default)]
    verified: bool,
}

struct Started {
    state: String,
    verifier: String,
    back_to: String,
    at: Instant,
}

#[derive(Default)]
struct SignIn {
    started: Option<Started>,
    error: Option<String>,
}

#[derive(Debug, Default, Serialize)]
pub struct AccountStatus {
    pub name: Option<String>,
    /// The browser is open and Lichess has not answered yet.
    pub waiting: bool,
    pub error: Option<String>,
}

pub struct LichessAccount {
    path: PathBuf,
    base: String,
    sign_in: Mutex<SignIn>,
    /// Lichess asks for one request at a time. Every game download holds this until it ends.
    pub turn: tokio::sync::Mutex<()>,
}

fn random_text() -> Result<String> {
    let mut bytes = [0u8; 32];
    SystemRandom::new().fill(&mut bytes).map_err(|_| anyhow!("Windows gave no random number"))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(digest(&SHA256, verifier.as_bytes()))
}

fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .user_agent("chess-database-client")
        .timeout(Duration::from_secs(20))
        .build()?)
}

impl LichessAccount {
    pub fn new(data_dir: &Path, base: &str) -> Self {
        Self {
            path: data_dir.join(".lichess_account"),
            base: base.to_string(),
            sign_in: Mutex::default(),
            turn: tokio::sync::Mutex::new(()),
        }
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    fn sign_in(&self) -> MutexGuard<'_, SignIn> {
        self.sign_in.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn load(&self) -> Option<Account> {
        serde_json::from_str(&key_store::load(&self.path)?).ok()
    }

    pub fn status(&self) -> AccountStatus {
        let sign_in = self.sign_in();
        AccountStatus {
            name: self.load().map(|a| a.name),
            waiting: sign_in.started.as_ref().is_some_and(|s| s.at.elapsed() < PATIENCE),
            error: sign_in.error.clone(),
        }
    }

    /// Prepares a sign-in. `port` is where Lichess sends the browser back to.
    pub fn start(&self, port: u16) -> Result<()> {
        *self.sign_in() = SignIn {
            started: Some(Started {
                state: random_text()?,
                verifier: random_text()?,
                back_to: format!("http://127.0.0.1:{port}/lichess-signed-in"),
                at: Instant::now(),
            }),
            error: None,
        };
        Ok(())
    }

    /// Lichess's page for the sign-in that was started, if one was.
    pub fn sign_in_page(&self) -> Option<String> {
        let sign_in = self.sign_in();
        let started = sign_in.started.as_ref().filter(|s| s.at.elapsed() < PATIENCE)?;
        let mut url = Url::parse(&format!("{}/oauth", self.base)).ok()?;
        url.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", CLIENT_ID)
            .append_pair("redirect_uri", &started.back_to)
            .append_pair("code_challenge_method", "S256")
            .append_pair("code_challenge", &challenge(&started.verifier))
            .append_pair("scope", SCOPE)
            .append_pair("state", &started.state);
        Some(url.into())
    }

    /// The browser came back from Lichess. Returns the account name. `None` as `code` means the
    /// user said no there.
    pub async fn finish(&self, state: &str, code: Option<&str>) -> Result<String> {
        let started = {
            let mut sign_in = self.sign_in();
            // Another page can open this address, but it cannot know the state.
            let ours = |s: &mut Started| s.state == state && s.at.elapsed() < PATIENCE;
            sign_in
                .started
                .take_if(ours)
                .context("This sign-in is no longer open. Start it again in Talon.")?
        };
        let done = match code {
            Some(code) => self.trade(&started, code).await,
            None => Err(anyhow!("The Lichess sign-in was cancelled.")),
        };
        self.sign_in().error = done.as_ref().err().map(|e| e.to_string());
        done
    }

    async fn trade(&self, started: &Started, code: &str) -> Result<String> {
        #[derive(Deserialize)]
        struct Token {
            access_token: String,
        }
        #[derive(Deserialize)]
        struct Me {
            username: String,
            #[serde(default)]
            verified: bool,
        }
        const OFFLINE: &str = "Could not reach Lichess. Try signing in again.";
        const REFUSED: &str = "Lichess did not accept the sign-in. Try again.";
        let client = client()?;
        let answer = client
            .post(format!("{}/api/token", self.base))
            .form(&[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("code_verifier", &started.verifier),
                ("redirect_uri", &started.back_to),
                ("client_id", CLIENT_ID),
            ])
            .send()
            .await
            .context(OFFLINE)?;
        let token = answer.error_for_status().context(REFUSED)?.json::<Token>().await.context(REFUSED)?;
        let token = token.access_token;
        let saved = async {
            let me = client.get(format!("{}/api/account", self.base)).bearer_auth(&token);
            let me = me.send().await.context(OFFLINE)?;
            let me: Me = me.error_for_status().context(REFUSED)?.json().await.context(REFUSED)?;
            let account = Account { token: token.clone(), name: me.username, verified: me.verified };
            key_store::save(&self.path, &serde_json::to_string(&account)?)
                .context("The Lichess sign-in could not be saved on this PC.")?;
            Ok(account.name)
        }
        .await;
        if saved.is_err() {
            let _ = self.revoke(&token).await;
        }
        saved
    }

    async fn revoke(&self, token: &str) -> Result<()> {
        let answer = client()?.delete(format!("{}/api/token", self.base)).bearer_auth(token).send().await?;
        // 401: Lichess had already ended it.
        if answer.status() != StatusCode::UNAUTHORIZED {
            answer.error_for_status()?;
        }
        Ok(())
    }

    /// Removes the token from this PC first, so that signing out also works offline.
    pub async fn sign_out(&self) -> Result<()> {
        let account = self.load();
        *self.sign_in() = SignIn::default();
        if self.path.exists() {
            std::fs::remove_file(&self.path).context("The Lichess sign-in could not be removed from this PC.")?;
        }
        if let Some(account) = account {
            if self.revoke(&account.token).await.is_err() {
                self.sign_in().error = Some(
                    "Signed out on this PC. Lichess could not be reached, so also remove this app under Security in your Lichess settings.".into(),
                );
            }
        }
        Ok(())
    }

    /// How long Lichess takes for each game, as far as is known without asking.
    pub fn per_game(&self) -> Duration {
        Duration::from_millis(match self.load() {
            None => 110,
            Some(account) if account.verified => 11,
            Some(_) => 37,
        })
    }

    /// Sends a request for games, signed in if possible, and says how long Lichess takes for each
    /// game. A token that Lichess no longer accepts is forgotten and the request goes out without.
    pub async fn send(&self, request: impl Fn() -> RequestBuilder) -> reqwest::Result<(Response, Duration)> {
        if let Some(account) = self.load() {
            let answer = request().bearer_auth(&account.token).send().await?;
            match answer.status() {
                StatusCode::UNAUTHORIZED => {
                    warn!("Lichess ended the sign-in. Downloads go on without it.");
                    // Not if the user signed in again meanwhile.
                    if self.load().is_some_and(|now| now.token == account.token) {
                        let _ = std::fs::remove_file(&self.path);
                    }
                }
                StatusCode::FORBIDDEN => {}
                _ => return Ok((answer, Duration::from_millis(if account.verified { 11 } else { 37 }))),
            }
        }
        Ok((request().send().await?, Duration::from_millis(110)))
    }
}

/// What the browser shows after Lichess sent it back.
pub fn closing_page(result: &Result<String>) -> String {
    let (title, text) = match result {
        Ok(name) => ("Signed in to Lichess", format!("Talon now downloads as {name}.")),
        Err(e) => ("Not signed in", e.to_string()),
    };
    let text = text.replace('&', "&amp;").replace('<', "&lt;");
    format!(
        "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><title>{title}</title>\
         <style>body{{font:16px system-ui;text-align:center;margin-top:20vh;color-scheme:light dark}}</style>\
         <h1>{title}</h1><p>{text}</p><p>You can close this tab and go back to Talon.</p></html>"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderMap;
    use axum::routing::{get, post};
    use axum::{Form, Json, Router};
    use serde_json::json;
    use std::collections::HashMap;
    use std::sync::Arc;

    type Log = Arc<Mutex<Vec<String>>>;

    /// Checks PKCE like Lichess does. The challenge is passed on in the code.
    async fn fake_lichess(log: Log) -> String {
        let token = |Form(f): Form<HashMap<String, String>>| async move {
            let good = f["code"] == challenge(&f["code_verifier"])
                && f["grant_type"] == "authorization_code"
                && f["client_id"] == CLIENT_ID
                && f["redirect_uri"] == "http://127.0.0.1:8787/lichess-signed-in";
            let code = if good { StatusCode::OK } else { StatusCode::BAD_REQUEST };
            (code, Json(json!({"token_type": "Bearer", "access_token": "lio_secret", "expires_in": 9})))
        };
        let who = |h: HeaderMap| h.get("authorization").map_or("anonymous".into(), |v| v.to_str().unwrap().to_string());
        let (revoked, games) = (log.clone(), log.clone());
        let ended = log;
        let app = Router::new()
            .route("/api/token", post(token).delete(move |h: HeaderMap| async move {
                revoked.lock().unwrap().push(format!("revoke {}", who(h)));
                StatusCode::NO_CONTENT
            }))
            .route("/api/account", get(move |h: HeaderMap| async move {
                assert_eq!(who(h), "Bearer lio_secret");
                Json(json!({"id": "someone", "username": "Someone"}))
            }))
            .route("/games", get(move |h: HeaderMap| async move {
                let who = who(h);
                games.lock().unwrap().push(who.clone());
                let over = ended.lock().unwrap().contains(&"over".to_string());
                if over && who != "anonymous" { StatusCode::UNAUTHORIZED } else { StatusCode::OK }
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}")
    }

    fn page(account: &LichessAccount) -> HashMap<String, String> {
        Url::parse(&account.sign_in_page().unwrap()).unwrap().query_pairs().into_owned().collect()
    }

    async fn sign_in(account: &LichessAccount) -> Result<String> {
        account.start(8787).unwrap();
        let page = page(account);
        account.finish(&page["state"], Some(&page["code_challenge"])).await
    }

    async fn download(account: &LichessAccount) -> (StatusCode, u128) {
        let client = client().unwrap();
        let (answer, each) = account.send(|| client.get(format!("{}/games", account.base))).await.unwrap();
        (answer.status(), each.as_millis())
    }

    #[test]
    fn challenge_matches_the_published_example() {
        // RFC 7636, appendix B.
        assert_eq!(
            challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        assert!(!closing_page(&Ok("<script>".into())).contains("<script>"));
    }

    #[tokio::test]
    async fn sign_in_is_used_for_games_and_ends_everywhere() {
        let dir = std::env::temp_dir().join(format!("talon_lichess_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let log = Log::default();
        let base = fake_lichess(log.clone()).await;
        let take = || std::mem::take(&mut *log.lock().unwrap());
        let account = LichessAccount::new(&dir, &base);
        assert_eq!(download(&account).await, (StatusCode::OK, 110));
        assert_eq!(take(), ["anonymous"]);

        // Only the browser that was sent to Lichess can finish, and only once.
        assert!(account.sign_in_page().is_none());
        assert!(account.finish("", Some("code")).await.is_err());
        account.start(8787).unwrap();
        let first = page(&account);
        assert_eq!((first["scope"].as_str(), first["code_challenge_method"].as_str()), ("study:read", "S256"));
        assert!(account.finish("guess", Some("code")).await.is_err());
        assert!(account.status().waiting);
        assert_eq!(account.finish(&first["state"], Some(&first["code_challenge"])).await.unwrap(), "Someone");
        assert!(account.finish(&first["state"], Some(&first["code_challenge"])).await.is_err());
        let status = account.status();
        assert_eq!((status.name.as_deref(), status.waiting, status.error), (Some("Someone"), false, None));
        assert!(!serde_json::to_string(&account.status()).unwrap().contains("lio_"));

        // Kept after a restart, and not readable in the file.
        let account = LichessAccount::new(&dir, &base);
        assert_eq!(download(&account).await, (StatusCode::OK, 37));
        assert_eq!(take(), ["Bearer lio_secret"]);
        #[cfg(windows)]
        assert!(!std::fs::read_to_string(dir.join(".lichess_account")).unwrap().contains("lio_"));

        account.sign_out().await.unwrap();
        assert_eq!(take(), ["revoke Bearer lio_secret"]);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        assert!(account.status().name.is_none());

        // Lichess ended it: the same request still gets its games, and the next one does not try.
        sign_in(&account).await.unwrap();
        log.lock().unwrap().push("over".into());
        assert_eq!(download(&account).await, (StatusCode::OK, 110));
        assert_eq!(download(&account).await, (StatusCode::OK, 110));
        assert_eq!(take(), ["over", "Bearer lio_secret", "anonymous", "anonymous"]);
        assert!(account.status().name.is_none());

        // Cancelled, refused and offline.
        account.start(8787).unwrap();
        let state = page(&account)["state"].clone();
        assert!(account.finish(&state, None).await.is_err());
        assert!(account.status().error.unwrap().contains("cancelled"));
        account.start(8787).unwrap();
        let state = page(&account)["state"].clone();
        assert!(account.finish(&state, Some("wrong")).await.unwrap_err().to_string().contains("did not accept"));
        sign_in(&account).await.unwrap();
        let offline = LichessAccount::new(&dir, "http://127.0.0.1:1");
        offline.sign_out().await.unwrap();
        assert!(offline.status().error.unwrap().contains("could not be reached"));
        assert!(offline.status().name.is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
