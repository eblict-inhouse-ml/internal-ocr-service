//! Per-job Server-Sent Events (ocr-jobs spec "Live job status stream",
//! design D7). The stream sends the job's current state on connect, then
//! each change, and closes after a terminal state. A comment line keeps idle
//! connections open; data events carry the [`JobView`] JSON.

use std::{convert::Infallible, time::Duration};

use axum::response::sse::{Event, KeepAlive, Sse};
use futures::Stream;
use tokio::sync::broadcast::error::RecvError;
use uuid::Uuid;

use super::{
    fanout,
    repo::{self, Job, Owner},
    view::JobView,
};
use crate::{
    app::AppState,
    error::{ApiError, ApiResult, ErrorCode},
};

/// Keep-alive comment interval; the job is also re-read at this pace as a
/// backstop for missed notices.
pub const KEEP_ALIVE: Duration = Duration::from_secs(15);

/// The SSE response for job `id`, if `owner` owns it (else 404 `JOB_NOT_FOUND`).
pub async fn stream(
    state: &AppState,
    owner: Owner,
    id: Uuid,
) -> ApiResult<Sse<impl Stream<Item = Result<Event, Infallible>>>> {
    stream_with(state, owner, id, KEEP_ALIVE).await
}

/// [`stream`] with a custom keep-alive interval (tests).
pub async fn stream_with(
    state: &AppState,
    owner: Owner,
    id: Uuid,
    keep_alive: Duration,
) -> ApiResult<Sse<impl Stream<Item = Result<Event, Infallible>>>> {
    // Subscribe before the first read, so no change can fall in between.
    let mut updates = state.job_updates.subscribe();
    let job = repo::get_owned(&state.db, id, owner)
        .await?
        .ok_or_else(|| ApiError::new(ErrorCode::JobNotFound))?;
    let db = state.db.clone();

    let events = async_stream::stream! {
        let mut last = job.updated_at;
        yield Ok(event(&job));
        if job.status.is_terminal() {
            return;
        }
        let mut resync = tokio::time::interval(keep_alive);
        resync.reset();
        loop {
            let reread = tokio::select! {
                received = updates.recv() => match received {
                    Ok(changed) => changed == id || changed == fanout::RESYNC,
                    Err(RecvError::Lagged(_)) => true,
                    Err(RecvError::Closed) => return,
                },
                _ = resync.tick() => true,
            };
            if !reread {
                continue;
            }
            match repo::get(&db, id).await {
                Ok(Some(job)) => {
                    if job.updated_at != last {
                        last = job.updated_at;
                        yield Ok(event(&job));
                    }
                    if job.status.is_terminal() {
                        return;
                    }
                }
                // Purged by retention while watched.
                Ok(None) => return,
                Err(err) => tracing::warn!(job = %id, error = %err, "cannot re-read job for its stream"),
            }
        }
    };
    Ok(Sse::new(events).keep_alive(KeepAlive::new().interval(keep_alive).text("keep-alive")))
}

fn event(job: &Job) -> Event {
    let data = serde_json::to_string(&JobView::from(job)).unwrap_or_else(|_| "{}".to_owned());
    Event::default().data(data)
}
