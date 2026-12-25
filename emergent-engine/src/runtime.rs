//! The engine's runtime: Acton schedules, Tokio drives foreign I/O.
//!
//! From acton-reactive 11 Acton has its own scheduler, so `#[acton_main]` no
//! longer starts a Tokio runtime. Actors, the IPC listener, timers and
//! channels all run on Acton and need nothing else.
//!
//! Four things the engine does are Tokio I/O and stay that way: the HTTP API
//! (axum), marketplace and update downloads (reqwest), child processes
//! (`tokio::process`, for a SIGCHLD-driven `wait` that costs no thread per
//! child) and signals. A Tokio future needs Tokio's reactor on the thread
//! that creates or polls it, so the engine keeps one small Tokio runtime
//! purely as that driver and installs [`acton_tokio::TokioContext`] on the
//! Acton pool. Every Acton worker and the thread inside
//! [`EngineRuntime::block_on`] then has the reactor in scope.
//!
//! Two rules follow from the split:
//!
//! - Work that belongs to the engine is spawned with
//!   `acton_reactive::runtime::spawn`, or tracked on the actor that owns it.
//!   `tokio::spawn` still lands on the Tokio pool and is used for exactly one
//!   thing, the axum server, whose connection tasks are Tokio's anyway.
//! - Waiting uses `acton_reactive::runtime::time` and
//!   `acton_reactive::runtime::sync`. They are waker-based and work on either
//!   pool, so a Tokio task (an HTTP handler) can await a value an actor
//!   publishes.

use std::future::Future;
use std::io;

use acton_reactive::runtime::{Builder, Runtime};
use acton_tokio::TokioContext;

/// Threads the Tokio side gets. It only turns the reactor and runs the HTTP
/// API's connection tasks, so one is enough at any engine size.
const IO_WORKERS: usize = 1;

/// The most Acton workers the engine starts.
///
/// Every published message crosses one actor, the broker, which stores it and
/// then forwards it. That is one worker's work whatever the machine. The
/// second worker runs the connections' readers and writers beside it, so a
/// publisher is answered while the broker is busy with an insert. A larger
/// pool has nothing more to run in parallel and costs more per message:
/// Acton hands a woken task to a sleeping worker, and with a worker per core
/// most hops between the listener and the broker became a thread wake.
///
/// Measured on four cores, one publisher and one subscriber, medians of five
/// runs against the same client:
///
/// | workers | fire msg/s | ack msg/s | CPU per message at 1000 msg/s |
/// |---------|-----------:|----------:|------------------------------:|
/// | 1       |       4369 |      3579 |                        234 µs |
/// | 2       |       7843 |      2977 |                        286 µs |
/// | 4       |       6859 |      3065 |                        292 µs |
///
/// One worker is the cheapest per message, and halves fire-and-forget
/// throughput: the reply that admits a publish queues behind the broker.
/// It would also let one slow handler stall every connection.
const MAX_WORKERS: usize = 2;

/// How many Acton workers an engine on a machine with `cores` cores starts.
const fn default_workers(cores: usize) -> usize {
    if cores < MAX_WORKERS {
        // `available_parallelism` never reports zero, but a count of zero
        // would start a pool nothing runs on.
        if cores == 0 { 1 } else { cores }
    } else {
        MAX_WORKERS
    }
}

/// The Acton scheduler together with the Tokio reactor it borrows.
///
/// Fields drop in declaration order, which is the order shutdown needs: Acton
/// first, cancelling whatever is still queued and joining its workers, then
/// the reactor those tasks may have been registered with.
pub struct EngineRuntime {
    acton: Runtime,
    _io: tokio::runtime::Runtime,
}

impl EngineRuntime {
    /// Start both runtimes with the engine's worker count: two Acton
    /// workers, or one on a single-core machine.
    ///
    /// # Errors
    ///
    /// Returns the operating system's error when a worker thread or the Tokio
    /// reactor cannot be created.
    pub fn new() -> io::Result<Self> {
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        Self::with_workers(default_workers(cores))
    }

    /// Start both runtimes with a fixed number of Acton workers.
    ///
    /// Tests use this so a test binary running many cases at once does not
    /// start a full pool for each.
    ///
    /// # Errors
    ///
    /// As [`EngineRuntime::new`]. A count of zero is reported as
    /// [`io::ErrorKind::InvalidInput`] rather than panicking.
    pub fn with_workers(workers: usize) -> io::Result<Self> {
        if workers == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the engine runtime needs at least one worker",
            ));
        }
        Self::build(Builder::new_multi_thread().worker_threads(workers))
    }

    fn build(acton: Builder) -> io::Result<Self> {
        let io = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(IO_WORKERS)
            .thread_name("emergent-io")
            .enable_all()
            .build()?;
        let acton = acton
            .thread_name("emergent")
            .thread_context(TokioContext::new(io.handle().clone()))
            .build()?;
        Ok(Self { acton, _io: io })
    }

    /// Run a future to completion on the calling thread, with actors and
    /// spawned tasks running on the Acton workers.
    ///
    /// # Panics
    ///
    /// Panics if called from inside an Acton runtime, as
    /// [`Runtime::block_on`] does: blocking a worker would stall the tasks
    /// queued behind it.
    pub fn block_on<F: Future>(&self, future: F) -> F::Output {
        self.acton.block_on(future)
    }
}

/// Helpers for tests that need the engine's real runtime.
#[cfg(test)]
pub(crate) mod testing {
    use super::EngineRuntime;
    use std::future::Future;

    /// Run a test body on an engine runtime.
    ///
    /// `#[acton_test]` is enough for a test that only uses actors, timers and
    /// channels. A test that spawns a child process needs the Tokio reactor as
    /// well, which is what this adds.
    pub(crate) fn engine_test<F: Future>(body: F) -> F::Output {
        match EngineRuntime::with_workers(2) {
            Ok(runtime) => runtime.block_on(body),
            Err(e) => panic!("cannot start the engine runtime: {e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acton_reactive::prelude::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn the_pool_is_two_workers_wherever_there_are_two_cores() {
        assert_eq!(default_workers(1), 1);
        assert_eq!(default_workers(2), 2);
        assert_eq!(default_workers(4), 2);
        assert_eq!(default_workers(128), 2);
        // Never a pool that runs nothing.
        assert_eq!(default_workers(0), 1);
    }

    #[test]
    fn a_zero_worker_pool_is_an_error_not_a_panic() {
        let refused = EngineRuntime::with_workers(0).map(|_| ());
        assert_eq!(
            refused.map_err(|e| e.kind()),
            Err(io::ErrorKind::InvalidInput)
        );
    }

    /// The reason the Tokio context exists: a child process spawned from an
    /// Acton worker is reaped by Tokio's driver.
    #[test]
    fn an_acton_task_can_wait_on_a_tokio_child_process() -> TestResult {
        let engine = EngineRuntime::with_workers(2)?;
        let status = engine.block_on(async {
            runtime::spawn(async {
                let mut child = tokio::process::Command::new("/bin/true").spawn()?;
                child.wait().await
            })
            .await
        })??;
        assert!(status.success());
        Ok(())
    }

    /// The other direction: a task on the Tokio pool, which is where an HTTP
    /// handler runs, awaits a value an Acton task publishes.
    #[test]
    fn a_tokio_task_can_await_an_acton_channel() -> TestResult {
        let engine = EngineRuntime::with_workers(2)?;
        let seen = engine.block_on(async {
            let (tx, mut rx) = runtime::sync::watch::channel(0_u32);
            let reader = tokio::spawn(async move {
                let value = rx.wait_for(|value| *value == 7).await.map(|value| *value);
                value.unwrap_or_default()
            });
            // The publisher hands its sender back, so the channel stays open
            // until the reader has been joined.
            let publisher = runtime::spawn(async move {
                tx.send_replace(7);
                tx
            });
            let seen = reader.await;
            drop(publisher.await);
            seen
        })?;
        assert_eq!(seen, 7);
        Ok(())
    }

    #[test]
    fn actors_run_and_shut_down_on_the_engine_runtime() -> TestResult {
        #[derive(Debug, Default)]
        struct Counter {
            count: u32,
        }
        #[acton_message]
        struct Increment;
        #[acton_message]
        struct GetCount;
        #[acton_message]
        struct Count(u32);
        impl Request for GetCount {
            type Response = Count;
        }

        let engine = EngineRuntime::with_workers(2)?;
        let count = engine.block_on(async {
            let mut app = ActonApp::launch_async().await;
            let mut counter = app.new_actor::<Counter>();
            counter
                .mutate_on::<Increment>(|actor, _| {
                    actor.model.count += 1;
                    Reply::ready()
                })
                .mutate_on::<GetCount>(|actor, ctx| {
                    let reply = ctx.reply_envelope();
                    let count = actor.model.count;
                    Reply::pending(async move { reply.send(Count(count)).await })
                });
            let handle = counter.start().await;
            handle.send(Increment).await;
            handle.send(Increment).await;
            let count = handle.ask(GetCount).await.map(|count| count.0);
            app.shutdown_all().await.map(|()| count)
        })??;
        assert_eq!(count, 2);
        Ok(())
    }
}
