# Advanced Examples

Pipelines that demonstrate event-driven patterns beyond linear chains: fan-in, fan-out, stateful transformation, and real-time browser integration.

## test-progress

A Python handler streams cargo-nextest output to a TypeScript console sink.
The sink reports gaps, idle timeouts and failed runs. See the
[setup and run guide](../../docs/streaming.md#try-it-with-a-live-test-run).

## Bluesky Live

[Open Starfield](https://starfield.govcraft.ai/) or [run it locally](bluesky-live/). Explore the topic map or follow the
flow of posts, replies, reposts and likes. Emergent groups posts with a local multilingual model,
spots bursts and checks whether attention holds for another ten seconds.

## Liquidity Ocean

[Watch live order books](liquidity-ocean/) from Coinbase and Kraken. Two
WebSocket handlers stream ordered chunks into a pair of depth handlers.
A separate detector triggers a slow-motion replay beside the live ocean
when liquidity drops sharply at one price.

## Weather radar

[Stream a live NEXRAD volume](radar/) or replay a recorded Oregon sweep.
Skip one sector to see the difference between missing coverage and a
received ray with no plotted return.

## Parcel sorter

[Run three simulated conveyor belts](parcel-sorter/) against real marketplace
handlers. Repeat a scan, rescue a delayed parcel or watch the join expire.

## WikiPulse

Watch live Wikipedia revisions spiral inward from language codes. A Python
source publishes one event per revision to the marketplace SSE sink.
[Run the pipeline or preview recorded edits offline](wikipulse/).

## system-monitor

Six exec-sources poll system metrics (CPU, memory, load, disk usage, disk I/O, network I/O) on independent intervals. All converge on a stateful Python handler that computes per-second rates from cumulative counters (fan-in), then fans out to a live SSE dashboard and console output.

```
exec-source (cpu)     ──┐
exec-source (memory)  ──┤
exec-source (load)    ──┤
exec-source (disk)    ──┼→ Python handler (stateful deltas) ──┬→ sse-sink (browser dashboard)
exec-source (disk-io) ──┤                                     └→ exec-sink (console)
exec-source (net-io)  ──┘
```

### Prerequisites

```bash
emergent marketplace install exec-source exec-sink sse-sink
```

### Usage

Run from the repo root:

```bash
emergent --config ./config/advanced-examples/system-monitor/emergent.toml
```

The pipeline auto-starts a web server on port 8080. Open http://localhost:8080 to see live metrics with sparkline charts. The SSE sink pushes updates on port 8081.

To run from a different directory, set the dashboard path:

```bash
export EMERGENT_DASHBOARD_DIR=/path/to/emergent/config/advanced-examples/system-monitor
emergent --config /path/to/emergent/config/advanced-examples/system-monitor/emergent.toml
```

### What this demonstrates

- **Fan-in**: Six independent sources converge on one handler. No routing logic — they all publish metric types, the handler subscribes to all of them.
- **Fan-out**: One handler's output goes to multiple sinks simultaneously. Add a third sink (Slack alerts, file logging) without modifying any existing primitive.
- **Stateful handler**: The Python handler (`metric_formatter.py`) maintains state across messages to compute per-second deltas from cumulative OS counters (CPU, disk I/O, network I/O). This is the pattern for writing custom handlers with any SDK — contrast with stateless marketplace primitives like exec-handler.
- **Mixed primitives**: Marketplace exec-sources for data collection, a custom Python handler for domain logic, marketplace sinks for output. Each piece uses the best tool for the job.
- **Independent intervals**: Each source polls at its own rate. No orchestrator coordinating timing.
- **Decoupled extensibility**: Add a new metric source by adding one `[[sources]]` block. The handler and sinks don't change.

## game-of-life

Conway's Game of Life as an event-driven pipeline. A one-shot source seeds the grid, a timer drives generations, and a stateful Python handler evolves the world. Complex patterns — gliders, oscillators, spaceships — emerge from four simple rules applied to a pub-sub message stream.

```
exec-source (seed, one-shot) ──→ Python handler (world state + rules) ──┬→ sse-sink (canvas)
exec-source (clock, 150ms)   ──┘                                        └→ exec-sink (console)
```

### Prerequisites

```bash
emergent marketplace install exec-source exec-sink sse-sink
```

### Usage

Run from the repo root:

```bash
emergent --config ./config/advanced-examples/game-of-life/emergent.toml
```

Open http://localhost:8082 to watch. The default pattern (r-pentomino) evolves for ~1100 generations before stabilizing into gliders and oscillators.

Switch patterns with an environment variable:

```bash
LIFE_PATTERN=gosper-gun emergent --config ./config/advanced-examples/game-of-life/emergent.toml
```

Available patterns: `glider`, `blinker`, `pulsar`, `r-pentomino`, `acorn`, `gosper-gun`.

To run from a different directory, set the dashboard path:

```bash
export EMERGENT_DASHBOARD_DIR=/path/to/emergent/config/advanced-examples/game-of-life
emergent --config /path/to/emergent/config/advanced-examples/game-of-life/emergent.toml
```

### What this demonstrates

- **Stateful transformation**: The Python handler (`world.py`) maintains a full grid across messages, applying Game of Life rules on each tick. This is the pattern for any handler that needs to accumulate or evolve state over time.
- **One-shot seeding**: The seed source fires once and exits. The timer continues driving the simulation indefinitely. Sources are independent — adding or removing one doesn't affect the others.
- **Emergent complexity**: Four simple rules, one handler, two sinks. Gliders navigate across the grid, oscillators pulse, and spaceships fly — all from a single seed event flowing through a pub-sub pipeline. The complex behavior emerges from the rules, not from the topology.
- **Real-time streaming**: The SSE sink pushes every generation to the browser. The canvas renders incrementally (only changed cells), keeping frame rate smooth at 150ms intervals.
- **Environment-driven configuration**: The `LIFE_PATTERN` variable selects the seed pattern without changing any config or code — the exec-source shell command reads it directly.

## reaction-diffusion

The Gray-Scott model: two chemicals diffuse and react on a grid, creating Turing patterns — the same math behind animal skin markings. A Rust script handler (using `cargo -Zscript`, no build step) computes the simulation with rayon parallelism across CPU cores, publishing each frame via SSE to a browser canvas with a heat-map palette.

```
exec-source (seed, one-shot) ──→ Rust handler (Gray-Scott + rayon) ──→ sse-sink (canvas)
exec-source (clock, 30ms)    ──┘
```

### Prerequisites

```bash
emergent marketplace install exec-source sse-sink
```

Requires Rust nightly for `cargo -Zscript` (single-file scripts with inline dependencies).

### Usage

Run from the repo root:

```bash
emergent --config ./config/advanced-examples/reaction-diffusion/emergent.toml
```

Open http://localhost:8084 to watch patterns emerge. The simulation runs 16 substeps per frame at ~33fps.

Switch presets with an environment variable:

```bash
RD_PRESET=maze emergent --config ./config/advanced-examples/reaction-diffusion/emergent.toml
```

Available presets: `mitosis`, `coral`, `maze`, `holes`, `ripple`, `spots`, `worms`.

To run from a different directory, set the dashboard path:

```bash
export EMERGENT_DASHBOARD_DIR=/path/to/emergent/config/advanced-examples/reaction-diffusion
emergent --config /path/to/emergent/config/advanced-examples/reaction-diffusion/emergent.toml
```

### What this demonstrates

- **Rust script handler**: A single `.rs` file with inline `Cargo.toml` dependencies, run via `cargo +nightly -Zscript`. No workspace entry, no build step, no Cargo.toml file — just a script next to the config. First run compiles and caches; subsequent runs start instantly.
- **Parallel computation**: Rayon parallelizes the Gray-Scott simulation across CPU cores. Each row of the 100x140 grid is computed independently, enabling 16 substeps per 30ms frame (~530 simulation steps/sec).
- **Multi-SDK showcase**: The three advanced examples use three different approaches — marketplace exec-handler (jq), Python SDK (`run_handler`), and Rust script. Same engine, same pub-sub protocol, best tool for each job.
- **Emergent complexity**: Two chemicals, four parameters (diffusion rates, feed, kill). Spots, stripes, coral, and labyrinths self-organize from uniform initial conditions — the same instability mechanism Turing proposed for biological morphogenesis.
