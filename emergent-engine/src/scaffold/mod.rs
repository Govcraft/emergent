//! Scaffold command - Generate primitives using Emergent's own architecture.
//!
//! This module implements the `emergent scaffold` subcommand, which uses
//! in-process actors to demonstrate the event-driven architecture while
//! providing practical developer tooling.
//!
//! # Architecture
//!
//! ```text
//! CLI Source ──> Template Handler ──> File Writer Sink
//!     │               │                     │
//! StartScaffold  ScaffoldRequest     TemplateRendered
//!                                          │
//!                                    Files on disk
//! ```
//!
//! # Usage
//!
//! ```bash
//! # Interactive wizard
//! emergent scaffold
//!
//! # Full flag mode (scriptable)
//! emergent scaffold \
//!   --type handler \
//!   --name filter \
//!   --subscribes "timer.tick" \
//!   --publishes "timer.filtered"
//!
//! # Preview mode
//! emergent scaffold --type source --name timer --dry-run
//! ```

pub mod cli;
pub mod handler;
pub mod messages;
pub mod outcome;
pub mod sdk;
pub mod sink;
pub mod source;
pub mod templates;

use std::time::Duration;

use acton_reactive::prelude::*;
use acton_reactive::runtime::mpsc;
use acton_reactive::runtime::time::timeout;

use cli::ScaffoldArgs;
use handler::build_template_handler_actor;
use sink::{ScaffoldCompleteMessage, build_file_writer_actor};
use source::{ScaffoldAborted, ScaffoldRequestMessage, StartScaffold, build_cli_source_actor};

/// How long rendering and writing may take before the command gives up. Time
/// a person spends at the wizard's prompts is not counted.
const WORKFLOW_TIMEOUT: Duration = Duration::from_secs(30);

/// Run the scaffold command with the given arguments.
///
/// This function:
/// 1. Creates the actor runtime
/// 2. Builds the source, handler, and sink actors
/// 3. Triggers the workflow by sending `StartScaffold`
/// 4. Waits for completion
///
/// # Errors
///
/// Returns an error if any file the scaffold was asked to produce failed, if
/// the run ended before reporting a result, or if the actor runtime fails to
/// shut down. The command exits non-zero in each case, so a partial crate on
/// disk is never reported as success.
pub async fn run_scaffold(args: ScaffoldArgs) -> anyhow::Result<()> {
    // Create a new acton runtime for the scaffold operation
    let mut runtime = ActonApp::launch_async().await;

    // Build the actor pipeline
    let source_handle = build_cli_source_actor(&mut runtime).await;
    let _handler_handle = build_template_handler_actor(&mut runtime).await;
    let _sink_handle = build_file_writer_actor(&mut runtime).await;

    // Create a completion listener
    let mut completion_actor = runtime.new_actor_with_name::<()>("scaffold_completion".to_string());

    // The outcome of the run: `Err` carries the message the command fails
    // with. One slot, so the first outcome reported is the one that counts.
    let (tx, mut rx) = mpsc::channel::<Result<(), String>>(1);

    let outcomes = tx.clone();
    completion_actor.act_on::<ScaffoldCompleteMessage>(move |_actor, envelope| {
        let outcome = envelope.message().result.error.clone().map_or(Ok(()), Err);
        let _ = outcomes.try_send(outcome);
        Reply::ready()
    });

    // The source has a complete request, so nobody is being waited on at a
    // terminal any more. One slot: the signal is that it happened.
    let (requested_tx, mut requested_rx) = mpsc::channel::<()>(1);
    completion_actor.act_on::<ScaffoldRequestMessage>(move |_actor, _envelope| {
        let _ = requested_tx.try_send(());
        Reply::ready()
    });

    completion_actor.act_on::<ScaffoldAborted>(move |_actor, envelope| {
        let msg = envelope.message();
        let outcome = if msg.cancelled {
            Ok(())
        } else {
            Err(msg.reason.clone())
        };
        let _ = tx.try_send(outcome);
        Reply::ready()
    });

    // Subscribed before it starts, and before the workflow is triggered.
    completion_actor
        .handle()
        .subscribe::<ScaffoldCompleteMessage>()
        .await;
    completion_actor
        .handle()
        .subscribe::<ScaffoldAborted>()
        .await;
    completion_actor
        .handle()
        .subscribe::<ScaffoldRequestMessage>()
        .await;
    completion_actor.start().await;

    // Trigger the workflow
    source_handle.send(StartScaffold { args }).await;

    let outcome = await_outcome(&mut requested_rx, &mut rx, WORKFLOW_TIMEOUT).await;

    // Stopping the actors waits for whatever each is still handling.
    runtime.shutdown_all().await?;

    match outcome {
        Ok(()) => Ok(()),
        Err(reason) => Err(anyhow::anyhow!(reason)),
    }
}

/// Wait for the run's outcome, bounding the generation and not the person.
///
/// Until `requested` fires the workflow may be sitting at the interactive
/// wizard's prompts, and how long somebody takes to answer them is not a
/// failure. `budget` starts once the source has a complete request, and covers
/// rendering the templates and writing the files. An outcome that arrives
/// first, such as a cancelled wizard or bad arguments, is returned as it is.
async fn await_outcome(
    requested: &mut mpsc::Receiver<()>,
    outcomes: &mut mpsc::Receiver<Result<(), String>>,
    budget: Duration,
) -> Result<(), String> {
    const ENDED: &str = "the scaffold workflow ended before reporting a result";
    let outcome = tokio::select! {
        biased;
        outcome = outcomes.recv() => outcome,
        _ = requested.recv() => match timeout(budget, outcomes.recv()).await {
            Ok(outcome) => outcome,
            Err(_) => {
                return Err(format!(
                    "the scaffold workflow timed out after {} seconds",
                    budget.as_secs()
                ));
            }
        },
    };
    outcome.unwrap_or_else(|| Err(ENDED.to_string()))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use acton_reactive::runtime::mpsc;
    use acton_reactive::runtime::time::sleep;
    use acton_test::prelude::acton_test;

    use super::await_outcome;
    use crate::scaffold::messages::{Language, PrimitiveType};

    const BUDGET: Duration = Duration::from_millis(40);

    #[acton_test]
    async fn time_spent_at_the_wizard_is_not_counted() {
        let (requested_tx, mut requested) = mpsc::channel::<()>(1);
        let (outcome_tx, mut outcomes) = mpsc::channel::<Result<(), String>>(1);
        let workflow = acton_reactive::runtime::spawn(async move {
            // Somebody thinking about a name for several budgets.
            sleep(BUDGET * 4).await;
            let _ = requested_tx.try_send(());
            let _ = outcome_tx.try_send(Ok(()));
        });
        assert_eq!(
            await_outcome(&mut requested, &mut outcomes, BUDGET).await,
            Ok(())
        );
        let _ = workflow.await;
    }

    #[acton_test]
    async fn generation_that_never_finishes_times_out() {
        let (requested_tx, mut requested) = mpsc::channel::<()>(1);
        let (_outcome_tx, mut outcomes) = mpsc::channel::<Result<(), String>>(1);
        let _ = requested_tx.try_send(());
        let outcome = await_outcome(&mut requested, &mut outcomes, BUDGET).await;
        assert_eq!(
            outcome,
            Err("the scaffold workflow timed out after 0 seconds".to_string())
        );
    }

    #[acton_test]
    async fn a_cancelled_wizard_is_reported_without_a_request() {
        let (_requested_tx, mut requested) = mpsc::channel::<()>(1);
        let (outcome_tx, mut outcomes) = mpsc::channel::<Result<(), String>>(1);
        let _ = outcome_tx.try_send(Err("scaffold cancelled".to_string()));
        assert_eq!(
            await_outcome(&mut requested, &mut outcomes, BUDGET).await,
            Err("scaffold cancelled".to_string())
        );
    }

    #[acton_test]
    async fn a_workflow_that_vanishes_is_an_error() {
        let (requested_tx, mut requested) = mpsc::channel::<()>(1);
        let (outcome_tx, mut outcomes) = mpsc::channel::<Result<(), String>>(1);
        drop(outcome_tx);
        let _ = requested_tx.try_send(());
        assert_eq!(
            await_outcome(&mut requested, &mut outcomes, BUDGET).await,
            Err("the scaffold workflow ended before reporting a result".to_string())
        );
    }

    #[test]
    fn test_language_from_str() {
        assert_eq!("rust".parse::<Language>().ok(), Some(Language::Rust));
        assert_eq!("rs".parse::<Language>().ok(), Some(Language::Rust));
        assert_eq!(
            "typescript".parse::<Language>().ok(),
            Some(Language::TypeScript)
        );
        assert_eq!("ts".parse::<Language>().ok(), Some(Language::TypeScript));
        assert_eq!("python".parse::<Language>().ok(), Some(Language::Python));
        assert_eq!("py".parse::<Language>().ok(), Some(Language::Python));
        for spelling in ["csharp", "cs", "C#"] {
            assert_eq!(spelling.parse::<Language>().ok(), Some(Language::CSharp));
        }
        assert_eq!(Language::CSharp.as_str(), "csharp");
        assert!("invalid".parse::<Language>().is_err());
    }

    #[test]
    fn test_primitive_type_from_str() {
        assert_eq!(
            "source".parse::<PrimitiveType>().ok(),
            Some(PrimitiveType::Source)
        );
        assert_eq!(
            "handler".parse::<PrimitiveType>().ok(),
            Some(PrimitiveType::Handler)
        );
        assert_eq!(
            "sink".parse::<PrimitiveType>().ok(),
            Some(PrimitiveType::Sink)
        );
        assert!("invalid".parse::<PrimitiveType>().is_err());
    }
}
