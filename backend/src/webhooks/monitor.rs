//! Delivery monitoring (gateway-webhooks spec "Delivery status monitoring"):
//! poll the gateway's delivery listing, expose per-status gauges, warn about
//! deliveries that gave up, and cache the latest listing for admins.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use chrono::{DateTime, Utc};
use serde::Serialize;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

use crate::{app::AppState, gateway::WebhookDelivery};

/// Deliveries fetched per poll.
pub const PAGE_SIZE: u32 = 20;
/// Statuses that always have a gauge, so alerts can rely on the series existing.
const ALWAYS: [&str; 2] = ["EXHAUSTED", "FAILED"];
const MAX_REMEMBERED: usize = 1000;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub fetched_at: DateTime<Utc>,
    pub deliveries: Vec<WebhookDelivery>,
    /// Set when the latest poll failed; the deliveries are then from an earlier poll.
    pub error: Option<&'static str>,
}

pub type Cache = Arc<RwLock<Option<Snapshot>>>;

/// Remembers what earlier polls saw, so a delivery is warned about once and
/// statuses that vanish from the listing drop back to zero.
#[derive(Default)]
pub struct Monitor {
    exhausted: HashSet<String>,
    statuses: HashSet<String>,
}

impl Monitor {
    /// One poll: updates the gauges, logs newly exhausted deliveries, stores
    /// the snapshot. Returns whether the gateway answered.
    pub async fn poll(&mut self, state: &AppState) -> bool {
        let result = state.gateway.webhook_deliveries(0, PAGE_SIZE).await;
        let mut cache = state.webhook_deliveries.write().await;
        let deliveries = match result {
            Ok(d) => d,
            Err(err) => {
                tracing::warn!(error = %err, "cannot fetch webhook deliveries");
                match cache.as_mut() {
                    Some(snap) => snap.error = Some("GATEWAY_UNAVAILABLE"),
                    None => {
                        *cache = Some(Snapshot {
                            fetched_at: Utc::now(),
                            deliveries: Vec::new(),
                            error: Some("GATEWAY_UNAVAILABLE"),
                        });
                    }
                }
                return false;
            }
        };

        let mut counts: HashMap<String, f64> =
            ALWAYS.iter().map(|s| ((*s).to_owned(), 0.0)).collect();
        for d in &deliveries {
            *counts.entry(d.status.to_uppercase()).or_default() += 1.0;
            if d.status.eq_ignore_ascii_case("EXHAUSTED")
                && self.exhausted.len() < MAX_REMEMBERED
                && self.exhausted.insert(d.event_id.clone())
            {
                tracing::warn!(
                    event_id = %d.event_id,
                    attempts = ?d.attempt_count,
                    "webhook delivery exhausted: the gateway gave up"
                );
            }
        }
        for old in &self.statuses {
            counts.entry(old.clone()).or_insert(0.0);
        }
        self.statuses = counts.keys().cloned().collect();
        for (status, n) in counts {
            metrics::gauge!("webhook_deliveries", "status" => status).set(n);
        }
        *cache = Some(Snapshot {
            fetched_at: Utc::now(),
            deliveries,
            error: None,
        });
        true
    }
}

pub fn spawn(state: AppState, shutdown: CancellationToken) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut monitor = Monitor::default();
        let period = state.config.webhook.delivery_poll_interval;
        loop {
            monitor.poll(&state).await;
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = tokio::time::sleep(period) => {}
            }
        }
    })
}
