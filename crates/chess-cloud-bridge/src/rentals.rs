//! Ends cloud rentals when Talon closes, and finishes that later if the provider did not answer.
use crate::routes::{spawn_instance_timer, AppState};
use crate::vast::{self, DestroyOutcome, DestroyRetryConfig, EndAction, ManagedMode};
use anyhow::Result;
use chess_cloud_core::{BridgeEvent, VastInstance};
use chrono::Utc;
use futures_util::future::join_all;
use serde_json::{json, Value};
use std::time::Duration;
use tracing::{info, warn};

/// Asks the provider to end one rental and records the result. A rental that could not be ended
/// stays on record, so it is tried again and never forgotten.
pub async fn end(
    state: &AppState,
    api_base: Option<&str>,
    id: u64,
    action: EndAction,
    retry: DestroyRetryConfig,
) -> Result<()> {
    let result = match vast::load_api_key(state.vast_api_key.as_deref(), &state.mywork_dir) {
        Some(key) => {
            let base = api_base.unwrap_or(vast::VAST_API_BASE);
            vast::end_instance_at(base, &key, id, action, retry).await
        }
        None => Err(anyhow::anyhow!("the Vast.ai API key is missing")),
    };
    let mut t = state.vast_tunnel.lock().await;
    t.in_flight_ops.remove(&id);
    if result.is_ok() && t.instance_id == Some(id) {
        t.disconnect().await;
    }
    match (result, action) {
        (Ok(DestroyOutcome::Destroyed(_)), EndAction::Stop) => {
            t.mark_stopped_saved(id, &state.data_dir)
        }
        (Ok(DestroyOutcome::AlreadyAbsent), _) => t.confirm_gone(id, &state.data_dir),
        (Ok(_), _) => t.confirm_destroyed(id, &state.data_dir),
        (Err(err), _) => {
            warn!(instance_id = id, ?action, error = %err, "Cloud rental not ended; will retry");
            t.mark_end_failed(id, action, err.to_string(), &state.data_dir);
            return Err(err);
        }
    }
    info!(instance_id = id, ?action, "Cloud rental ended");
    Ok(())
}

/// Brings the records up to date with boxes that ended themselves: forgets those that are gone,
/// and notes those that stopped.
pub async fn catch_up(state: &AppState, api_base: &str, api_key: &str, listed: &[VastInstance]) {
    let recent = Utc::now() - chrono::Duration::minutes(2); // May not be listed yet.
    let missing: Vec<u64> = {
        let mut t = state.vast_tunnel.lock().await;
        for box_ in listed.iter().filter(|i| i.intended_status.as_deref() == Some("stopped")) {
            if t.managed.get(&box_.id).is_some_and(|r| r.updated_at < recent) {
                t.stopped_itself(box_.id, &state.data_dir);
            }
        }
        let old = t.managed.values().filter(|r| r.updated_at < recent && !t.in_flight_ops.contains(&r.id));
        old.map(|r| r.id).filter(|id| !listed.iter().any(|i| i.id == *id)).collect()
    };
    for id in missing {
        if vast::is_gone(api_base, api_key, id).await {
            info!(instance_id = id, "Cloud rental no longer exists");
            let mut t = state.vast_tunnel.lock().await;
            t.confirm_gone(id, &state.data_dir);
            if t.instance_id == Some(id) {
                t.disconnect().await;
            }
        }
    }
}

/// Runs after the server has stopped. Every rental is first written down as due to end, so the
/// next start finishes the job even if this process is cut short.
pub async fn end_all_on_close(state: &AppState, api_base: Option<&str>, retry: DestroyRetryConfig) {
    let chosen = vast::on_close_action(&state.data_dir);
    let due = {
        let mut t = state.vast_tunnel.lock().await;
        t.disconnect().await;
        let due = t.mark_due_on_close(chosen, &state.data_dir);
        t.in_flight_ops.extend(due.iter().map(|(id, _)| *id));
        due
    };
    // Together, so several rentals take no longer than one.
    join_all(due.into_iter().map(|(id, action)| end(state, api_base, id, action, retry))).await;
}

/// Only new rentals: those that already failed have had their time.
pub async fn end_late_launches(state: &AppState) {
    let new = state.vast_tunnel.lock().await.managed.values().any(|r| {
        r.ends_on_close() && !r.pending_destroy && !r.pending_stop
    });
    if new {
        let once = DestroyRetryConfig { max_attempts: 1, ..Default::default() };
        end_all_on_close(state, None, once).await;
    }
}

/// Reads the rentals of earlier sessions back in, before the page can ask about them.
pub async fn restore(state: &AppState) {
    let ledger = vast::load_lifecycle_ledger(&state.data_dir);
    let mut t = state.vast_tunnel.lock().await;
    for rec in ledger.instances {
        t.managed.entry(rec.id).or_insert(rec);
    }
}

/// Ends restored rentals that are due, and watches the time limit of the others.
pub async fn resume(state: AppState) {
    // Startup comes first.
    tokio::time::sleep(Duration::from_millis(800)).await;
    let chosen = vast::on_close_action(&state.data_dir);
    let (mut due, mut watched) = (Vec::new(), Vec::new());
    {
        let mut t = state.vast_tunnel.lock().await;
        let now = Utc::now();
        let found: Vec<_> = t.managed.values().map(|r| (r.id, r.due(now, chosen), r.mode)).collect();
        for (id, action, mode) in found {
            match action {
                Some(action) if t.in_flight_ops.insert(id) => due.push((id, action)),
                None if mode == ManagedMode::Auto => watched.push(id),
                _ => {}
            }
        }
    }
    for id in watched {
        spawn_instance_timer(state.clone(), id);
    }
    join_all(due.into_iter().map(|(id, action)| {
        let state = &state;
        async move {
            if let Err(err) = end(state, None, id, action, DestroyRetryConfig::default()).await {
                let _ = state.events.send(BridgeEvent::Error {
                    engine: None,
                    message: format!("Cloud rental #{id} could not be ended yet: {err}"),
                });
                spawn_instance_timer(state.clone(), id); // Keeps trying.
            }
        }
    }))
    .await;
}

/// Tells a page that just connected which rentals are on. None when there is nothing to say.
pub async fn notice(state: &AppState) -> Option<Value> {
    let t = state.vast_tunnel.lock().await;
    let (mut undecided, mut on, mut left_on, mut pending) = (vec![], vec![], vec![], vec![]);
    for rec in t.managed.values() {
        if rec.pending_destroy || rec.pending_stop {
            pending.push(rec.id);
        } else if rec.mode == ManagedMode::StoppedSaved {
            continue;
        } else if rec.ends_on_close() {
            on.push(rec.id);
        } else if rec.leave_on.is_none() {
            undecided.push(rec.id);
        } else {
            left_on.push(rec.id);
        }
    }
    if undecided.is_empty() && on.is_empty() && left_on.is_empty() && pending.is_empty() {
        return None;
    }
    Some(json!({
        "event": "cloud_rentals",
        "on_close": vast::on_close_action(&state.data_dir),
        "silence_minutes": vast::silence_minutes(&state.data_dir),
        "undecided": undecided,
        "on": on,
        "left_on": left_on,
        "pending": pending,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{extract::Path, routing::get, Router};

    #[tokio::test]
    async fn forgets_only_what_the_provider_says_is_gone() {
        let tmp = std::env::temp_dir().join(format!("talon_gone_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let state = crate::routes::phase8_tests::make_test_state(&tmp);
        let app = Router::new().route(
            "/instances/{id}/",
            get(|Path(id): Path<u64>| async move {
                match id {
                    1 => r#"{"instances": null}"#,
                    2 => r#"{"instances": {"id": 2}}"#, // Missing from the list by mistake.
                    _ => r#"{"error": "busy"}"#,
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        {
            let mut t = state.vast_tunnel.lock().await;
            for id in 1..=5 {
                t.register_rented(id, None, &tmp);
                t.managed.get_mut(&id).unwrap().updated_at = Utc::now() - chrono::Duration::hours(1);
            }
            t.managed.get_mut(&5).unwrap().updated_at = Utc::now(); // Just rented.
        }
        let listed: Vec<VastInstance> = serde_json::from_value(json!([
            { "id": 4, "intended_status": "stopped" },
        ]))
        .unwrap();
        catch_up(&state, &base, "key", &listed).await;
        // Meant to be destroyed, so it stays due for that.
        assert_eq!(state.vast_tunnel.lock().await.managed[&4].mode, ManagedMode::Manual);
        std::fs::write(tmp.join("desktop_settings.json"), r#"{"cloud_on_close":"stop"}"#).unwrap();
        catch_up(&state, &base, "key", &listed).await;
        assert_eq!(state.vast_tunnel.lock().await.managed[&4].mode, ManagedMode::StoppedSaved);
        let t = state.vast_tunnel.lock().await;
        let mut left: Vec<u64> = t.managed.keys().copied().collect();
        left.sort();
        assert_eq!((left, t.ended.clone()), (vec![2, 3, 4, 5], vec![1]));
        assert!(!vast::load_lifecycle_ledger(&tmp).instances.iter().any(|r| r.id == 1));
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
