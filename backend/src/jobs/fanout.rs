//! Status fan-out across instances (design D7 "Fan-out to our SSE clients").
//!
//! Every committed job change runs `pg_notify('job_updates', <job id>)` in the
//! same statement ([`super::repo`]), so the notice is delivered only on commit
//! and carries no job data. Each instance holds one `LISTEN` connection and
//! forwards the IDs to an in-process broadcast channel; SSE handlers re-read
//! the row when their job's ID arrives.
//!
//! Notices sent while the listener is disconnected are lost, so after every
//! (re)connect the listener broadcasts [`RESYNC`], telling every subscriber to
//! re-read.

use std::time::Duration;

use sqlx::{postgres::PgListener, PgPool};
use tokio::{sync::broadcast, task::JoinHandle};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub const CHANNEL: &str = "job_updates";

/// Broadcast to everyone: re-read your job, a notice may have been missed.
pub const RESYNC: Uuid = Uuid::nil();

/// Pending notices per subscriber before it lags (a lagging subscriber re-reads).
const CAPACITY: usize = 1024;
const MAX_BACKOFF: Duration = Duration::from_secs(30);

/// The broadcast side of the fan-out, held in the app state.
pub fn channel() -> broadcast::Sender<Uuid> {
    broadcast::channel(CAPACITY).0
}

/// Connects the listener (one attempt, awaited, so it is listening when this
/// returns if the database is up), then keeps it running until `shutdown`,
/// reconnecting with backoff.
pub async fn start_listener(
    db: PgPool,
    updates: broadcast::Sender<Uuid>,
    shutdown: CancellationToken,
) -> JoinHandle<()> {
    let first = match connect(&db).await {
        Ok(listener) => Some(listener),
        Err(err) => {
            tracing::warn!(error = %err, "job update listener not connected yet; retrying");
            None
        }
    };
    tokio::spawn(run(db, updates, shutdown, first))
}

async fn connect(db: &PgPool) -> Result<PgListener, sqlx::Error> {
    let mut listener = PgListener::connect_with(db).await?;
    listener.listen(CHANNEL).await?;
    Ok(listener)
}

async fn run(
    db: PgPool,
    updates: broadcast::Sender<Uuid>,
    shutdown: CancellationToken,
    mut listener: Option<PgListener>,
) {
    let mut backoff = Duration::from_secs(1);
    loop {
        let mut current = match listener.take() {
            Some(l) => l,
            None => match connect(&db).await {
                Ok(l) => l,
                Err(err) => {
                    tracing::warn!(error = %err, "job update listener cannot connect");
                    tokio::select! {
                        () = shutdown.cancelled() => return,
                        () = tokio::time::sleep(backoff) => {}
                    }
                    backoff = (backoff * 2).min(MAX_BACKOFF);
                    continue;
                }
            },
        };
        backoff = Duration::from_secs(1);
        let _ = updates.send(RESYNC);
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return,
                received = current.try_recv() => match received {
                    Ok(Some(notice)) => {
                        if let Ok(id) = notice.payload().parse::<Uuid>() {
                            // No subscribers is fine.
                            let _ = updates.send(id);
                        }
                    }
                    // Connection lost; the next call reconnects. Anything sent
                    // in between is unknown.
                    Ok(None) => {
                        tracing::warn!("job update listener lost its connection");
                        let _ = updates.send(RESYNC);
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "job update listener failed; reconnecting");
                        break;
                    }
                },
            }
        }
    }
}
