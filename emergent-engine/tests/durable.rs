//! Durable subscriptions against a real engine and real worker processes.
//!
//! The workers are this test binary, started by the engine as `worker` with
//! `ROLE` saying how to behave. Each appends what it does to a file, which is
//! the only record that survives the ways these tests kill things.

use anyhow::{Context, ensure};
use emergent_client::{
    ClientError, EmergentHandler, EmergentMessage, EmergentSink, EmergentSource,
    helpers::{run_handler, run_sink},
};
use nix::{
    sys::signal::{Signal, kill},
    unistd::Pid,
};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};
use tempfile::TempDir;
use tokio::{
    process::{Child, Command},
    time::{sleep, timeout},
};

const PATIENCE: Duration = Duration::from_secs(20);

// ---------------------------------------------------------------------------
// The worker side
// ---------------------------------------------------------------------------

fn note(line: &str) -> Result<(), String> {
    let path = std::env::var("JOURNAL").map_err(|e| e.to_string())?;
    fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut file| file.write_all(format!("{line}\n").as_bytes()))
        .map_err(|e| e.to_string())
}

fn journal() -> Result<String, String> {
    let path = std::env::var("JOURNAL").map_err(|e| e.to_string())?;
    Ok(fs::read_to_string(path).unwrap_or_default())
}

fn task_of(message: &EmergentMessage) -> String {
    message.payload["task"].as_str().unwrap_or("?").to_string()
}

/// Die the way an out-of-memory kill does: no destructors, no goodbye.
fn die() {
    let _ = kill(Pid::this(), Signal::SIGKILL);
}

async fn work(message: EmergentMessage, handler: EmergentHandler) -> Result<(), String> {
    let task = task_of(&message);
    note(&format!("start {task}"))?;
    let seen = fs::read_to_string(std::env::var("JOURNAL").unwrap_or_default())
        .unwrap_or_default()
        .matches(&format!("start {task}\n"))
        .count();
    match task.as_str() {
        "crash-once" if seen == 1 => die(),
        "poison" => die(),
        "refuse" => return Err("no such customer".into()),
        "undeclared" => {
            // Queued without complaint, and refused by the engine later.
            let lost = EmergentMessage::new("not.declared");
            handler.publish(lost).await.map_err(|e| e.to_string())?;
            return Ok(());
        }
        _ => {}
    }
    let done = EmergentMessage::new("task.finished")
        .with_causation_from_message(message.id())
        .with_payload(json!({ "task": task }));
    handler.publish(done).await.map_err(|e| e.to_string())
}

/// Not a test. The engine runs this as the primitive under test.
#[ignore = "started by the engine in the tests below"]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn worker() -> anyhow::Result<()> {
    let Ok(role) = std::env::var("ROLE") else {
        return Ok(());
    };
    let name = std::env::var("EMERGENT_NAME")?;
    match role.as_str() {
        "helper" => run_handler(None, &["task.requested"], work).await?,
        "sink" => {
            run_sink(None, &[], |message| async move {
                note(&format!("sink {}", task_of(&message)))
            })
            .await?;
        }
        "concurrent" => {
            let mut handler = EmergentHandler::connect(&name).await?;
            let mut deliveries = handler.subscribe_durable("task.requested", 16).await?;
            while let Some(delivery) = deliveries.next().await {
                tokio::spawn(async move {
                    sleep(Duration::from_millis(1)).await;
                    note(&format!("done {}", task_of(&delivery.message)))?;
                    delivery.ack().await.map_err(|e| e.to_string())
                });
            }
        }
        "slow-once" => {
            let mut handler = EmergentHandler::connect(&name).await?;
            // Two slots, so the redelivery reaches this same slow process.
            let mut deliveries = handler.subscribe_durable(Vec::<String>::new(), 2).await?;
            while let Some(delivery) = deliveries.next().await {
                tokio::spawn(async move {
                    let attempt = delivery.attempt();
                    if attempt == 1 {
                        // Silent until the engine has given the event away.
                        while !journal()?.contains("attempt 2 started") {
                            sleep(Duration::from_millis(10)).await;
                        }
                    } else {
                        note(&format!("attempt {attempt} started"))?;
                        // Longer than the ack timeout, but it says so, and
                        // often enough that a stalled machine is no excuse.
                        for _ in 0..30 {
                            sleep(delivery.ack_timeout() / 20).await;
                            delivery.extend().await.map_err(|e| e.to_string())?;
                        }
                    }
                    let verdict = match delivery.ack().await {
                        Ok(()) => "accepted",
                        Err(ClientError::StaleDelivery) => "stale",
                        Err(_) => "failed",
                    };
                    note(&format!("attempt {attempt} {verdict}"))
                });
            }
        }
        "hang" => {
            let mut sink = EmergentSink::connect(&name).await?;
            let mut deliveries = sink.subscribe_durable("task.requested", 1).await?;
            while let Some(delivery) = deliveries.next().await {
                note(&format!("attempt {}", delivery.attempt())).map_err(anyhow::Error::msg)?;
                std::future::pending::<()>().await;
            }
        }
        "live" => {
            let mut handler = EmergentHandler::connect(&name).await?;
            let outcome = match handler.subscribe("task.requested").await {
                Ok(_) => "subscribed".to_string(),
                Err(error) => error.to_string(),
            };
            note(&outcome).map_err(anyhow::Error::msg)?;
        }
        "mismatch" => {
            let mut handler = EmergentHandler::connect(&name).await?;
            let outcome = match handler.subscribe_durable("task.other", 1).await {
                Ok(_) => "subscribed".to_string(),
                Err(error) => error.to_string(),
            };
            note(&outcome).map_err(anyhow::Error::msg)?;
        }
        other => anyhow::bail!("unknown role {other}"),
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// The engine side
// ---------------------------------------------------------------------------

struct Lab {
    dir: TempDir,
    config: PathBuf,
    child: Child,
}

/// A `[[handlers]]` or `[[sinks]]` table running [`worker`] in this role.
fn primitive(
    table: &str,
    name: &str,
    role: &str,
    journal: &Path,
    extra: &str,
) -> anyhow::Result<String> {
    Ok(format!(
        r#"
[[{table}]]
name = "{name}"
path = "{}"
args = ["worker", "--exact", "--ignored", "--nocapture"]
env = {{ ROLE = "{role}", JOURNAL = "{}" }}
{extra}
"#,
        std::env::current_exe()?.display(),
        journal.display()
    ))
}

const WORKER: &str = r#"
subscribes = ["task.requested"]
publishes = ["task.finished"]
durable = true
durable_max_deliveries = 3
durable_retry_backoff_ms = 20
restart = "on-failure"
restart_backoff_ms = 20
restart_max_retries = 20
"#;

/// A rate limit no test meets by accident.
const FAST: &str = "requests_per_second = 100000\nburst_size = 10000";

impl Lab {
    async fn start(role: &str, extra: &str) -> anyhow::Result<Self> {
        let dir = tempfile::tempdir()?;
        let worker = primitive(
            "handlers",
            "worker",
            role,
            &dir.path().join("journal"),
            extra,
        )?;
        Self::start_with(dir, &worker, FAST).await
    }

    async fn start_with(dir: TempDir, primitives: &str, rate: &str) -> anyhow::Result<Self> {
        let config = dir.path().join("emergent.toml");
        fs::write(
            &config,
            format!(
                r#"
[engine]
socket_path = "{}"
api_port = 0
{rate}

[event_store]
json_log_dir = "{}"
sqlite_path = "{}"
{primitives}
"#,
                dir.path().join("engine.sock").display(),
                dir.path().join("logs").display(),
                dir.path().join("events.db").display(),
            ),
        )?;
        let child = Self::launch(dir.path(), &config).await?;
        Ok(Self { dir, config, child })
    }

    async fn launch(dir: &Path, config: &Path) -> anyhow::Result<Child> {
        let log = dir.join("engine.log");
        let mut child = Command::new(env!("CARGO_BIN_EXE_emergent"))
            .args(["--log-stdout", "--config"])
            .arg(config)
            .stdout(fs::File::create(&log)?)
            .env("RUST_LOG", "emergent=info,emergent_engine=info")
            .env("XDG_DATA_HOME", dir)
            .env("XDG_CONFIG_HOME", dir)
            .env("XDG_CONFIG_DIRS", dir)
            .kill_on_drop(true)
            .spawn()?;
        timeout(PATIENCE, async {
            while !fs::read_to_string(&log)?.contains("Engine ready") {
                if let Some(status) = child.try_wait()? {
                    anyhow::bail!("engine exited with {status}: {}", fs::read_to_string(&log)?);
                }
                sleep(Duration::from_millis(10)).await;
            }
            Ok(())
        })
        .await??;
        Ok(child)
    }

    async fn signal(&mut self, signal: Signal) -> anyhow::Result<()> {
        let pid = self.child.id().context("engine already gone")?;
        kill(Pid::from_raw(i32::try_from(pid)?), signal)?;
        timeout(PATIENCE, self.child.wait()).await??;
        Ok(())
    }

    async fn restart(&mut self) -> anyhow::Result<()> {
        self.child = Self::launch(self.dir.path(), &self.config).await?;
        Ok(())
    }

    fn socket(&self) -> PathBuf {
        self.dir.path().join("engine.sock")
    }

    async fn publish(&self, tasks: &[&str]) -> anyhow::Result<()> {
        let source = EmergentSource::connect_to("tester", &self.socket()).await?;
        for task in tasks {
            source
                .publish_ack(
                    EmergentMessage::new("task.requested").with_payload(json!({ "task": task })),
                )
                .await?;
        }
        Ok(())
    }

    fn journal(&self) -> Vec<String> {
        fs::read_to_string(self.dir.path().join("journal"))
            .unwrap_or_default()
            .lines()
            .map(String::from)
            .collect()
    }

    fn count(&self, line: &str) -> usize {
        self.journal().iter().filter(|l| *l == line).count()
    }

    async fn journal_until(&self, done: impl Fn(&[String]) -> bool) -> anyhow::Result<()> {
        let wait = async {
            while !done(&self.journal()) {
                sleep(Duration::from_millis(10)).await;
            }
        };
        if timeout(PATIENCE, wait).await.is_err() {
            anyhow::bail!(
                "journal never got there: {:?}\n{}",
                self.journal(),
                fs::read_to_string(self.dir.path().join("engine.log"))?
            );
        }
        Ok(())
    }

    fn query<T: rusqlite::types::FromSql>(&self, sql: &str) -> anyhow::Result<T> {
        let db = Connection::open(self.dir.path().join("events.db"))?;
        Ok(db.query_row(sql, [], |row| row.get(0))?)
    }

    async fn until_nothing_is_held(&self) -> anyhow::Result<()> {
        let wait = async {
            while self.query::<u64>("SELECT COUNT(*) FROM durable_deliveries")? != 0 {
                sleep(Duration::from_millis(10)).await;
            }
            Ok::<_, anyhow::Error>(())
        };
        match timeout(PATIENCE, wait).await {
            Ok(result) => result,
            Err(_) => anyhow::bail!(
                "events still held; journal {:?}\n{}",
                self.journal(),
                fs::read_to_string(self.dir.path().join("engine.log"))?
            ),
        }
    }

    /// The payload of the one dead letter for this task.
    fn dead_letter(&self, task: &str) -> anyhow::Result<Value> {
        let text: String = self.query(&format!(
            "SELECT payload_json FROM events WHERE message_type = 'system.dead.worker'
             AND payload_json LIKE '%\"task\":\"{task}\"%'"
        ))?;
        Ok(serde_json::from_str(&text)?)
    }

    fn finished(&self, task: &str) -> anyhow::Result<u64> {
        self.query(&format!(
            "SELECT COUNT(*) FROM events WHERE message_type = 'task.finished'
             AND payload_json LIKE '%\"{task}\"%'"
        ))
    }
}

/// The failure this feature exists for: a worker killed mid-task used to come
/// back to an empty queue.
#[tokio::test]
async fn a_task_survives_its_worker_being_killed() -> anyhow::Result<()> {
    let lab = Lab::start("helper", WORKER).await?;
    lab.publish(&["crash-once", "plain"]).await?;
    lab.until_nothing_is_held().await?;
    assert_eq!(lab.count("start crash-once"), 2);
    assert_eq!(lab.count("start plain"), 1);
    assert_eq!(lab.finished("crash-once")?, 1);
    assert_eq!(lab.finished("plain")?, 1);
    Ok(())
}

#[tokio::test]
async fn an_event_that_keeps_failing_becomes_a_dead_letter_and_blocks_nobody() -> anyhow::Result<()>
{
    let dir = tempfile::tempdir()?;
    let journal = dir.path().join("journal");
    let mut primitives = primitive("handlers", "worker", "helper", &journal, WORKER)?;
    primitives += &primitive(
        "sinks",
        "undertaker",
        "sink",
        &journal,
        "subscribes = [\"system.dead.worker\"]\ndurable = true\nrestart = \"on-failure\"",
    )?;
    let lab = Lab::start_with(dir, &primitives, FAST).await?;
    lab.publish(&["poison", "refuse", "plain"]).await?;
    lab.until_nothing_is_held().await?;

    assert_eq!(lab.count("start poison"), 3);
    assert_eq!(lab.count("start refuse"), 3);
    assert_eq!(lab.finished("plain")?, 1);
    let poison = lab.dead_letter("poison")?;
    assert_eq!(poison["deliveries"], 3);
    assert_eq!(poison["message"]["message_type"], "task.requested");
    assert_eq!(
        poison["reason"],
        "the worker disconnected before acknowledging it"
    );
    assert_eq!(lab.dead_letter("refuse")?["reason"], "no such customer");
    // Both letters reached the durable sink, once each.
    assert_eq!(lab.count("sink ?"), 2);
    Ok(())
}

/// A live subscriber's queue holds 100 pushes and drops the rest while every
/// publisher still gets its acknowledgement.
#[tokio::test]
async fn a_burst_far_beyond_the_push_queue_is_delivered_exactly_once() -> anyhow::Result<()> {
    const COUNT: usize = 2000;
    let lab = Lab::start("concurrent", WORKER).await?;
    let tasks: Vec<String> = (0..COUNT).map(|n| format!("n{n}")).collect();
    lab.publish(&tasks.iter().map(String::as_str).collect::<Vec<_>>())
        .await?;
    lab.until_nothing_is_held().await?;
    let mut done = lab.journal();
    done.sort_unstable();
    let mut expected: Vec<String> = tasks.iter().map(|t| format!("done {t}")).collect();
    expected.sort_unstable();
    assert_eq!(done, expected);
    Ok(())
}

/// A worker's output shares a rate limit with its requests for more work. Going
/// over it has to slow the worker down, not count as failing the event.
#[tokio::test]
async fn a_rate_limited_worker_slows_down_instead_of_failing_events() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let journal = dir.path().join("journal");
    let worker = primitive("handlers", "worker", "helper", &journal, WORKER)?;
    let lab = Lab::start_with(dir, &worker, "requests_per_second = 100\nburst_size = 5").await?;
    let tasks: Vec<String> = (0..40).map(|n| format!("n{n}")).collect();
    let tasks: Vec<&str> = tasks.iter().map(String::as_str).collect();
    // Each call is a new connection, so the publisher stays under the limit.
    for few in tasks.chunks(3) {
        lab.publish(few).await?;
    }
    lab.until_nothing_is_held().await?;
    assert_eq!(lab.journal().len(), tasks.len(), "{:?}", lab.journal());
    Ok(())
}

#[tokio::test]
async fn a_task_survives_the_engine_being_killed() -> anyhow::Result<()> {
    let mut lab = Lab::start(
        "hang",
        &WORKER.replace("publishes = [\"task.finished\"]", ""),
    )
    .await?;
    lab.publish(&["a"]).await?;
    lab.journal_until(|j| j.len() == 1).await?;
    lab.signal(Signal::SIGKILL).await?;
    lab.restart().await?;
    lab.journal_until(|j| j.len() == 2).await?;
    assert_eq!(lab.journal(), ["attempt 1", "attempt 2"]);
    Ok(())
}

#[tokio::test]
async fn an_orderly_restart_does_not_use_up_an_attempt() -> anyhow::Result<()> {
    let extra = WORKER.replace("publishes = [\"task.finished\"]", "");
    let mut lab = Lab::start("hang", &extra).await?;
    lab.publish(&["a"]).await?;
    for run in 1..=2 {
        lab.journal_until(|j| j.len() == run).await?;
        lab.signal(Signal::SIGTERM).await?;
        lab.restart().await?;
    }
    lab.journal_until(|j| j.len() == 3).await?;
    assert_eq!(lab.journal(), ["attempt 1"; 3]);
    Ok(())
}

#[tokio::test]
async fn a_late_acknowledgement_is_refused_and_extending_prevents_it() -> anyhow::Result<()> {
    let extra = format!("{WORKER}\ndurable_ack_timeout_ms = 1500");
    let lab = Lab::start("slow-once", &extra).await?;
    lab.publish(&["a"]).await?;
    lab.until_nothing_is_held().await?;
    lab.journal_until(|j| j.len() == 3).await?;
    assert_eq!(
        lab.journal(),
        ["attempt 2 started", "attempt 1 stale", "attempt 2 accepted"]
    );
    Ok(())
}

/// `publish` returns before the engine answers. An event whose output was
/// refused must not be acknowledged as if its work were complete.
#[tokio::test]
async fn an_event_is_not_acknowledged_when_its_output_was_refused() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let worker = primitive(
        "handlers",
        "worker",
        "helper",
        &dir.path().join("journal"),
        WORKER,
    )?;
    // Strict declarations are what refuses the publish here.
    let primitives = format!(
        "{worker}\n[[sources]]\nname = \"tester\"\npath = \"/bin/true\"\nenabled = false\n"
    );
    let mut lab = Lab::start_with(dir, &primitives, FAST).await?;
    lab.publish(&["undeclared"]).await?;
    lab.until_nothing_is_held().await?;
    assert_eq!(
        lab.count("start undeclared"),
        1,
        "allowed with enforcement off"
    );

    lab.signal(Signal::SIGTERM).await?;
    let text = fs::read_to_string(&lab.config)?;
    // The first run left a held event behind for the strict run to work on,
    // because a client the engine did not start cannot publish under strict.
    seed(&lab, "undeclared")?;
    fs::write(
        &lab.config,
        text.replace("[engine]", "[engine]\nenforce_declarations = \"strict\""),
    )?;
    lab.restart().await?;
    lab.until_nothing_is_held().await?;
    assert_eq!(lab.count("start undeclared"), 1 + 3);
    let reason = lab.dead_letter("undeclared")?["reason"].clone();
    ensure!(
        reason
            .as_str()
            .is_some_and(|r| r.contains("did not take 1")),
        "{reason}"
    );
    Ok(())
}

/// Put an event in a stopped engine's queue.
fn seed(lab: &Lab, task: &str) -> anyhow::Result<()> {
    let message = EmergentMessage::new("task.requested")
        .with_source("tester")
        .with_payload(json!({ "task": task }));
    Connection::open(lab.dir.path().join("events.db"))?.execute(
        "INSERT INTO durable_deliveries(subscription, event_id, message_type, envelope)
         VALUES ('worker', ?1, 'task.requested', ?2)",
        [message.id.to_string(), serde_json::to_string(&message)?],
    )?;
    Ok(())
}

#[tokio::test]
async fn a_program_that_would_not_acknowledge_is_refused_at_startup() -> anyhow::Result<()> {
    for (role, expected) in [
        (
            "live",
            "is durable, so it cannot subscribe to 'task.requested' live",
        ),
        ("mismatch", "make them the same"),
    ] {
        let lab = Lab::start(role, WORKER).await?;
        lab.journal_until(|j| !j.is_empty()).await?;
        let journal = lab.journal();
        ensure!(journal[0].contains(expected), "{role}: {journal:?}");
    }
    Ok(())
}

#[tokio::test]
async fn nobody_else_can_take_a_primitives_events() -> anyhow::Result<()> {
    let extra = WORKER.replace("publishes = [\"task.finished\"]", "");
    let lab = Lab::start("hang", &extra).await?;
    let mut impostor = EmergentHandler::connect_to("worker", &lab.socket()).await?;
    let refused = impostor.subscribe_durable("task.requested", 1).await;
    ensure!(
        refused.as_ref().is_err_and(|e| e
            .to_string()
            .contains("only to a primitive this engine started")),
        "{:?}",
        refused.err()
    );
    // A wildcard sees the event itself but not the doorbell.
    let mut everything = EmergentSink::connect_to("tail", &lab.socket()).await?;
    let mut stream = everything.subscribe("*").await?;
    lab.publish(&["a", "b"]).await?;
    let mut seen = Vec::new();
    while seen.len() < 2 {
        let message = timeout(PATIENCE, stream.next())
            .await?
            .context("stream ended")?;
        seen.push(message.message_type.to_string());
    }
    assert_eq!(seen, ["task.requested"; 2]);
    Ok(())
}
