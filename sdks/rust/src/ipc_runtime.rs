//! Where the SDK's engine connection is scheduled.
//!
//! acton-reactive runs an `IpcClient`'s reader and writer on its own executor.
//! A primitive is a Tokio program, so none of its threads is inside an Acton
//! runtime, and a connect from one of them would land on Acton's process-wide
//! pool: one worker per core for a single socket, each event handed from
//! thread to thread.
//!
//! The SDK gives each connection a current-thread Acton runtime of its own
//! instead, and drives it from a task on the caller's Tokio runtime through
//! `Runtime::turn` and `Runtime::on_wake`, the interface Acton has for a host
//! that owns the thread. The connection's tasks then run on the Tokio workers
//! that run the primitive's own code. A publish reaches the socket without
//! waking another thread, a delivery reaches the handler from the worker that
//! decoded it, and no thread is started.
//!
//! Measured against a one-worker Acton runtime on a thread of the SDK's own,
//! with one publisher and one subscriber in a process: median delivery at 100
//! messages a second 0.70 ms against 0.82 ms, acknowledged publishes 2900 a
//! second against 2700, and 5 to 25 percent less CPU in the primitive.
//!
//! The runtime lives as long as the connection or any task spawned beside it,
//! and ends with the Tokio runtime that drives it, as a connection made of
//! Tokio tasks would.
//!
//! A caller already inside an Acton runtime keeps that runtime: its tasks and
//! the connection then share one scheduler.

use std::ops::Deref;
use std::path::Path;
use std::sync::{Arc, Weak};

use acton_reactive::ipc::{IpcClient, IpcClientConfig, IpcError};
use acton_reactive::runtime::task::JoinHandle;
use acton_reactive::runtime::{Builder, Handle, Runtime};
use tokio::sync::Notify;

/// Which executor schedules a new connection's tasks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Placement {
    /// The Acton runtime the caller is already running in.
    Callers,
    /// A runtime of the connection's own, driven by the caller's Tokio runtime.
    Hosted,
    /// Acton's process-wide pool, for a caller that is on neither.
    Shared,
}

/// Decide where a connection made from this thread is scheduled.
const fn placement(inside_acton: bool, inside_tokio: bool) -> Placement {
    if inside_acton {
        Placement::Callers
    } else if inside_tokio {
        Placement::Hosted
    } else {
        Placement::Shared
    }
}

/// Keeps a hosted runtime running. Its driver stops when the last one goes.
struct Lease {
    wake: Arc<Notify>,
}

impl Drop for Lease {
    fn drop(&mut self) {
        // The driver may be waiting with nothing left to wake it.
        self.wake.notify_one();
    }
}

/// The executor one connection's tasks run on.
#[derive(Clone)]
struct Host {
    handle: Handle,
    /// `None` on a runtime the SDK does not own.
    lease: Option<Arc<Lease>>,
    placement: Placement,
}

impl Host {
    /// The host for a connection made from the calling thread.
    fn for_caller() -> Self {
        let acton = Handle::try_current();
        let tokio = tokio::runtime::Handle::try_current().ok();
        match (placement(acton.is_some(), tokio.is_some()), acton, tokio) {
            (Placement::Callers, Some(handle), _) => Self {
                handle,
                lease: None,
                placement: Placement::Callers,
            },
            (Placement::Hosted, _, Some(tokio)) => {
                Self::hosted(&tokio).map_or_else(Self::shared, |(host, _driver)| host)
            }
            _ => Self::shared(),
        }
    }

    fn shared() -> Self {
        Self {
            handle: Handle::current(),
            lease: None,
            placement: Placement::Shared,
        }
    }

    /// Start a runtime for one connection and its driver on `tokio`.
    ///
    /// `None` when Acton cannot build the runtime. The driver's handle is for
    /// tests; the driver ends by itself.
    fn hosted(tokio: &tokio::runtime::Handle) -> Option<(Self, tokio::task::JoinHandle<()>)> {
        let runtime = Builder::new_current_thread().build().ok()?;
        let wake = Arc::new(Notify::new());
        let summon = Arc::clone(&wake);
        // Acton calls this from whichever thread made a task ready while no
        // turn was running. It may only schedule the turn.
        runtime.on_wake(move || summon.notify_one());
        let handle = runtime.handle().clone();
        let lease = Arc::new(Lease {
            wake: Arc::clone(&wake),
        });
        let driver = tokio.spawn(drive(runtime, wake, Arc::downgrade(&lease)));
        let host = Self {
            handle,
            lease: Some(lease),
            placement: Placement::Hosted,
        };
        Some((host, driver))
    }

    /// Run `future` on this host. The runtime stays up until it finishes.
    fn spawn<F>(&self, future: F) -> JoinHandle<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        let lease = self.lease.clone();
        self.handle.spawn(async move {
            let _lease = lease;
            future.await
        })
    }
}

/// Run a hosted runtime's tasks on the Tokio runtime this task is spawned on.
///
/// Owns the runtime, so a Tokio runtime that shuts down takes the connection's
/// tasks with it. Otherwise it returns once nothing is ready and no lease is
/// left: the connection is gone and so is every task spawned beside it.
async fn drive(runtime: Runtime, wake: Arc<Notify>, lease: Weak<Lease>) {
    loop {
        // A turn stops at a budget. With tasks still ready, let the worker's
        // other tasks in before the next one.
        if runtime.turn().is_some_and(|delay| delay.is_zero()) {
            tokio::task::yield_now().await;
            continue;
        }
        if lease.strong_count() == 0 {
            return;
        }
        // A wake between the turn and this line left a permit behind.
        wake.notified().await;
    }
}

/// An engine connection and the executor its tasks run on.
///
/// Dereferences to the `IpcClient`. The client is declared first so it drops
/// first: dropping it aborts its reader and writer, and only then is the
/// runtime under them let go.
pub(crate) struct IpcConnection {
    client: IpcClient,
    host: Host,
}

impl Deref for IpcConnection {
    type Target = IpcClient;

    fn deref(&self) -> &IpcClient {
        &self.client
    }
}

impl IpcConnection {
    /// Run one of the connection's own tasks next to its reader and writer.
    ///
    /// The publish watcher and the push bridge exchange a message with those
    /// two for every event. On the same executor that exchange is a queue
    /// push; from another it is a wake in each direction.
    ///
    /// The future must not need a Tokio reactor: no `tokio::time`,
    /// `tokio::net` or `tokio::signal`, because a caller inside Acton has
    /// none. Tokio's channels are fine, they work on any executor.
    pub(crate) fn spawn<F>(&self, future: F) -> JoinHandle<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        self.host.spawn(future)
    }
}

/// Connect to the engine socket, placing the connection's tasks as
/// [`placement`] decides.
pub(crate) async fn connect(
    path: &Path,
    config: IpcClientConfig,
) -> Result<IpcConnection, IpcError> {
    let host = Host::for_caller();
    let client = if host.placement == Placement::Callers {
        IpcClient::connect_with_config(path, config).await?
    } else {
        // The client spawns its reader and writer on the runtime that polls
        // the connect, so the connect itself has to run there.
        let path = path.to_path_buf();
        host.spawn(async move { IpcClient::connect_with_config(&path, config).await })
            .await
            .unwrap_or_else(|e| {
                Err(IpcError::IoError(format!(
                    "the connection's runtime ended the connect: {e}"
                )))
            })?
    };
    Ok(IpcConnection { client, host })
}

#[cfg(test)]
mod tests {
    use super::{Handle, Host, Placement, placement};
    use std::time::Duration;
    use tokio::sync::oneshot;
    use tokio::time::timeout;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    const SOON: Duration = Duration::from_secs(5);
    const NOT_YET: Duration = Duration::from_millis(50);

    #[test]
    fn a_caller_inside_acton_keeps_its_own_runtime() {
        assert_eq!(placement(true, true), Placement::Callers);
        assert_eq!(placement(true, false), Placement::Callers);
    }

    #[test]
    fn a_tokio_caller_hosts_the_connection_on_its_own_runtime() {
        assert_eq!(placement(false, true), Placement::Hosted);
    }

    #[test]
    fn a_caller_on_neither_falls_back_to_actons_pool() {
        assert_eq!(placement(false, false), Placement::Shared);
    }

    #[tokio::test]
    async fn a_tokio_program_gets_a_hosted_connection() {
        assert_eq!(Host::for_caller().placement, Placement::Hosted);
    }

    #[tokio::test]
    async fn a_hosted_task_runs_inside_both_runtimes() -> TestResult {
        let host = Host::for_caller();
        let (acton, tokio) = timeout(
            SOON,
            host.spawn(async {
                (
                    Handle::try_current().is_some(),
                    tokio::runtime::Handle::try_current().is_ok(),
                )
            }),
        )
        .await??;
        // Acton's, so the client's own spawns land beside it. Tokio's,
        // because a Tokio worker is what polls it.
        assert!(acton);
        assert!(tokio);
        Ok(())
    }

    #[tokio::test]
    async fn the_driver_outlives_the_connection_until_its_tasks_finish() -> TestResult {
        let (host, mut driver) =
            Host::hosted(&tokio::runtime::Handle::current()).ok_or("no hosted runtime")?;
        let (finish, finished) = oneshot::channel::<()>();
        let task = host.spawn(async move {
            let _ = finished.await;
            7
        });
        drop(host);
        assert!(timeout(NOT_YET, &mut driver).await.is_err());

        drop(finish);
        assert_eq!(timeout(SOON, task).await??, 7);
        timeout(SOON, driver).await??;
        Ok(())
    }

    #[tokio::test]
    async fn the_driver_stops_when_an_idle_connection_is_dropped() -> TestResult {
        let (host, driver) =
            Host::hosted(&tokio::runtime::Handle::current()).ok_or("no hosted runtime")?;
        assert_eq!(timeout(SOON, host.spawn(async { 1 })).await??, 1);
        drop(host);
        timeout(SOON, driver).await??;
        Ok(())
    }

    #[test]
    fn a_tokio_runtime_that_shuts_down_cancels_the_connections_tasks() -> TestResult {
        let first = tokio::runtime::Builder::new_current_thread().build()?;
        let (host, task) = first.block_on(async {
            let host = Host::for_caller();
            let task = host.spawn(std::future::pending::<()>());
            (host, task)
        });
        drop(first);

        let second = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()?;
        let joined = second.block_on(async { timeout(SOON, task).await })?;
        assert!(joined.is_err(), "the task outlived its driver");
        // The handle is still safe to use: a stopped runtime cancels at once.
        let late = second.block_on(async { timeout(SOON, host.spawn(async {})).await })?;
        assert!(late.is_err());
        Ok(())
    }
}
