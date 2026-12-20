//! File writer sink actor for scaffold workflow.
//!
//! Receives `TemplateRenderedMessage` and writes files to disk.
//! In dry-run mode, only previews the output.

use std::fs;
use std::sync::{Arc, Mutex};

use acton_reactive::prelude::*;
use serde_json::json;

use crate::scaffold::handler::{AllTemplatesRendered, TemplateRenderedMessage};
use crate::scaffold::messages::{Language, PrimitiveType, ScaffoldComplete};
use crate::scaffold::outcome::{TemplateFailure, scaffold_error};
use crate::scaffold::templates::CSHARP_FILE;

/// State for the file writer sink actor.
#[derive(Default, Clone, Debug)]
pub struct FileWriterState {
    /// Files that have been written.
    files_written: Arc<Mutex<Vec<String>>>,
    /// Files this actor was handed and could not write.
    write_failures: Arc<Mutex<Vec<TemplateFailure>>>,
}

/// Message to signal scaffold completion.
#[acton_message]
#[derive(Clone)]
pub struct ScaffoldCompleteMessage {
    /// The completion result.
    pub result: ScaffoldComplete,
}

/// Build and configure the file writer sink actor.
///
/// This actor:
/// 1. Receives `TemplateRenderedMessage` from the handler
/// 2. Writes files to disk (or previews in dry-run mode)
/// 3. Emits `ScaffoldCompleteMessage` when all files are written
pub fn build_file_writer_actor(runtime: &mut ActorRuntime) -> ActorHandle {
    let mut actor = runtime.new_actor_with_name::<FileWriterState>("scaffold_sink".to_string());

    // Handle individual rendered templates.
    //
    // Both handlers are `mutate_on`, not `act_on`: acton awaits a mutating
    // handler before it dequeues the next message, while read-only handlers
    // are detached and carry no execution order. The completion check below
    // reads what the writes above it recorded, so it has to run after them.
    actor.mutate_on::<TemplateRenderedMessage>(|actor, envelope| {
        let msg = envelope.message();
        let rendered = &msg.rendered;
        let output_dir = msg.output_dir.clone();
        let dry_run = msg.dry_run;
        let json_output = msg.json_output;
        let files_written = actor.model.files_written.clone();
        let write_failures = actor.model.write_failures.clone();

        let file_path = rendered.file_path.clone();
        let content = rendered.content.clone();

        Reply::pending(async move {
            let full_path = output_dir.join(&file_path);

            if dry_run {
                // Preview mode - just show what would be written
                if json_output {
                    let output = json!({
                        "action": "preview",
                        "file": full_path.display().to_string(),
                        "size": content.len(),
                    });
                    println!("{output}");
                } else {
                    println!("Would create: {}", full_path.display());
                    println!("--- {} ---", file_path);
                    println!("{content}");
                    println!("---");
                }
            } else {
                // Create parent directories if needed
                if let Some(parent) = full_path.parent()
                    && let Err(e) = fs::create_dir_all(parent)
                {
                    let reason = format!("failed to create directory {}: {e}", parent.display());
                    record_failure(&write_failures, &file_path, reason);
                    return;
                }

                // Write the file
                if let Err(e) = fs::write(&full_path, &content) {
                    let reason = format!("failed to write {}: {e}", full_path.display());
                    record_failure(&write_failures, &file_path, reason);
                    return;
                }

                if json_output {
                    let output = json!({
                        "action": "created",
                        "file": full_path.display().to_string(),
                        "size": content.len(),
                    });
                    println!("{output}");
                } else {
                    println!("Created: {}", full_path.display());
                }
            }

            // Track written file
            if let Ok(mut files) = files_written.lock() {
                files.push(file_path);
            }
        })
    });

    // Handle completion
    actor.mutate_on::<AllTemplatesRendered>(|actor, envelope| {
        let msg = envelope.message();
        let broker = actor.broker().clone();
        let write_failures = actor.model.write_failures.clone();
        let expected_files = msg.total_files;
        let render_failures = msg.failures.clone();
        let output_dir = msg.output_dir.clone();
        let dry_run = msg.dry_run;
        let json_output = msg.json_output;
        let files = msg.files.clone();
        let language = msg.language;
        let name = msg.name.clone();
        let primitive_type = msg.primitive_type;
        let subscribes = msg.subscribes.clone();
        let publishes = msg.publishes.clone();

        Reply::pending(async move {
            let mut failures = render_failures;
            failures.extend(taken_failures(&write_failures));

            let error = scaffold_error(expected_files, &files, &failures);
            let success = error.is_none();

            let result = ScaffoldComplete {
                files_written: files.clone(),
                output_dir: output_dir.clone(),
                success,
                error: error.clone(),
                dry_run,
            };

            if json_output {
                let output = json!({
                    "action": if dry_run { "preview_complete" } else { "scaffold_complete" },
                    "files": files,
                    "output_dir": output_dir.display().to_string(),
                    "success": success,
                    "failures": failures.iter().map(|f| json!({"file": f.file, "reason": f.reason})).collect::<Vec<_>>(),
                    "error": error,
                });
                println!("{output}");
            } else if error.is_some() {
                // The command reports the failure itself, with every file it
                // names. Repeating it here would print it twice.
                eprintln!(
                    "\nThe {} in {} is incomplete.",
                    if dry_run { "preview" } else { "generated primitive" },
                    output_dir.display()
                );
            } else if dry_run {
                println!(
                    "\nDry run complete. {} file(s) would be created in {}",
                    files.len(),
                    output_dir.display()
                );
            } else {
                println!(
                    "\nScaffold complete! {} file(s) created in {}",
                    files.len(),
                    output_dir.display()
                );
                println!("\nNext steps:");
                println!("  1. Build your primitive:");
                if language != Language::CSharp {
                    println!("     cd {}", output_dir.display());
                }
                match language {
                    Language::Rust => println!("     cargo build --release"),
                    Language::Python => {
                        println!("     uv sync        # or: pip install -e .");
                    }
                    Language::TypeScript => {
                        println!(
                            "     deno install    # pre-resolve dependencies and generate lockfile"
                        );
                    }
                    Language::CSharp => {
                        // Build from the same directory the TOML snippet runs
                        // in. Restore can take longer than the startup deadline.
                        let app = output_dir.join(CSHARP_FILE);
                        let quoted = app.display().to_string().replace('\'', "'\\''");
                        println!("     dotnet build '{quoted}'  # rebuild after editing the file");
                    }
                }

                println!("  2. Create a config file (if you don't have one):");
                println!("     emergent init");

                let toml_snippet = format_config_snippet(
                    &name,
                    primitive_type,
                    language,
                    &output_dir,
                    &subscribes,
                    &publishes,
                );
                println!("  3. Add to your emergent.toml:");
                for line in toml_snippet.lines() {
                    println!("     {line}");
                }

                println!("  4. Start the engine:");
                println!("     emergent --config ./emergent.toml");
            }

            broker.broadcast(ScaffoldCompleteMessage { result }).await;
        })
    });

    // Subscribe to messages
    tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(async {
            let handle = actor.start().await;
            handle.subscribe::<TemplateRenderedMessage>().await;
            handle.subscribe::<AllTemplatesRendered>().await;
            handle
        })
    })
}

/// Records a file this actor could not write.
///
/// A poisoned lock is reported rather than unwrapped. The run still fails,
/// because the completion check also catches a file that never arrived.
fn record_failure(failures: &Arc<Mutex<Vec<TemplateFailure>>>, file: &str, reason: String) {
    match failures.lock() {
        Ok(mut failures) => failures.push(TemplateFailure::new(file, reason)),
        Err(e) => eprintln!("could not record the failure for {file}: {e}"),
    }
}

/// Takes the failures recorded so far, leaving the list empty.
fn taken_failures(failures: &Arc<Mutex<Vec<TemplateFailure>>>) -> Vec<TemplateFailure> {
    match failures.lock() {
        Ok(mut failures) => std::mem::take(&mut *failures),
        Err(e) => {
            eprintln!("could not read the recorded scaffold failures: {e}");
            Vec::new()
        }
    }
}

/// Resolve an interpreter command to its absolute path via PATH lookup.
///
/// If found, returns the absolute path (e.g., "/usr/bin/deno").
/// If not found, falls back to the bare command name.
fn resolve_interpreter_path(command: &str) -> String {
    match which::which(command) {
        Ok(path) => path.display().to_string(),
        Err(_) => String::from(command),
    }
}

/// Format a TOML config snippet for adding the scaffolded primitive to emergent.toml.
fn format_config_snippet(
    name: &str,
    primitive_type: PrimitiveType,
    language: Language,
    output_dir: &std::path::Path,
    subscribes: &[String],
    publishes: &[String],
) -> String {
    let section = match primitive_type {
        PrimitiveType::Source => "sources",
        PrimitiveType::Handler => "handlers",
        PrimitiveType::Sink => "sinks",
    };

    let output_dir_str = output_dir.display().to_string();

    let (path, args) = match language {
        Language::Rust => (format!("./target/release/{name}"), String::from("[]")),
        Language::Python => (
            resolve_interpreter_path("uv"),
            format!(
                "[\"run\", \"--project\", \"{output_dir_str}\", \"python\", \"{output_dir_str}/main.py\"]"
            ),
        ),
        Language::TypeScript => (
            resolve_interpreter_path("deno"),
            format!(
                "[\"run\", \"--allow-env\", \"--allow-read\", \"--allow-write\", \"--allow-net=unix\", \"{output_dir_str}/main.ts\"]"
            ),
        ),
        Language::CSharp => {
            // --file selects the app even when a .csproj exists in the cwd.
            let app = output_dir.join(CSHARP_FILE);
            let args =
                toml::Value::from(vec!["run", "--file", &app.to_string_lossy(), "--no-build"]);
            (resolve_interpreter_path("dotnet"), args.to_string())
        }
    };

    let mut lines = Vec::new();
    lines.push(format!("[[{section}]]"));
    lines.push(format!("name = \"{name}\""));
    lines.push(format!("path = {}", toml::Value::String(path)));
    lines.push(format!("args = {args}"));
    lines.push(String::from("enabled = true"));

    if !subscribes.is_empty() {
        lines.push(format!(
            "subscribes = {}",
            toml::Value::from(subscribes.to_vec())
        ));
    }

    if !publishes.is_empty() {
        lines.push(format!(
            "publishes = {}",
            toml::Value::from(publishes.to_vec())
        ));
    }

    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn test_config_snippet_rust_source() {
        let snippet = format_config_snippet(
            "my_timer",
            PrimitiveType::Source,
            Language::Rust,
            &PathBuf::from("./my_timer"),
            &[],
            &["timer.tick".to_string()],
        );
        assert!(snippet.contains("[[sources]]"));
        assert!(snippet.contains("name = \"my_timer\""));
        assert!(snippet.contains("path = \"./target/release/my_timer\""));
        assert!(snippet.contains("args = []"));
        assert!(snippet.contains("enabled = true"));
        assert!(snippet.contains("publishes = [\"timer.tick\"]"));
        assert!(!snippet.contains("subscribes"));
    }

    #[test]
    fn test_config_snippet_python_handler() {
        let snippet = format_config_snippet(
            "my_filter",
            PrimitiveType::Handler,
            Language::Python,
            &PathBuf::from("./my_filter"),
            &["timer.tick".to_string()],
            &["timer.filtered".to_string()],
        );
        assert!(snippet.contains("[[handlers]]"));
        assert!(snippet.contains("name = \"my_filter\""));
        // path is resolved via which; may be absolute or bare "uv"
        assert!(snippet.contains("path = \"") && snippet.contains("uv\""));
        assert!(snippet.contains("./my_filter/main.py"));
        assert!(snippet.contains("subscribes = [\"timer.tick\"]"));
        assert!(snippet.contains("publishes = [\"timer.filtered\"]"));
    }

    #[test]
    fn test_config_snippet_typescript_sink() {
        let snippet = format_config_snippet(
            "my_console",
            PrimitiveType::Sink,
            Language::TypeScript,
            &PathBuf::from("./my_console"),
            &["timer.tick".to_string(), "system.started.*".to_string()],
            &[],
        );
        assert!(snippet.contains("[[sinks]]"));
        assert!(snippet.contains("name = \"my_console\""));
        // path is resolved via which; may be absolute or bare "deno"
        assert!(snippet.contains("path = \"") && snippet.contains("deno\""));
        assert!(snippet.contains("./my_console/main.ts"));
        // Deno gates a Unix socket connect on read and write access to its
        // path, so without both the primitive never reaches the engine.
        assert!(
            snippet.contains("\"--allow-read\", \"--allow-write\""),
            "a Deno primitive needs read and write access to the engine socket"
        );
        assert!(snippet.contains("subscribes = [\"timer.tick\", \"system.started.*\"]"));
        assert!(!snippet.contains("publishes"));
    }

    #[test]
    fn test_config_snippet_is_valid_toml() {
        let snippet = format_config_snippet(
            "my_timer",
            PrimitiveType::Source,
            Language::Rust,
            &PathBuf::from("./my_timer"),
            &[],
            &["timer.tick".to_string()],
        );
        // Wrap in a document context so TOML parser can handle the array-of-tables
        let doc = format!("[engine]\nname = \"test\"\n\n{snippet}");
        let result: Result<crate::config::EmergentConfig, _> = toml::from_str(&doc);
        assert!(
            result.is_ok(),
            "Snippet should produce valid TOML: {snippet}"
        );
    }
}
