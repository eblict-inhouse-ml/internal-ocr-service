//! Job tracking (design D7 "Tracker leasing", "Tracking strategy", "Status
//! mapping"; ocr-jobs spec "Job tracking survives restarts").
//!
//! Each instance leases active jobs (`processing`/`queued`) with
//! [`repo::claim`], renews the leases while it follows them, and lets them go
//! when a job ends or the lease is lost. A fresh job follows the gateway SSE
//! stream; `QUEUED`, a dropped stream, or a recovered job switch to progress
//! polling. A job not finished `OCR_MAX_TRACKING_SECS` after creation fails
//! with `GATEWAY_TIMEOUT`. The sweep also fails jobs stranded in `submitting`
//! by a crash mid-upload, and refreshes the `jobs_by_status` gauge.

use std::{
    collections::{HashMap, HashSet},
    panic::AssertUnwindSafe,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

use chrono::Utc;
use futures::FutureExt as _;
use rand::Rng as _;
use tokio::{task::JoinSet, time::MissedTickBehavior};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::repo::{self, Claimed, EventSource, JobError, JobStatus, Transition};
use crate::{app::AppState, config::Config, error::ErrorCode, gateway::Progress};

/// Timing and capacity knobs. [`TrackerSettings::from_config`] gives the
/// production values; tests shorten them.
#[derive(Debug, Clone)]
pub struct TrackerSettings {
    pub lease: Duration,
    pub renew_every: Duration,
    pub sweep_every: Duration,
    pub poll_interval: Duration,
    pub max_tracking: Duration,
    /// A `submitting` job older than this is failed as `GATEWAY_UPLOAD_UNCERTAIN`.
    pub stale_submitting_after: Duration,
    /// Jobs one instance follows at once.
    pub max_tracked: usize,
}

impl TrackerSettings {
    pub fn from_config(config: &Config) -> Self {
        Self {
            lease: Duration::from_secs(60),
            renew_every: Duration::from_secs(20),
            sweep_every: Duration::from_secs(15),
            poll_interval: config.limits.progress_poll_interval,
            max_tracking: config.limits.max_tracking,
            stale_submitting_after: config.gateway.upload_timeout + Duration::from_secs(60),
            max_tracked: 256,
        }
    }
}

/// Our status for an upstream value, plus the failure code for failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mapped {
    pub status: JobStatus,
    pub error: Option<ErrorCode>,
}

/// Upstream values that need no warning; anything else maps to `processing`
/// and is logged once.
const KNOWN_IN_PROGRESS: &[&str] = &["PDF_PROCESSING", "OCR_PROCESSING", "PROCESSING"];

/// Distinct unknown values remembered for warn-once logging (bounded, since
/// the values come from upstream).
const MAX_REMEMBERED_UNKNOWN: usize = 256;

/// The D7 mapping table.
pub fn map_upstream(value: &str) -> Mapped {
    let value = value.trim();
    let mapped = |status| Mapped {
        status,
        error: None,
    };
    match value {
        "OCR_SUCCESS" => mapped(JobStatus::Completed),
        "QUEUED" | "OCR_QUEUED" => mapped(JobStatus::Queued),
        "FAILED" | "ERROR" | "OCR_FAILURE" => failed(),
        v if v.ends_with("_FAILED") => failed(),
        v => {
            if !KNOWN_IN_PROGRESS.contains(&v) {
                warn_unknown_once(v);
            }
            mapped(JobStatus::Processing)
        }
    }
}

fn failed() -> Mapped {
    Mapped {
        status: JobStatus::Failed,
        error: Some(ErrorCode::GatewayOcrFailed),
    }
}

fn warn_unknown_once(value: &str) {
    static SEEN: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    let seen = SEEN.get_or_init(Default::default);
    let Ok(mut seen) = seen.lock() else { return };
    if seen.len() < MAX_REMEMBERED_UNKNOWN && seen.insert(value.to_owned()) {
        let shown: String = value.chars().take(64).collect();
        tracing::warn!(upstream_status = %shown, "unknown upstream status; treating it as processing");
    }
}

/// The transition for an upstream value seen on `source`.
pub fn transition_for(value: &str, source: EventSource) -> Transition {
    let mapped = map_upstream(value);
    let mut t = match mapped.error {
        Some(code) => Transition::failed(JobError::new(code), source, Utc::now()),
        None => Transition::new(mapped.status, source, Utc::now()),
    };
    t.upstream_status = Some(value.to_owned());
    t
}

/// The tracker of one service instance.
pub struct Tracker {
    state: AppState,
    instance: String,
    settings: TrackerSettings,
}

impl Tracker {
    pub fn new(state: AppState, settings: TrackerSettings) -> Arc<Self> {
        let host = std::env::var("HOSTNAME").unwrap_or_else(|_| "ocr".into());
        let host: String = host
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(32)
            .collect();
        Arc::new(Self {
            state,
            instance: format!("{host}-{}", Uuid::now_v7().simple()),
            settings,
        })
    }

    /// The lease owner name of this instance.
    pub fn instance(&self) -> &str {
        &self.instance
    }

    /// Runs until `shutdown`, then stops following jobs and frees their
    /// leases. Aborting the returned task instead (a crash) keeps the leases
    /// until they expire.
    pub fn spawn(self: &Arc<Self>, shutdown: CancellationToken) -> tokio::task::JoinHandle<()> {
        tokio::spawn(self.clone().run(shutdown))
    }

    async fn run(self: Arc<Self>, shutdown: CancellationToken) {
        let mut jobs: JoinSet<Uuid> = JoinSet::new();
        let mut active: HashMap<Uuid, CancellationToken> = HashMap::new();
        let mut sweep = tokio::time::interval(self.settings.sweep_every);
        sweep.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut renew = tokio::time::interval(self.settings.renew_every);
        renew.set_missed_tick_behavior(MissedTickBehavior::Delay);
        renew.reset();

        loop {
            tokio::select! {
                () = shutdown.cancelled() => break,
                _ = sweep.tick() => self.sweep(&mut jobs, &mut active).await,
                () = self.state.tracker_wake.notified() => self.claim(&mut jobs, &mut active).await,
                _ = renew.tick() => self.renew(&mut active).await,
                Some(done) = jobs.join_next(), if !jobs.is_empty() => {
                    if let Ok(id) = done {
                        active.remove(&id);
                    }
                }
            }
        }

        for token in active.values() {
            token.cancel();
        }
        while jobs.join_next().await.is_some() {}
        match repo::release_leases(&self.state.db, &self.instance).await {
            Ok(released) => tracing::info!(released, "tracker stopped"),
            Err(err) => tracing::warn!(error = %err, "tracker stopped; leases not released"),
        }
    }

    async fn sweep(
        self: &Arc<Self>,
        jobs: &mut JoinSet<Uuid>,
        active: &mut HashMap<Uuid, CancellationToken>,
    ) {
        self.claim(jobs, active).await;
        self.fail_stale_submissions().await;
        self.update_gauges().await;
    }

    async fn claim(
        self: &Arc<Self>,
        jobs: &mut JoinSet<Uuid>,
        active: &mut HashMap<Uuid, CancellationToken>,
    ) {
        let room = self.settings.max_tracked.saturating_sub(active.len());
        if room == 0 {
            return;
        }
        let limit = i64::try_from(room).unwrap_or(i64::MAX);
        let claimed =
            match repo::claim(&self.state.db, &self.instance, self.settings.lease, limit).await {
                Ok(claimed) => claimed,
                Err(err) => {
                    tracing::warn!(error = %err, "cannot claim jobs to track");
                    return;
                }
            };
        for job in claimed {
            // Re-claimed after our own lease lapsed: the existing task goes on.
            if active.contains_key(&job.id) {
                continue;
            }
            let id = job.id;
            let token = CancellationToken::new();
            active.insert(id, token.clone());
            let this = self.clone();
            jobs.spawn(async move {
                let tracked = AssertUnwindSafe(this.track(job, token))
                    .catch_unwind()
                    .await;
                if tracked.is_err() {
                    tracing::error!(job = %id, "job tracking task panicked");
                }
                id
            });
        }
    }

    async fn renew(&self, active: &mut HashMap<Uuid, CancellationToken>) {
        if active.is_empty() {
            return;
        }
        let ids: Vec<Uuid> = active.keys().copied().collect();
        let held =
            match repo::renew_leases(&self.state.db, &self.instance, &ids, self.settings.lease)
                .await
            {
                Ok(held) => held.into_iter().collect::<HashSet<_>>(),
                Err(err) => {
                    tracing::warn!(error = %err, "cannot renew job leases");
                    return;
                }
            };
        active.retain(|id, token| {
            let keep = held.contains(id);
            if !keep {
                tracing::info!(job = %id, "lease lost or job finished; stop tracking");
                token.cancel();
            }
            keep
        });
    }

    async fn fail_stale_submissions(&self) {
        let stale = match repo::stale_submitting(
            &self.state.db,
            self.settings.stale_submitting_after,
        )
        .await
        {
            Ok(stale) => stale,
            Err(err) => {
                tracing::warn!(error = %err, "cannot look for stale submissions");
                return;
            }
        };
        for id in stale {
            let t = Transition::failed(
                JobError::new(ErrorCode::GatewayUploadUncertain),
                EventSource::System,
                Utc::now(),
            );
            if self.apply(id, &t).await.is_some() {
                tracing::warn!(job = %id, "submission interrupted mid-upload; job failed");
            }
        }
    }

    async fn update_gauges(&self) {
        let Ok(counts) = repo::count_by_status(&self.state.db).await else {
            return;
        };
        let counts: HashMap<_, _> = counts.into_iter().collect();
        for status in JobStatus::ALL {
            #[allow(clippy::cast_precision_loss)]
            let n = counts.get(&status).copied().unwrap_or(0) as f64;
            metrics::gauge!("jobs_by_status", "status" => status.as_str()).set(n);
        }
    }

    /// Follows one job until it is terminal, the deadline passes, or `cancel`.
    async fn track(self: Arc<Self>, job: Claimed, cancel: CancellationToken) {
        let max =
            chrono::Duration::from_std(self.settings.max_tracking).unwrap_or(chrono::Duration::MAX);
        let remaining = (job.created_at + max - Utc::now())
            .to_std()
            .unwrap_or(Duration::ZERO);
        tracing::debug!(job = %job.id, recovered = job.recovered, "tracking job");
        tokio::select! {
            () = cancel.cancelled() => {}
            () = self.follow(&job) => {}
            () = tokio::time::sleep(remaining) => {
                let t = Transition::failed(
                    JobError::new(ErrorCode::GatewayTimeout),
                    EventSource::System,
                    Utc::now(),
                );
                if self.apply(job.id, &t).await.is_some() {
                    tracing::warn!(job = %job.id, "tracking timed out");
                }
            }
        }
    }

    async fn follow(&self, job: &Claimed) {
        let mut status = job.status;
        if !job.recovered && status == JobStatus::Processing {
            match self.follow_stream(job).await {
                Next::Done => return,
                Next::Poll(latest) => status = latest.unwrap_or(status),
            }
        }
        self.poll(job, status).await;
    }

    async fn follow_stream(&self, job: &Claimed) -> Next {
        let mut stream = match self
            .state
            .gateway
            .status_stream(&job.trace_id, job.project_id.as_deref(), job.handwritten)
            .await
        {
            Ok(stream) => stream,
            Err(err) => {
                tracing::info!(job = %job.id, error = %err, "status stream unavailable; polling");
                return Next::Poll(None);
            }
        };
        let mut latest = None;
        while let Some(item) = stream.next_status().await {
            let value = match item {
                Ok(value) => value,
                Err(err) => {
                    tracing::info!(job = %job.id, error = %err, "status stream failed; polling");
                    return Next::Poll(latest);
                }
            };
            let t = transition_for(&value, EventSource::Sse);
            let Some(status) = self.apply(job.id, &t).await else {
                return Next::Done;
            };
            if status.is_terminal() {
                return Next::Done;
            }
            latest = Some(status);
            if status == JobStatus::Queued {
                return Next::Poll(latest);
            }
        }
        tracing::info!(job = %job.id, "status stream ended before a final status; polling");
        Next::Poll(latest)
    }

    async fn poll(&self, job: &Claimed, mut status: JobStatus) {
        loop {
            match self
                .state
                .gateway
                .progress(&job.trace_id, job.project_id.as_deref())
                .await
            {
                Ok(progress) => {
                    let t = progress_transition(&progress, status);
                    match self.apply(job.id, &t).await {
                        Some(latest) if latest.is_terminal() => return,
                        Some(latest) => status = latest,
                        None => return,
                    }
                }
                // The client already retried; the next poll is a new call.
                Err(err) => tracing::info!(job = %job.id, error = %err, "progress poll failed"),
            }
            tokio::time::sleep(jittered(self.settings.poll_interval)).await;
        }
    }

    /// Applies `t` and returns the job's status afterwards, or `None` when the
    /// job is gone or cannot be read (tracking stops; a sweep retries later).
    async fn apply(&self, id: Uuid, t: &Transition) -> Option<JobStatus> {
        match repo::apply_transition(&self.state.db, id, t).await {
            Ok(true) => Some(t.status),
            // Ignored: terminal already, or an older event. Report what is stored.
            Ok(false) => match repo::get(&self.state.db, id).await {
                Ok(job) => job.map(|j| j.status),
                Err(err) => {
                    tracing::warn!(job = %id, error = %err, "cannot read job");
                    None
                }
            },
            Err(err) => {
                tracing::warn!(job = %id, error = %err, "cannot record job status");
                None
            }
        }
    }
}

enum Next {
    Done,
    /// Continue by polling; carries the last status applied from the stream.
    Poll(Option<JobStatus>),
}

/// A progress poll as a transition: the upstream `status` maps as usual; with
/// none, the job keeps `current`.
fn progress_transition(progress: &Progress, current: JobStatus) -> Transition {
    let mut t = match progress.status.as_deref() {
        Some(value) => transition_for(value, EventSource::Progress),
        None => Transition::new(current, EventSource::Progress, Utc::now()),
    };
    t.progress = Some(progress.clone());
    t
}

/// `interval` ±20 %.
fn jittered(interval: Duration) -> Duration {
    interval.mul_f64(rand::thread_rng().gen_range(0.8..=1.2))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mapping_table() {
        let cases = [
            ("OCR_SUCCESS", JobStatus::Completed),
            ("QUEUED", JobStatus::Queued),
            ("OCR_QUEUED", JobStatus::Queued),
            ("PDF_PROCESSING", JobStatus::Processing),
            ("OCR_PROCESSING", JobStatus::Processing),
            ("SOMETHING_NEW", JobStatus::Processing),
            ("", JobStatus::Processing),
            (" OCR_SUCCESS\n", JobStatus::Completed),
        ];
        for (value, status) in cases {
            assert_eq!(
                map_upstream(value),
                Mapped {
                    status,
                    error: None
                },
                "{value:?}"
            );
        }
        for value in ["FAILED", "ERROR", "OCR_FAILURE", "PDF_FAILED", "OCR_FAILED"] {
            assert_eq!(map_upstream(value), failed(), "{value}");
        }
        assert_eq!(failed().error, Some(ErrorCode::GatewayOcrFailed));
    }

    #[test]
    fn transitions_keep_the_raw_value() {
        let t = transition_for("PDF_FAILED", EventSource::Sse);
        assert_eq!(t.status, JobStatus::Failed);
        assert_eq!(t.upstream_status.as_deref(), Some("PDF_FAILED"));
        assert_eq!(t.error.unwrap().code, ErrorCode::GatewayOcrFailed);
    }

    #[test]
    fn progress_without_status_keeps_the_current_one() {
        let p = Progress {
            processed_pages: Some(3),
            total_pages: Some(10),
            ..Progress::default()
        };
        let t = progress_transition(&p, JobStatus::Queued);
        assert_eq!(t.status, JobStatus::Queued);
        assert_eq!(t.source, EventSource::Progress);
        assert_eq!(t.progress.unwrap().processed_pages, Some(3));
    }

    #[test]
    fn jitter_stays_within_twenty_percent() {
        let base = Duration::from_secs(10);
        for _ in 0..1000 {
            let d = jittered(base);
            assert!(
                d >= Duration::from_secs(8) && d <= Duration::from_secs(12),
                "{d:?}"
            );
        }
    }
}
