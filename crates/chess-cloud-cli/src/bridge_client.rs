use anyhow::{anyhow, Context, Result};
use chess_cloud_core::{
    AnalyzeRequest, BridgeEvent, BridgeStatus, ContemptProfile, ExtendSessionRequest,
    SessionTimerRequest, SessionTimerStatus, ShutdownRequest, UpdateContemptRequest,
};
use futures_util::StreamExt;
use reqwest::Client;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;

pub struct BridgeClient {
    http: Client,
    base_url: String,
    token: Option<String>,
}

impl BridgeClient {
    pub fn new(base_url: String, token: Option<String>) -> Self {
        Self {
            http: Client::new(),
            base_url: base_url.trim_end_matches('/').to_string(),
            token: token.filter(|t| !t.is_empty()),
        }
    }

    fn auth(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        if let Some(ref tok) = self.token {
            req.bearer_auth(tok)
        } else {
            req
        }
    }

    pub async fn status(&self) -> Result<BridgeStatus> {
        let resp = self
            .auth(self.http.get(format!("{}/status", self.base_url)))
            .send()
            .await
            .context("failed to connect to engine bridge (is your SSH tunnel running?)")?;
        if !resp.status().is_success() {
            return Err(anyhow!("bridge /status returned {}", resp.status()));
        }
        resp.json().await.context("failed to parse bridge status")
    }

    pub async fn profiles(&self) -> Result<Vec<ContemptProfile>> {
        let resp = self
            .auth(self.http.get(format!("{}/profiles", self.base_url)))
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(anyhow!("bridge /profiles returned {}", resp.status()));
        }
        resp.json().await.context("failed to parse contempt profiles")
    }

    pub async fn set_contempt(&self, req: &UpdateContemptRequest) -> Result<ContemptProfile> {
        let resp = self
            .auth(self.http.post(format!("{}/lc0/contempt", self.base_url)))
            .json(req)
            .send()
            .await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("bridge /lc0/contempt failed ({status}): {text}"));
        }
        resp.json().await.context("failed to parse contempt response")
    }

    pub async fn analyze(&self, req: &AnalyzeRequest) -> Result<BridgeStatus> {
        let resp = self
            .auth(self.http.post(format!("{}/analyze", self.base_url)))
            .json(req)
            .send()
            .await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("bridge /analyze failed ({status}): {text}"));
        }
        resp.json().await.context("failed to parse analyze response")
    }

    pub async fn stop(&self) -> Result<BridgeStatus> {
        let resp = self
            .auth(self.http.post(format!("{}/stop", self.base_url)))
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(anyhow!("bridge /stop returned {}", resp.status()));
        }
        resp.json().await.context("failed to parse stop response")
    }

    pub async fn extend_session(&self, minutes: u64) -> Result<SessionTimerStatus> {
        let resp = self
            .auth(self.http.post(format!("{}/session/extend", self.base_url)))
            .json(&ExtendSessionRequest {
                minutes: Some(minutes),
            })
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(anyhow!("bridge /session/extend returned {}", resp.status()));
        }
        resp.json().await.context("failed to parse timer status")
    }

    pub async fn set_timer(&self, enabled: bool, minutes: Option<u64>) -> Result<SessionTimerStatus> {
        let resp = self
            .auth(self.http.post(format!("{}/session/timer", self.base_url)))
            .json(&SessionTimerRequest { enabled, minutes })
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(anyhow!("bridge /session/timer returned {}", resp.status()));
        }
        resp.json().await.context("failed to parse timer status")
    }

    pub async fn shutdown(&self, destroy_vast_instance: bool) -> Result<()> {
        let resp = self
            .auth(self.http.post(format!("{}/shutdown", self.base_url)))
            .json(&ShutdownRequest {
                destroy_vast_instance,
            })
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(anyhow!("bridge /shutdown returned {}", resp.status()));
        }
        Ok(())
    }

    /// Stream live WebSocket events from the engine bridge until Ctrl+C or server close.
    pub async fn stream_events(&self) -> Result<()> {
        let ws_base = if let Some(rest) = self.base_url.strip_prefix("https://") {
            format!("wss://{rest}")
        } else if let Some(rest) = self.base_url.strip_prefix("http://") {
            format!("ws://{rest}")
        } else {
            format!("ws://{}", self.base_url)
        };

        let ws_url = match &self.token {
            Some(tok) => format!("{ws_base}/ws?token={tok}"),
            None => format!("{ws_base}/ws"),
        };

        let (mut ws_stream, _) = connect_async(&ws_url)
            .await
            .with_context(|| format!("failed to open WebSocket at {ws_url}"))?;

        println!("Connected to {ws_url}. Press Ctrl+C to stop watching.\n");

        loop {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {
                    println!("\nDisconnected.");
                    break;
                }
                msg = ws_stream.next() => {
                    let Some(msg) = msg else { break };
                    match msg? {
                        Message::Text(text) => {
                            if let Ok(event) = serde_json::from_str::<BridgeEvent>(&text) {
                                print_event(&event);
                            }
                        }
                        Message::Close(_) => {
                            println!("Bridge closed WebSocket connection.");
                            break;
                        }
                        _ => {}
                    }
                }
            }
        }
        Ok(())
    }
}

fn print_event(event: &BridgeEvent) {
    match event {
        BridgeEvent::StatusSnapshot { status } => {
            println!(
                "[STATUS] SF={} ({}) | Lc0={} ({}) | Contempt={}",
                status.stockfish.name,
                if status.stockfish.available { "ready" } else { "unavailable" },
                status.lc0.name,
                if status.lc0.available { "ready" } else { "unavailable" },
                status.lc0_contempt.label
            );
        }
        BridgeEvent::EngineInfo { engine, info, .. } => {
            let depth = info
                .depth
                .map(|d| format!("d{d}"))
                .unwrap_or_else(|| "d?".to_string());
            let score = info
                .score
                .map(|s| s.format_display())
                .unwrap_or_else(|| "?".to_string());
            let nps = info
                .nps
                .map(|n| {
                    if n >= 1_000_000 {
                        format!("{:.2}Mn/s", n as f64 / 1_000_000.0)
                    } else if n >= 1_000 {
                        format!("{:.1}kn/s", n as f64 / 1_000.0)
                    } else {
                        format!("{n}n/s")
                    }
                })
                .unwrap_or_default();
            let wdl = info
                .wdl
                .map(|w| format!(" WDL {}/{}/{}", w.win, w.draw, w.loss))
                .unwrap_or_default();
            let pv: Vec<&str> = info.pv.iter().take(8).map(String::as_str).collect();
            println!(
                "[{:<9}] pv{} {:<4} {:>7} {:>9}{} | {}",
                engine.to_string().to_uppercase(),
                info.multipv,
                depth,
                score,
                nps,
                wdl,
                pv.join(" ")
            );
        }
        BridgeEvent::BestMove {
            engine,
            bestmove,
            ponder,
            ..
        } => {
            println!(
                "[{:<9}] BESTMOVE {} (ponder: {})",
                engine.to_string().to_uppercase(),
                bestmove,
                ponder.as_deref().unwrap_or("-")
            );
        }
        BridgeEvent::ContemptUpdated { profile } => {
            println!(
                "[CONTEMPT ] Switched Lc0 to {} (Mode={}, Elo={}, Contempt={}, Obj={:.2}, Draw={:.2})",
                profile.label,
                profile.contempt_mode,
                profile.wdl_calibration_elo,
                profile.contempt,
                profile.wdl_eval_objectivity,
                profile.draw_score
            );
        }
        BridgeEvent::SessionWarning {
            remaining_seconds,
            message,
            ..
        } => {
            println!("\n*** [WARNING: {remaining_seconds}s LEFT] {message} ***\n");
        }
        BridgeEvent::SessionExtended { timer } => {
            println!(
                "[SESSION  ] Timer updated: enabled={}, remaining={:?}s",
                timer.enabled, timer.remaining_seconds
            );
        }
        BridgeEvent::ShuttingDown { reason } => {
            println!("\n[SHUTDOWN ] Engine bridge shutting down: {reason}");
        }
        BridgeEvent::Error { engine, message } => {
            println!("[ERROR    ] ({:?}) {message}", engine);
        }
    }
}
