//! Applies stored webhook events to jobs (gateway-webhooks spec "Order-independent
//! job updates", "Idempotent event handling").
//!
//! The job is found by `payload.traceId`, falling back to `payload.taskId`.
//! The event's status goes through the D7 mapping and the same guarded
//! transition as SSE and polling, ordered by the event's `occurredAt`: an
//! older event never overwrites a newer state and a terminal job never changes.

use std::time::Duration;

use chrono::{DateTime, TimeZone as _, Utc};
use serde_json::Value;
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    app::AppState,
    jobs::{
        repo::{self, EventSource},
        tracker::transition_for,
    },
};

pub const SWEEP_EVERY: Duration = Duration::from_secs(30);
const BATCH: i64 = 50;

/// RFC 3339 text, or Unix seconds / milliseconds.
pub fn parse_time(v: &Value) -> Option<DateTime<Utc>> {
    match v {
        Value::String(s) => DateTime::parse_from_rfc3339(s.trim())
            .ok()
            .map(|t| t.with_timezone(&Utc)),
        Value::Number(n) => {
            let n = n.as_i64()?;
            if n > 100_000_000_000 {
                Utc.timestamp_millis_opt(n).single()
            } else {
                Utc.timestamp_opt(n, 0).single()
            }
        }
        _ => None,
    }
}

fn trace_of(payload: &Value) -> Option<&str> {
    ["traceId", "taskId"]
        .iter()
        .find_map(|k| payload.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .filter(|t| !t.is_empty())
}

#[derive(sqlx::FromRow)]
struct Pending {
    event_id: String,
    r#type: Option<String>,
    occurred_at: Option<DateTime<Utc>>,
    payload: Value,
    received_at: DateTime<Utc>,
}

/// Processes up to one batch of unprocessed events; returns how many.
pub async fn process_batch(db: &PgPool) -> Result<usize, sqlx::Error> {
    let mut tx = db.begin().await?;
    let pending: Vec<Pending> = sqlx::query_as(
        "SELECT event_id, type, occurred_at, payload, received_at FROM webhook_events
          WHERE processed_at IS NULL ORDER BY received_at
          LIMIT $1 FOR UPDATE SKIP LOCKED",
    )
    .bind(BATCH)
    .fetch_all(&mut *tx)
    .await?;
    for event in &pending {
        let outcome = apply(&mut tx, event).await?;
        sqlx::query(
            "UPDATE webhook_events SET processed_at = now(), outcome = $2 WHERE event_id = $1",
        )
        .bind(&event.event_id)
        .bind(outcome)
        .execute(&mut *tx)
        .await?;
        metrics::counter!("webhook_events_total", "outcome" => outcome).increment(1);
    }
    tx.commit().await?;
    Ok(pending.len())
}

async fn apply(tx: &mut sqlx::PgConnection, e: &Pending) -> Result<&'static str, sqlx::Error> {
    let (Some(trace), Some(kind)) = (trace_of(&e.payload), e.r#type.as_deref()) else {
        return Ok("invalid");
    };
    let job: Option<Uuid> = sqlx::query_scalar("SELECT id FROM jobs WHERE upstream_trace_id = $1")
        .bind(trace)
        .fetch_optional(&mut *tx)
        .await?;
    let Some(job) = job else {
        return Ok("unmatched");
    };
    let mut t = transition_for(kind, EventSource::Webhook);
    t.occurred_at = e.occurred_at.unwrap_or(e.received_at);
    Ok(if repo::apply_transition(&mut *tx, job, &t).await? {
        "applied"
    } else {
        "ignored"
    })
}

/// Runs the processor until `shutdown`: on every new event, and every 30 s as a sweep.
pub fn spawn(state: AppState, shutdown: CancellationToken) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            loop {
                match process_batch(&state.db).await {
                    Ok(n) if n as i64 >= BATCH => continue,
                    Ok(_) => break,
                    Err(err) => {
                        tracing::warn!(error = %err, "cannot process webhook events");
                        break;
                    }
                }
            }
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = state.webhook_wake.notified() => {}
                () = tokio::time::sleep(SWEEP_EVERY) => {}
            }
        }
    })
}
