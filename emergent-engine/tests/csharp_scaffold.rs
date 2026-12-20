//! Exercise the CLI and the TOML it prints without requiring a .NET installation.

use std::fs;
use std::io;
use std::path::Path;
use std::process::Command;

use emergent_engine::config::EmergentConfig;

fn scaffold(root: &Path, kind: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_emergent"));
    command
        .current_dir(root)
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_RUNTIME_DIR", root)
        .env_remove("RUST_LOG")
        .args(["scaffold", "-l", "csharp", "-t", kind, "-n", "probe"]);
    command
}

#[test]
fn a_handler_builds_and_runs_the_same_file_from_the_invocation_directory() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let output = scaffold(root.path(), "handler")
        .args([
            "-o",
            "my \"filters\"",
            "-S",
            "timer.*,alarm.rang",
            "-p",
            "alarm.filtered",
        ])
        .args(["-d", "Filter alerts\n#:package Unexpected@1.0.0"])
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let app = "my \"filters\"/main.cs";
    let body = fs::read_to_string(root.path().join(app))?;
    assert_eq!(
        body.lines().filter(|line| line.starts_with("#:")).count(),
        1
    );
    assert!(body.contains("handler.PublishAsync(message.Payload, cancellationToken)"));
    assert!(
        !body.contains("alarm.filtered"),
        "a single output comes from TOML"
    );
    assert!(stdout.contains(&format!("dotnet build '{app}'")));
    assert!(!stdout.contains("     cd "));
    let snippet = stdout
        .lines()
        .skip_while(|line| line.trim() != "[[handlers]]")
        .take_while(|line| line.starts_with("     "))
        .collect::<Vec<_>>()
        .join("\n");
    let config: EmergentConfig = toml::from_str(&snippet).map_err(io::Error::other)?;
    let [handler] = config.handlers.as_slice() else {
        panic!("expected one handler in {snippet}");
    };
    assert!(handler.path.ends_with("dotnet"));
    assert_eq!(handler.args, ["run", "--file", app, "--no-build"]);
    assert_eq!(handler.subscribes, ["timer.*", "alarm.rang"]);
    assert_eq!(handler.publishes, ["alarm.filtered"]);
    Ok(())
}

#[test]
fn a_multi_topic_source_names_the_first_output_explicitly() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let output = scaffold(root.path(), "source")
        .args(["-p", "timer.tick,timer.failed"])
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let body = fs::read_to_string(root.path().join("probe/main.cs"))?;
    assert!(body.contains("source.PublishAsync(\"timer.tick\", payload, cancellationToken)"));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("publishes = [\"timer.tick\", \"timer.failed\"]"));
    assert!(!stdout.contains("subscribes ="));
    Ok(())
}

#[test]
fn omitted_handler_topics_use_the_wizard_defaults() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let output = scaffold(root.path(), "handler").output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("subscribes = [\"timer.tick\"]"));
    assert!(stdout.contains("publishes = [\"probe.output\"]"));
    Ok(())
}

#[test]
fn invalid_topics_are_rejected_before_writing_source_code() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    for (kind, flag, topics) in [
        ("source", "-p", "invalid\",valid.output"),
        ("handler", "-S", "invalid.*.pattern"),
        ("source", "-S", "timer.tick"),
        ("sink", "-p", "timer.tick"),
    ] {
        let output = scaffold(root.path(), kind).args([flag, topics]).output()?;
        assert!(!output.status.success(), "accepted {kind} {flag} {topics}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("Invalid input"));
    }
    assert!(!root.path().join("probe").exists());
    Ok(())
}

#[test]
fn a_sink_preview_reports_one_file_without_writing_it() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let output = scaffold(root.path(), "sink")
        .args(["--dry-run", "--json"])
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let completion: serde_json::Value =
        serde_json::from_str(stdout.lines().last().unwrap_or_default())?;
    assert_eq!(completion["action"], "preview_complete");
    assert_eq!(completion["success"], true);
    assert_eq!(completion["files"], serde_json::json!(["main.cs"]));
    assert!(!root.path().join("probe").exists());
    Ok(())
}
