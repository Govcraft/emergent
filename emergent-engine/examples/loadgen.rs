//! End-to-end load generator for a running Emergent engine.
//!
//! Connects `--publishers` sources and `--subscribers` sinks to the engine's
//! socket as hand-run primitives, publishes `--messages` per publisher and
//! reports what came out the other side: delivered throughput, end-to-end
//! latency percentiles, what the engine refused, and the engine's own CPU time
//! and memory over the run when `--engine-pid` is given.
//!
//! ```text
//! emergent --config bench.toml &
//! cargo run --release -p emergent-engine --example loadgen -- \
//!     --socket /tmp/bench.sock --engine-pid $! \
//!     --publishers 4 --subscribers 2 --messages 20000
//! ```
//!
//! The engine limits each connection to 100 requests a second by default, so
//! a throughput run needs a config that lifts the limit:
//!
//! ```toml
//! [engine]
//! socket_path = "/tmp/bench.sock"
//! api_port = 0
//! requests_per_second = 1000000
//! burst_size = 1000000
//! ```
//!
//! Without `--rate` each publisher runs closed-loop, as fast as the engine
//! answers, which measures throughput. With `--rate N` each publisher paces
//! itself to N messages a second, which is the only setting under which the
//! latency figures mean anything. `--mode ack` publishes with `publish_ack`.
//!
//! `--idle N --hold SECS` connects N subscribers to topics nothing publishes
//! on and holds them, for measuring what a connected primitive costs the
//! engine at rest.
//!
//! Run each comparison several times and interleave the variants: on a shared
//! machine single runs differ by 15 to 20 percent.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use emergent_client::{EmergentMessage, EmergentSink, EmergentSource};
use serde_json::json;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Fire,
    Ack,
}

struct Options {
    socket: PathBuf,
    publishers: usize,
    subscribers: usize,
    messages: u64,
    payload_bytes: usize,
    mode: Mode,
    rate: Option<f64>,
    engine_pid: Option<u32>,
    topic: String,
    idle: usize,
    hold: Option<Duration>,
    json: bool,
}

fn usage() -> ! {
    eprintln!(
        "usage: loadgen --socket PATH [--publishers N] [--subscribers N] [--messages N]\n\
         \x20              [--payload-bytes N] [--mode fire|ack] [--rate MSGS_PER_SEC]\n\
         \x20              [--engine-pid PID] [--topic NAME] [--idle N] [--hold SECS] [--json]"
    );
    std::process::exit(2);
}

fn parse() -> Options {
    let mut options = Options {
        socket: PathBuf::new(),
        publishers: 1,
        subscribers: 1,
        messages: 10_000,
        payload_bytes: 256,
        mode: Mode::Fire,
        rate: None,
        engine_pid: None,
        topic: "bench.event".to_string(),
        idle: 0,
        hold: None,
        json: false,
    };
    let mut args = std::env::args().skip(1);
    while let Some(flag) = args.next() {
        let mut value = || args.next().unwrap_or_else(|| usage());
        match flag.as_str() {
            "--socket" => options.socket = PathBuf::from(value()),
            "--publishers" => options.publishers = value().parse().unwrap_or_else(|_| usage()),
            "--subscribers" => options.subscribers = value().parse().unwrap_or_else(|_| usage()),
            "--messages" => options.messages = value().parse().unwrap_or_else(|_| usage()),
            "--payload-bytes" => {
                options.payload_bytes = value().parse().unwrap_or_else(|_| usage());
            }
            "--mode" => {
                options.mode = match value().as_str() {
                    "fire" => Mode::Fire,
                    "ack" => Mode::Ack,
                    _ => usage(),
                }
            }
            "--rate" => options.rate = Some(value().parse().unwrap_or_else(|_| usage())),
            "--engine-pid" => {
                options.engine_pid = Some(value().parse().unwrap_or_else(|_| usage()))
            }
            "--topic" => options.topic = value(),
            "--idle" => options.idle = value().parse().unwrap_or_else(|_| usage()),
            "--hold" => {
                options.hold = Some(Duration::from_secs_f64(
                    value().parse().unwrap_or_else(|_| usage()),
                ));
            }
            "--json" => options.json = true,
            _ => usage(),
        }
    }
    if options.socket.as_os_str().is_empty() {
        usage();
    }
    options
}

/// CPU time and memory of one process, read from `/proc`.
#[derive(Clone, Copy, Default)]
struct ProcSample {
    cpu_ticks: u64,
    rss_kb: u64,
    hwm_kb: u64,
    threads: u64,
}

fn sample(pid: u32) -> Option<ProcSample> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // Fields after the parenthesised command name, which may contain spaces.
    let rest = stat.rsplit_once(')')?.1;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    let utime: u64 = fields.get(11)?.parse().ok()?;
    let stime: u64 = fields.get(12)?.parse().ok()?;
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let field = |name: &str| -> u64 {
        status
            .lines()
            .find_map(|line| line.strip_prefix(name))
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|value| value.parse().ok())
            .unwrap_or(0)
    };
    Some(ProcSample {
        cpu_ticks: utime + stime,
        rss_kb: field("VmRSS:"),
        hwm_kb: field("VmHWM:"),
        threads: field("Threads:"),
    })
}

fn percentile(sorted: &[u64], p: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let rank = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[rank.min(sorted.len() - 1)]
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let options = parse();
    // The SDK logs to a per-primitive file unless a subscriber is installed.
    // Hundreds of benchmark connections should leave nothing behind.
    let _ = tracing::subscriber::set_global_default(tracing::subscriber::NoSubscriber::default());
    let epoch = Instant::now();
    let expected_per_sub = options.messages * options.publishers as u64;

    // Idle subscribers hold a connection and a subscription nothing publishes
    // to. They exist to measure what a connected primitive costs the engine.
    let mut idle = Vec::new();
    for index in 0..options.idle {
        let mut sink = EmergentSink::connect_to(&format!("idle-{index}"), &options.socket).await?;
        let stream = sink.subscribe([format!("idle.topic.{index}")]).await?;
        idle.push((sink, stream));
    }

    let received = Arc::new(AtomicU64::new(0));
    let mut subscribers = Vec::new();
    for index in 0..options.subscribers {
        let mut sink =
            EmergentSink::connect_to(&format!("bench-sink-{index}"), &options.socket).await?;
        let mut stream = sink.subscribe([options.topic.as_str()]).await?;
        let received = Arc::clone(&received);
        subscribers.push(tokio::spawn(async move {
            let _sink = sink;
            let mut latencies = Vec::with_capacity(expected_per_sub as usize);
            let mut seen = 0u64;
            while seen < expected_per_sub {
                // Losses are possible, so give up after a quiet spell rather
                // than wait for messages that were dropped.
                let next = tokio::time::timeout(Duration::from_secs(3), stream.next()).await;
                let Ok(Some(message)) = next else { break };
                let now = epoch.elapsed().as_nanos() as u64;
                if let Some(sent) = message.payload.get("t").and_then(serde_json::Value::as_u64) {
                    latencies.push(now.saturating_sub(sent));
                }
                seen += 1;
                received.fetch_add(1, Ordering::Relaxed);
            }
            latencies
        }));
    }

    if let Some(hold) = options.hold {
        // Census mode: connections are up and idle; hold them for a snapshot.
        if let Some(pid) = options.engine_pid
            && let Some(at_rest) = sample(pid)
        {
            println!(
                "holding {} idle + {} subscribers: engine rss {} kB, threads {}",
                options.idle, options.subscribers, at_rest.rss_kb, at_rest.threads
            );
        }
        tokio::time::sleep(hold).await;
        return Ok(());
    }

    let pad = "x".repeat(options.payload_bytes);
    let before = options.engine_pid.and_then(sample);
    let started = Instant::now();

    let mut publishers = Vec::new();
    for index in 0..options.publishers {
        let source =
            EmergentSource::connect_to(&format!("bench-source-{index}"), &options.socket).await?;
        let topic = options.topic.clone();
        let pad = pad.clone();
        let (mode, rate, messages) = (options.mode, options.rate, options.messages);
        publishers.push(tokio::spawn(async move {
            let interval = rate.map(|per_second| Duration::from_secs_f64(1.0 / per_second));
            let begun = Instant::now();
            let mut failed = 0u64;
            for seq in 0..messages {
                if let Some(interval) = interval {
                    let due = begun + interval.mul_f64(seq as f64);
                    tokio::time::sleep_until(due.into()).await;
                }
                let message = EmergentMessage::new(&topic).with_payload(json!({
                    "seq": seq,
                    "t": epoch.elapsed().as_nanos() as u64,
                    "pad": pad,
                }));
                let sent = match mode {
                    Mode::Fire => source.publish(message).await,
                    Mode::Ack => source.publish_ack(message).await,
                };
                if sent.is_err() {
                    failed += 1;
                }
            }
            // Disconnect drains the publish queue, so the stats are final.
            let _ = source.disconnect().await;
            (source.publish_stats(), failed)
        }));
    }

    let mut accepted = 0u64;
    let mut rejected = 0u64;
    let mut unanswered = 0u64;
    let mut failed = 0u64;
    for publisher in publishers {
        let (stats, errors) = publisher.await?;
        accepted += stats.accepted;
        rejected += stats.rejected;
        unanswered += stats.unanswered;
        failed += errors;
    }
    let publish_elapsed = started.elapsed();

    let mut latencies = Vec::new();
    for subscriber in subscribers {
        latencies.extend(subscriber.await?);
    }
    let after = options.engine_pid.and_then(sample);

    let delivered = received.load(Ordering::Relaxed);
    let expected = expected_per_sub * options.subscribers as u64;
    let published = options.messages * options.publishers as u64;
    let publish_secs = publish_elapsed.as_secs_f64();
    latencies.sort_unstable();
    let micros = |nanos: u64| nanos as f64 / 1_000.0;
    let engine_cpu_ms = match (before, after) {
        // USER_HZ is 100 on every Linux the engine supports.
        (Some(b), Some(a)) => Some((a.cpu_ticks - b.cpu_ticks) * 10),
        _ => None,
    };

    if options.json {
        println!(
            "{}",
            json!({
                "publishers": options.publishers,
                "subscribers": options.subscribers,
                "messages_per_publisher": options.messages,
                "payload_bytes": options.payload_bytes,
                "mode": if options.mode == Mode::Fire { "fire" } else { "ack" },
                "rate_per_publisher": options.rate,
                "published": published,
                "publish_secs": publish_secs,
                "publish_rate": published as f64 / publish_secs,
                "accepted": accepted,
                "rejected": rejected,
                "unanswered": unanswered,
                "publish_errors": failed,
                "delivered": delivered,
                "expected_deliveries": expected,
                "latency_us": {
                    "p50": micros(percentile(&latencies, 0.50)),
                    "p90": micros(percentile(&latencies, 0.90)),
                    "p99": micros(percentile(&latencies, 0.99)),
                    "p999": micros(percentile(&latencies, 0.999)),
                    "max": micros(latencies.last().copied().unwrap_or(0)),
                },
                "engine_cpu_ms": engine_cpu_ms,
                "engine_cpu_us_per_message": engine_cpu_ms
                    .map(|ms| ms as f64 * 1_000.0 / published.max(1) as f64),
                "engine_rss_kb": after.map(|a| a.rss_kb),
                "engine_hwm_kb": after.map(|a| a.hwm_kb),
                "engine_threads": after.map(|a| a.threads),
            })
        );
        return Ok(());
    }

    println!(
        "published {published} in {publish_secs:.3}s = {:.0} msg/s ({} publishers, {} mode)",
        published as f64 / publish_secs,
        options.publishers,
        if options.mode == Mode::Fire {
            "fire"
        } else {
            "ack"
        },
    );
    if options.mode == Mode::Fire {
        println!(
            "engine answers: accepted {accepted}, rejected {rejected}, unanswered {unanswered}"
        );
    }
    if failed > 0 {
        println!("publish calls that returned an error: {failed}");
    }
    println!(
        "delivered {delivered} of {expected} ({} subscribers), lost {}",
        options.subscribers,
        expected.saturating_sub(delivered)
    );
    println!(
        "latency us: p50 {:.0}  p90 {:.0}  p99 {:.0}  p99.9 {:.0}  max {:.0}",
        micros(percentile(&latencies, 0.50)),
        micros(percentile(&latencies, 0.90)),
        micros(percentile(&latencies, 0.99)),
        micros(percentile(&latencies, 0.999)),
        micros(latencies.last().copied().unwrap_or(0)),
    );
    if let (Some(ms), Some(a)) = (engine_cpu_ms, after) {
        println!(
            "engine: cpu {ms} ms ({:.1} us/msg), rss {} kB, peak {} kB, threads {}",
            ms as f64 * 1_000.0 / published.max(1) as f64,
            a.rss_kb,
            a.hwm_kb,
            a.threads
        );
    }
    Ok(())
}
