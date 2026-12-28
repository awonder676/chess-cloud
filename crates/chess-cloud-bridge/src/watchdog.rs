use chess_cloud_core::{BridgeEvent, SessionTimerStatus};
use chrono::{DateTime, Duration, Utc};
use std::sync::Arc;
use tokio::sync::{broadcast, Mutex, Notify};
use tracing::{info, warn};

#[derive(Debug)]
struct WatchdogInner {
    enabled: bool,
    expires_at: Option<DateTime<Utc>>,
    warning_lead_seconds: u64,
    last_warning_sent_at: Option<DateTime<Utc>>,
    shutdown_reason: Option<String>,
}

/// Manages the auto-shutdown timer (default 60m) with a 5-minute warning lead
/// and manual extend / toggle / shutdown controls.
#[derive(Clone)]
pub struct SessionWatchdog {
    inner: Arc<Mutex<WatchdogInner>>,
    shutdown_notify: Arc<Notify>,
    events: broadcast::Sender<BridgeEvent>,
}

impl SessionWatchdog {
    pub fn new(
        auto_shutdown_minutes: u64,
        warning_lead_minutes: u64,
        events: broadcast::Sender<BridgeEvent>,
    ) -> Self {
        let enabled = auto_shutdown_minutes > 0;
        let expires_at = if enabled {
            Some(Utc::now() + Duration::minutes(auto_shutdown_minutes as i64))
        } else {
            None
        };

        let inner = WatchdogInner {
            enabled,
            expires_at,
            warning_lead_seconds: warning_lead_minutes * 60,
            last_warning_sent_at: None,
            shutdown_reason: None,
        };

        Self {
            inner: Arc::new(Mutex::new(inner)),
            shutdown_notify: Arc::new(Notify::new()),
            events,
        }
    }

    pub async fn status(&self) -> SessionTimerStatus {
        let guard = self.inner.lock().await;
        Self::build_status(&guard, Utc::now())
    }

    fn build_status(guard: &WatchdogInner, now: DateTime<Utc>) -> SessionTimerStatus {
        let remaining_seconds = guard
            .expires_at
            .map(|exp| (exp - now).num_seconds().max(0));
        let warning_active = guard.enabled
            && remaining_seconds
                .map(|rem| rem <= guard.warning_lead_seconds as i64)
                .unwrap_or(false);

        SessionTimerStatus {
            enabled: guard.enabled,
            expires_at: guard.expires_at,
            remaining_seconds,
            warning_lead_seconds: guard.warning_lead_seconds,
            warning_active,
        }
    }

    /// Extend the current timer by `minutes` (from `max(now, expires_at)`).
    pub async fn extend(&self, minutes: u64) -> SessionTimerStatus {
        let mut guard = self.inner.lock().await;
        let now = Utc::now();
        let base = guard
            .expires_at
            .filter(|exp| *exp > now)
            .unwrap_or(now);
        guard.enabled = true;
        guard.expires_at = Some(base + Duration::minutes(minutes as i64));
        guard.last_warning_sent_at = None;
        let status = Self::build_status(&guard, now);
        info!(minutes, expires_at = ?status.expires_at, "Session auto-shutdown extended");
        let _ = self.events.send(BridgeEvent::SessionExtended {
            timer: status.clone(),
        });
        status
    }

    /// Enable or disable the auto-shutdown timer.
    pub async fn set_timer(&self, enabled: bool, minutes: Option<u64>) -> SessionTimerStatus {
        let mut guard = self.inner.lock().await;
        let now = Utc::now();
        guard.enabled = enabled;
        guard.last_warning_sent_at = None;
        if enabled {
            let mins = minutes.unwrap_or(60);
            guard.expires_at = Some(now + Duration::minutes(mins as i64));
        } else {
            guard.expires_at = None;
        }
        let status = Self::build_status(&guard, now);
        info!(enabled, expires_at = ?status.expires_at, "Session timer updated");
        let _ = self.events.send(BridgeEvent::SessionExtended {
            timer: status.clone(),
        });
        status
    }

    /// Trigger immediate shutdown.
    pub async fn trigger_shutdown(&self, reason: impl Into<String>) {
        let reason = reason.into();
        let mut guard = self.inner.lock().await;
        if guard.shutdown_reason.is_none() {
            guard.shutdown_reason = Some(reason.clone());
            let _ = self.events.send(BridgeEvent::ShuttingDown { reason });
            self.shutdown_notify.notify_waiters();
        }
    }

    pub async fn wait_for_shutdown(&self) -> String {
        loop {
            if let Some(reason) = self.inner.lock().await.shutdown_reason.clone() {
                return reason;
            }
            self.shutdown_notify.notified().await;
        }
    }

    /// Background tick loop that emits 5-minute warnings and triggers shutdown on expiry.
    pub fn spawn_monitor(self) {
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(5));
            loop {
                interval.tick().await;
                let now = Utc::now();
                let mut should_shutdown = false;
                let mut warning_event: Option<BridgeEvent> = None;

                {
                    let mut guard = self.inner.lock().await;
                    if !guard.enabled {
                        continue;
                    }
                    let Some(expires_at) = guard.expires_at else {
                        continue;
                    };
                    let remaining = (expires_at - now).num_seconds();
                    if remaining <= 0 {
                        should_shutdown = true;
                    } else if remaining <= guard.warning_lead_seconds as i64 {
                        let send_now = guard
                            .last_warning_sent_at
                            .map(|last| (now - last).num_seconds() >= 30)
                            .unwrap_or(true);
                        if send_now {
                            guard.last_warning_sent_at = Some(now);
                            let mins = remaining / 60;
                            let secs = remaining % 60;
                            warning_event = Some(BridgeEvent::SessionWarning {
                                remaining_seconds: remaining,
                                expires_at,
                                message: format!(
                                    "Auto-shutdown in {mins}m {secs:02}s. Call POST /session/extend to keep analyzing."
                                ),
                            });
                        }
                    }
                }

                if let Some(evt) = warning_event {
                    warn!("Broadcasting auto-shutdown warning");
                    let _ = self.events.send(evt);
                }

                if should_shutdown {
                    warn!("Auto-shutdown timer expired; shutting down instance");
                    self.trigger_shutdown("Auto-shutdown timer expired").await;
                    break;
                }
            }
        });
    }
}
