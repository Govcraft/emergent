//! CLI source actor for scaffold workflow.
//!
//! Collects user input via CLI arguments or interactive wizard,
//! then emits a `ScaffoldRequest` message.

use acton_reactive::prelude::*;
use acton_reactive::runtime::task::spawn_blocking;

use crate::scaffold::cli::{
    ScaffoldArgs, ScaffoldError, build_from_args, build_template_context, has_required_args,
    run_wizard,
};
use crate::scaffold::messages::ScaffoldRequest;

/// Message to start the scaffold workflow.
#[acton_message]
#[derive(Clone)]
pub struct StartScaffold {
    /// CLI arguments from the user.
    pub args: ScaffoldArgs,
}

/// Message containing the scaffold request after user input.
#[acton_message]
#[derive(Clone)]
pub struct ScaffoldRequestMessage {
    /// The scaffold request with all parameters.
    pub request: ScaffoldRequest,
}

/// Message reporting a scaffold run that ended before any template ran.
///
/// The workflow has no completion message to send in that case, so this is
/// what tells the command to stop waiting and with which exit status.
#[acton_message]
#[derive(Clone)]
pub struct ScaffoldAborted {
    /// Why the run ended.
    pub reason: String,
    /// Whether the user asked for it, which is not a failure.
    pub cancelled: bool,
}

/// State for the CLI source actor.
#[derive(Default, Clone, Debug)]
pub struct CliSourceState;

/// Build and configure the CLI source actor.
///
/// This actor:
/// 1. Receives a `StartScaffold` message with CLI args
/// 2. Either uses args directly or runs interactive wizard
/// 3. Emits a `ScaffoldRequestMessage` for the handler
pub async fn build_cli_source_actor(runtime: &mut ActorRuntime) -> ActorHandle {
    let mut actor = runtime.new_actor_with_name::<CliSourceState>("scaffold_source".to_string());

    actor.act_on::<StartScaffold>(|actor, envelope| {
        let args = envelope.message().args.clone();
        let broker = actor.broker().clone();

        Reply::pending(async move {
            // Collect user input (either from args or wizard). The wizard
            // waits on a person at a terminal, so it runs on the blocking
            // pool and leaves this worker to the other actors.
            let request_result = if has_required_args(&args) {
                build_from_args(&args)
            } else {
                match spawn_blocking(move || run_wizard(&args)).await {
                    Ok(result) => result,
                    Err(e) => Err(ScaffoldError::IoError(std::io::Error::other(format!(
                        "the scaffold wizard did not finish: {e}"
                    )))),
                }
            };

            match request_result {
                Ok(request) => {
                    // Build template context and emit request
                    let _context = build_template_context(&request);

                    let msg = ScaffoldRequestMessage { request };
                    broker.broadcast(msg).await;
                }
                Err(ScaffoldError::Cancelled) => {
                    eprintln!("Scaffold cancelled.");
                    broker
                        .broadcast(ScaffoldAborted {
                            reason: "scaffold cancelled".to_string(),
                            cancelled: true,
                        })
                        .await;
                }
                Err(e) => {
                    broker
                        .broadcast(ScaffoldAborted {
                            reason: e.to_string(),
                            cancelled: false,
                        })
                        .await;
                }
            }
        })
    });

    actor.start().await
}
