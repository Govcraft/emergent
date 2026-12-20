---
name: emergent
description: >
  Design and build systems on the Emergent event-driven workflow engine the
  idiomatic way, where behavior lives in the topology rather than inside
  primitives. Use this skill whenever Emergent, emergent.toml, Sources,
  Handlers, or Sinks come up; whenever the user wants a pipeline, workflow,
  automation, agent loop, monitor, or orchestration that will run on Emergent;
  and before writing or editing any emergent.toml or SDK primitive. Use it
  especially when the task sounds like "just write a script for this step" or
  "wire my existing tool into Emergent", because that framing is what produces
  a monolith wearing pub-sub as a costume. Also use when reviewing or
  refactoring an existing topology to judge whether it is genuinely
  event-driven. Use it for Emergent agent loops, model evaluations, Cedar
  authorization and tracking permissions, prohibitions and duties.
---

# Emergent: Designing for Emergence

## What you are actually building

Emergent is not a task runner, not a DAG executor, and not a wrapper around your
script. It is a message fabric where independent processes react to events. The
engine routes, stores, and supervises. It never sequences.

That leads to the one idea this whole skill exists to protect:

> **Behavior lives in the topology, not in the primitives.**
> A primitive is a reflex. The system's intelligence is in what reacts to what.

Here is the test that matters. If your design would still work after you delete
the engine and replace it with a shell pipeline or a cron job, you have not
built an Emergent system. You have built a script with extra steps and paid for
an IPC layer you did not use.

And take the name literally. The goal is a system that does things you did not
write: escalation depth nobody coded, backpressure nobody scheduled, recovery
paths nobody enumerated, all falling out of small primitives reacting locally
plus feedback closing the loop. Conway's Game of Life is the reference model,
not a metaphor. Four rules and a seed produce gliders. Nobody implemented a
glider. Three big sequential steps, however cleanly wired, cannot surprise you
and never will.

## Why decomposition pays (read this before you argue with it)

You will feel pressure to merge steps. It always looks cheaper: one script is
testable standalone, has no event names to invent, and no routing to trust. That
instinct is why almost every Emergent system built by an agent comes out wrong.

The decisive argument is about what you are leaving behind. **A decomposed
topology is not just this workflow, it is a substrate.** Every event you publish
and every handler you write becomes available to behaviors nobody has designed
yet, and a new behavior is then a new subscriber on events that already exist.
Merge those steps and the next requirement means decomposing a script under
pressure, with state and control flow already fused together, which is the
expensive version of this work. A primitive costs a three-line TOML block. That
asymmetry is the whole reason to over-invest in boundaries early.

On top of that, every event boundary hands you four things at no cost:

| Boundary gives you | Because |
|---|---|
| **Observability** | The event store records it. You can read what happened and why, after the fact, without instrumenting anything. |
| **Extensibility** | Anyone can subscribe. New capability means a new primitive and zero edits to existing ones. |
| **Recoverability** | The event is a resume point. Retry becomes a subscriber on the failure event, and replay becomes reading a payload out of the event store and POSTing it back in. |
| **Substitutability** | Either side can be swapped, in any language, without the other noticing. |

Every boundary you skip forfeits all four permanently, for everything inside
that primitive. A 2-hour step that publishes one event at the end is a 2-hour
hole in your system where nothing is observable, nothing is extensible, nothing
resumes, and nothing can be swapped.

That is the trade. Merging is not "simpler," it is buying a little authoring
convenience with all four properties at once.

## Gate 1: the event catalog, before you write any file

Do not open an editor yet. Emit the catalog first, in the conversation, and get
it right. Naming events first is what makes a monolith impossible to write,
because a monolith has only one event and the emptiness of its catalog is
immediately obvious.

For every event, state four things:

```
<domain>.<action>
  fired when:  what became true in the world at this instant
  payload:     the shape, concretely
  published by: which primitive(s)
  consumed by:  which primitive(s)
```

The "fired when" line is the load-bearing one. It must describe a state change
in the world, in one sentence, with no "and". If you cannot write that sentence,
you do not have an event, you have a function call you were about to disguise as
one.

**Name events for what became true, never for what happens next.**
`issue.scored` describes the world and any number of future subscribers can use
it. `issue.ready-for-labeling` describes its consumer, and the moment a second
subscriber wants it for something else the name is a lie it has to work around.
Consumer-coupled names are how a large topology quietly stops being reusable,
which forfeits the main reason you decomposed it. If a name contains a
downstream primitive, a destination, or the word "for", rename it after the
state change instead. A pause that ended is a state change too:
`issue.backoff-elapsed` says what became true, `issue.rescore-due` says what
someone should do about it.

**Reuse before you add.** Check the events you already have before inventing a
primitive. If something upstream already publishes what you need, subscribe to
it. New behavior arriving as a new subscriber on existing events is the system
working as intended, and it is the cheapest change you can possibly make.

Then sketch the topology and label three things explicitly:

- **Feedback edges** (an event re-entering an earlier stage). A topology with no
  cycle is a pipeline, and a pipeline cannot exhibit emergence. If you have
  none, say so and justify it.
- **Fan-out points** (one event, several independent subscribers).
- **Join points** (several events converging, and how they are matched, using explicit
  payload keys for joins and `correlation_id` for tracing).

A cheap sanity check before you move on: count the verbs in the requirement.
"Poll the repo, triage each issue, tag it, and notify the team" has four. If
your catalog has fewer events than the requirement has verbs, you have already
merged something.

Present the catalog, then write config. With a person in the conversation, show
it and let them react before any TOML exists. Working unattended, write it down
first and carry on. The order is the point, not the pause.

## The stopping rules: when is a primitive still too big?

Split until all five hold. They overlap on purpose, because each one catches a
different way of hiding work.

**1. One observable state change.** If you would ever want to see it in the log,
alert on it, or react to it, it is an event boundary. A primitive that changes
the world twice is two primitives.

**2. No branching, no sequencing.** A primitive containing an `if`/`case` that
decides what happens next has stolen routing from the topology. A primitive that
does A then B has stolen sequencing. Both belong outside. Use exclusive predicates for alternative exits.
Independent findings can all match, including a permission and a prohibition. For sequencing, use two
primitives and an event between them.

**3. One irreducible I/O act.** One API call, one transform, one write. The unit
is the smallest thing that could fail on its own, because it is also the
smallest thing you could retry on its own.

**4. Independently resumable.** If you would want to retry, resume, or watch
progress on part of a step, that part is its own primitive. Long duration is the
loudest tell here: a multi-minute timeout on an exec-handler is nearly always a
merged step, and a multi-hour one always is.

**5. Concurrency comes from the topology, never from inside.** This is the rule
agents miss most. To do N things at once you publish one event and let N
handlers subscribe to it. You do not write a script with `&`, `xargs -P`,
`asyncio.gather`, or a thread pool. Internal parallelism is invisible to the
engine, unsupervised, unobservable, and unextendable. Fan-out is how Emergent
expresses concurrency, and fan-in is how it expresses the join.

The corollary is about *where* the concurrency lives. Once an item is in flight,
every handler subscribing to its event runs concurrently, and that breadth is
free. What is not free is having many *items* in flight at once, and two things
cap it. `stream-runner`, the splitter, holds each item until the previous is
acked. And every `exec-handler` and `exec-sink` runs one command at a time, in
arrival order, unless you raise `--max-concurrent`. Both defaults are
deliberate: they buy bounded in-flight work, ordering, and natural backpressure.

So decide the two separately. Breadth per item is always fan-out. Items in
parallel is a choice, and if you want it you split with HTTP fan-out or an SDK
splitter instead, and raise `--max-concurrent` on each per-item handler. What you must not do is respond to "I want parallelism" by
removing the splitter, which leaves you with no way to turn a collection into
events at all.

## Inside a primitive: compose commands, never write programs

The stopping rules say how small a primitive must be. This says what it may be
made of. Take the first rung that expresses the step, and justify every step
down out loud.

1. **A marketplace primitive used as itself.** `stream-runner` to split and
   pace, `http-source` to receive, `jev-handler` to judge, `sse-sink` to push.
   From primitives 0.13.0, use `join-handler` for membership, `timer-handler`
   for deadlines and `once-handler` for duplicate detection. For model calls,
   tools or policy consult [the selection guide](#choosing-a-model-tool-or-policy-primitive)
   before reaching for a shell.
   Flags only, no command. Someone already wrote, tested, and documented this
   behavior, and its events are already in the shape everything else expects.
2. **An exec primitive around one existing command, as an args array.**
   `"--", "jq", "-c", "select(.confidence >= 0.8)"` or
   `"--", "gh", "issue", "edit", ...`. No shell. This is where most of a good
   topology lives: routers, projections, unwraps, guards. A handler whose act
   replaces the payload with its own output usually needs rung 3 instead, to
   carry the item's identity through.
3. **An exec primitive around one shell body holding one act.** Its form is
   `shape | act | shape`, or, for an act that reads no stdin and prints nothing
   (`mv`, `gh issue edit`), `act && shape`. Exactly one command touches the
   world (an API, a model, a file, a queue). Everything else is pure `jq`. The
   shell is there because a pipe needs one, not because there is logic to hold.
4. **An SDK primitive**, only for the three cases in "When a custom primitive
   really is right" at the end of this document.

There is no rung for a script file. A `score.sh` or `triage.py` referenced from
`emergent.toml` is a program the topology cannot see into: its steps publish
nothing, its branches route nothing, and the next requirement means editing it
instead of adding a subscriber. When a script already exists, do not wire it in.
Read it, list the acts it performs, and give each act its own primitive.

A command has become a program when any of these is true. Each tell names its
own split:

| Tell | Split |
|---|---|
| Two commands that each touch the world, joined by `;`, `&&`, or a pipe | Two primitives with an event between them, so the first act is logged and the second is retryable alone |
| `if`, `case`, `[ ... ] &&`, or a ternary that picks what happens next | Two routers with exclusive `jq select()` predicates |
| `for`, `while`, `xargs` over items | `stream-runner`, or a splitter whose loop body only publishes |
| A variable that outlives one pipe, a temp file, a lock | An event carrying that state, or one small accumulator primitive |
| A retry loop or a `sleep` between attempts at the same act | The error topic, a retry guard and a keyed `timer-handler`. See `references/patterns.md` |
| It would read better with a comment explaining its phases | It has phases. Each phase is a primitive |

**One shell idiom is legitimate and worth recognizing.** `exec-handler` replaces
the payload with the command's stdout, so an act whose output does not carry the
item's identity (a model reply, a search result) would orphan it. Capturing the
payload and merging it back is carry-through, not logic:

```
set -o pipefail; p=$(cat); jq -r .prompt <<< "$p" | claude -p | jq -c --argjson orig "$p" '$orig + {severity, confidence}'
```

That is still rung 3: one capture, one act, one merge. The moment a second act
appears between the capture and the merge, split it. Three details in that line
are load-bearing, and each was a real defect before it was a rule:

- **`set -o pipefail` opens every body that contains a pipe.** A pipe reports
  its last command's status, and the last command is `jq`. Without `pipefail` a
  `claude` that fails on auth or the network leaves `jq` reading nothing: exit
  0, empty stdout, no event on either topic, and a `stream-runner` behind it
  stalls for good (or, with `--ack-timeout-ms`, until that item times out). A
  failed `pdftotext | jq -R -s '{text: .}'` is worse, because
  it publishes a success event with empty text. With `pipefail` both publish the
  error topic with the act's own exit code and stderr. It is a shell option, not
  logic. Use `bash -c`, since not every `sh` has it.
- **Take named fields from the act, never `$orig + .`.** Whatever the act prints
  lands on top of the item, so a model reply containing `"number"` or `"path"`
  rewrites the identity every later primitive trusts, and one of them may feed
  it to `mv` or `gh`. `$orig + {severity, confidence}` lets the act contribute
  exactly what you asked it for.
- **The payload rides in one argument.** `--argjson orig "$p"` is capped by
  Linux near 128 KiB per argument. Anything that can outgrow that (document
  text, a diff, a transcript) should not travel in the event at all: the act
  that produces it writes a file and the event carries the path.

The `act && shape` form is the same idiom for an act with no output:

```
p=$(cat); mv "$(jq -r .path <<< "$p")" /srv/claimed/ && jq -c '.path |= sub("^/srv/inbox/"; "/srv/claimed/")' <<< "$p"
```

`&&` here is not a branch. It stops the announcement from printing after a
failed act, so a failed `mv` is a non-zero exit with no stdout, which is the
error topic. With `;` in its place the handler would announce a move that never
happened.

**Write shell bodies as TOML literal strings** (`'''...'''`), never basic ones
(`"""..."""`). In a basic string TOML decodes `\"` to a bare `"` and `\\n` to
`\n` before the shell sees anything, so the JSON template in your prompt loses
its quotes and a path with a space splits in two. In a literal string the shell
receives exactly what you typed. A jq program with no single quote in it can use
a one-line literal too: `'select(.verdict == "approved")'`.

**Know the one silence.** `exec-handler` publishes nothing only when the command
exits 0 with empty stdout, which is what a false `jq select()` does. Every
non-zero exit publishes the error type. So `[ cond ] && cmd` is not a filter:
its false case exits 1 and lands on `exec.error`. If a non-zero exit really is a
normal outcome, declare it with `--silent-exit-codes`. A listed code is silent
only when the command also wrote nothing to stderr. The silence you did not
choose is the dangerous one: an act that fails in the middle of a pipe without
`pipefail`, or an HTTP call that answers 2xx with an empty body. For the second,
have `curl` print the status (`-w`) so there is always something to publish.

**Declare every topic a primitive publishes on.** For the exec primitives and
`stream-runner`, `publishes` is positional: `exec-source` (stdout, stderr,
exit), `exec-handler` (output, error), `stream-runner` (item, end, rejected,
timed out). An entry names the topic for its position. A position you leave
out still publishes, on the flag's topic or its default, and
`enforce_declarations = "strict"` refuses that publish as undeclared. Other
handlers read `publishes` differently and some exit at startup when an output
is missing. See
[primitive config fields](references/primitives.md#primitive-config-fields).

## Translating code constructs into topology

Decomposition feels like a leap of faith only until you know the mechanical
substitutions. Reach for these; they are the idiom.

| You would normally write | Build this instead |
|---|---|
| `for item in items:` | Publish one event per item. Note that no exec primitive splits its stdout: printing N objects publishes **one** event, not N. Use `stream-runner`, HTTP fan-out, or a small SDK splitter. See below. |
| `if x: A else: B` | Two subscribers on the same event with mutually exclusive `jq select()` predicates. Nothing decides between them; both look, one matches. |
| `try/except` | Publish `<domain>.failed` with the error in the payload. A separate subscriber owns the response. Failure is data, not control flow. |
| retry with backoff | `*.failed` to two exclusive routers (attempts left, or not), then `timer-handler` with a delay field, then an event the failed stage also subscribes to. The attempt count rides in the payload. |
| `parallel_map(f, items)` | Publish once, let N handlers subscribe, each publishing its own result type. The engine is the scheduler. |
| `gather()` / join | `join-handler` on the run and stage keys. Keep complete and partial topics separate. See the join below. |
| a state variable | An event carrying the new state. If something must accumulate, one small stateful handler owns that accumulator and publishes every change. |
| a loop counter / guard | A depth field in the payload plus a guard handler whose predicate drops or diverts past the limit. |
| `sleep()` for pacing | Ack-driven `stream-runner`, or an interval `exec-source`. Use `timer-handler` for per-item deadlines and backoff. |
| a function call | Publish an event; subscribe to the response type. |
| a config flag switching behavior | Two primitives, one enabled. Or two subscribers with predicates on the flag in the payload. |
| a judgment call no rule can express | Use `llm-handler` for inference. Validate the reply, then route the finding with subscribers. |
| a yes/no, pick-one, or rubric judgment at volume | `jev-handler` asking typed questions and publishing one calibrated verdict, with routers turning confidence bands into the vocabulary. |

### One execution, one event

The single most common way a well-designed topology fails on first run: **no
exec primitive splits its stdout.** `exec-source` puts all stdout into one
string and publishes at most one stdout event per execution (plus a stderr event
when there is stderr, and always an exit event). `exec-handler` publishes at
most one event: it parses stdout as one JSON value and wraps it as
`{"output": "..."}` when that fails. Printing ten JSON objects publishes one
event containing ten stringified objects, not ten events.

So `jq -c '.[] | ...'` and `split("\n") | .[] | fromjson` look exactly like
splitting and are not. To get N events, something must publish N times:

- **`stream-runner`** is the splitter. It is the marketplace primitive built for
  exactly this: hand it one JSON array, it emits one item at a time. Reach for
  it first. Put `unwrap_stdout = true` on it and it reads the array straight out
  of an `exec-source` with no shaping handler between them.
- **HTTP fan-out**: a shell step POSTs once per item to an `http-source`. Use
  when you need the items themselves in flight simultaneously, since
  `stream-runner` holds each until the previous is acked.
- **A ten-line SDK splitter** using `publish_all`, when you want N events with
  causation intact and no ack protocol.

When a single operation produces partial results over time, use an SDK
`StreamPublisher` and `StreamSubscriber`. The publisher assigns one stream ID
to a start, indexed chunks and an end on the same topic. See
[progressive output](references/patterns.md#progressive-output) for how to
handle gaps, deadlines and interrupted runs.

Keep two ideas separate here, because conflating them produces incoherent
designs. **Splitting** turns one collection into N events of one type.
**Fan-out** delivers one event to N subscribers doing different work. They
compose: `stream-runner` paces the items, and each item then fans out across
handlers. Concurrency across *handlers* is free either way.

`references/patterns.md`, "Turning a collection into events", has all three.

### The join

Use `join-handler` from emergent-primitives 0.13.0. Have the producer
declare the exact set. Include the run and stage on every result. The
item key prevents a duplicate result from filling another worker's slot.

```toml
[[handlers]]
name = "collect-shards"
path = "~/.local/share/emergent/primitives/bin/join-handler"
args = ["-s", "shard.done", "--key", ".run_id", "--key", ".stage_id",
        "--item-key", ".shard_id", "--arm-on", "stage.split",
        "--expect-items-field", ".shard_ids", "--timeout-ms", "60000",
        "--publish-as", "stage.closed", "--timeout-as", "stage.partial",
        "--changed-as", "stage.progress", "--late-as", "stage.late",
        "--conflict-as", "stage.conflict"]
subscribes = ["shard.done", "stage.split"]
publishes = ["stage.closed", "stage.partial", "stage.progress", "stage.late",
             "stage.conflict", "handler.error"]
```

Read `.join.results` to decide whether the workers succeeded. Route
`stage.partial` to recovery. The join can buffer results that precede the
declaration, and retains closed keys for a bounded time. Use payload keys
that distinguish concurrent runs. A polling `exec-source --correlate`
stamps one tracing ID on every poll over the life of the process.

For deadlines per worker, arm a `timer-handler` on start, reset on progress
and cancel on terminal outcomes. For repeated notifications, put
`once-handler` before the action. A committed publication can replay after
a crash, including the first event from `once-handler`. Keep irreversible
actions idempotent at the destination. See
[durable handlers](references/primitives.md#durable-handlers).

## Choosing a model, tool or policy primitive

Behavior belongs in the subscriptions. Give every proposed action, decision,
observed effect and missed deadline a separate event when each matters.
Use the [agent and evaluation patterns](references/agents.md) when a model,
a tool, an assessment or a test harness is involved.

| Need | First choice |
| --- | --- |
| Fixed typed classification | `jev-handler` with a `--questions` file of typed questions |
| Generate text or propose calls | `llm-handler` for a single inference, including local Ollama |
| Meter spend | `budget-handler` before dispatch and on the terminal usage event |
| Execute one trusted fixed program with JSON input | `sandbox-handler` |
| Discover or invoke allowlisted tools on a trusted server | `mcp-handler` |
| Receive SEP-3415 events, replay gaps and errors from an MCP server | `mcp-source` |
| Expose approved topics, traces and action proposals to a local MCP client | `mcp-server` with engine 0.17.0 or later |
| Receive OpenTelemetry logs, spans and metric points | [`otel-source`](references/primitives.md#otel-source-source) with explicit attribute lists |
| Check access | `cedar-handler` with trusted entities and context |
| Verify the agent publishing an event | [Agent URI bindings](references/configuration.md#agent_identity) and the [SDK handshake](references/sdk-api.md#agent-identity) |
| Identify explicit permission and prohibition | `permission-handler` and `prohibition-handler` as independent subscribers |
| Track a duty and its deadline | `obligation-handler` from assignment through release, fulfillment or expiry |
| Count proposals, decisions, refusals and receipts by run | [`tally-handler`](references/primitives.md#tally-handler-handler) for live counts, SQLite for retained history |
| Detect a prohibited act | `violation-handler` on trusted observations |
| Record a verifiable, redacted trail | `audit-sink`, with a separately retained trusted head |
| Detect a count or growth threshold crossed per key in a sliding window | [`threshold-handler`](references/primitives.md#threshold-handler-handler), marketplace 0.17.0 or later |
| Hold a WebSocket open and exchange frames as events | [`websocket-handler`](references/primitives.md#websocket-handler-handler) |
| Push events to a browser | [`sse-sink`](references/primitives.md#sse-sink-sink) |
| Watch the live topology | [`topology-viewer`](references/primitives.md#topology-viewer-sink) |

Use `exec-handler` for projections, selectors or a command that has no
dedicated adapter. A CLI agent with its own working environment is a specific
integration choice. A normal model request needs no CLI agent or shell.

A tool proposal is data. Validate it, bind identity from a trusted source and
check permission before dispatch. Keep decisions separate from observations.
A denied request can coexist with a duty. An observed act can both satisfy
a duty and violate a prohibition. Missing facts and partial joins need
explicit outcomes. Silence never grants access.

For a model loop, retain history, enforce a turn limit and match every
result to the proposing call ID. An SDK stream carries incremental output.
Use the terminal outcome for accounting and tool proposals. Test the raw
model proposal and the effects of the entire agent separately.

## Anti-patterns, and the tell for each

Name these when you see them, in your own drafts and in code you are reviewing.

**The Wrapper.** One source, one handler that is the entire program, one sink.
*Tell:* deleting the engine loses nothing but supervision.

**The Conductor.** A primitive that knows the whole sequence and drives it.
*Tell:* its name is `runner`, `pipeline`, `controller`, `coordinator`, or
`orchestrator`, or its script contains the list of phases. This is the most
emergence-hostile pattern there is, because a system with a conductor can only
ever do what the conductor knows.

**The LLM Conductor.** An agent prompted to "review this and take whatever
action is needed," holding the whole workflow inside one model call. *Tell:* the
prompt describes outcomes rather than an event vocabulary, or the agent is given
tools that let it act on the world instead of announce a decision. This is The
Conductor with a model inside it, and it is worse than the shell-script version
because the sequence is now non-deterministic as well as hidden. The discipline
that keeps non-deterministic routing honest: **the agent announces its decision
as an event and stops; handlers own the consequences.**

**The Script File.** A path to your own script in `args`, or a `bash -c` holding
more than one act. *Tell:* `./something.sh`, `something.py`, or a command with a
loop, a conditional, or two world-touching calls in it. It is the most common
way a decomposed-looking topology hides a monolith, because the TOML has many
blocks and each one looks small. Count acts, not blocks.

**The Black Box.** A step with a long timeout that publishes exactly one event
when it finishes. *Tell:* `-t 900000` or larger on a step that does work. Nothing
can observe or react to anything happening inside it. For deliberate delays,
use `timer-handler` with `--changed-as` to report arming and cancellation.

**The Hidden Branch.** Routing inside a script. *Tell:* `case`, `if`, or a
ternary that selects the next action rather than computing a value.

**The Private State.** State in a script variable, a local file, or a long-lived
process that no other primitive can see. *Tell:* nothing in the event log would
tell you the current state. If state is not in the stream, nothing can react to
it, and reaction is the entire mechanism of emergence.

**The Internal Loop.** A `for` over a collection inside a primitive. *Tell:* one
event in, one event out, but N units of work happened. Those N units were
invisible, unretryable, and unparallelizable. The distinction that matters is
work versus emission: a loop that *processes* items is the anti-pattern, while a
loop whose only body is publishing one event per item is the fan-out mechanism
and exactly what you want.

**The Internal Parallelism.** `&`, `xargs -P`, `gather`, threads, rayon. *Tell:*
concurrency that the topology cannot see. (Legitimate exception: parallelism
inside a genuinely atomic computation, like a numerical kernel that computes one
frame. The frame is still one event.)

**The Silent Step.** Real work that publishes nothing because it "just worked."
*Tell:* a gap in the log where you cannot tell whether something ran.

**The Straight Line.** No feedback edge anywhere. *Tell:* every event flows
strictly forward. Sometimes correct for pure ETL, but interrogate it, because
without a cycle the system can only transform, never adapt. The cycle has to
come from the requirement, though: a retry, a re-judge with more context, an
escalation that comes back. Do not invent a loop to pass this check. "A
pipeline, on purpose" is a complete answer.

## Gate 2: review the draft before you ship it

Run these against your own topology and write down the answers. They are
falsifiable on purpose. If any fails, revise before presenting.

**The log test.** Reading only the event log, could you reconstruct what the
system did and why? Any span where nothing is published is a black box.
For continuous feeds, size the [event store](./references/configuration.md#event_store)
for the longest query or replay you need. Check the eviction marker before
reporting a range as complete. A smaller size target can shorten the window.

**The subscriber test.** Invent a plausible new requirement ("also notify Slack
on high severity", "also record timing"). Can you satisfy it by adding one
primitive and editing zero existing ones? If you would have to open a script,
that behavior is trapped inside it. Zero edits is the bar for a new leaf or a new
sibling. A step inserted between two existing stages always changes the
downstream stage's `subscribes`, and that one line is the only edit it should
cost.

**The injection test.** Can you hand-inject any event mid-topology (POST to an
`http-source`, or read one out of the event store and POST it back) and get
sensible behavior? If a
primitive only works when its predecessor just ran, they are coupled through
hidden state. One caution behind a `stream-runner`: without `--ack-key` (added
from primitives 0.12.0) acks are not matched to items, so an injected item that
reaches the ack topic releases the stream's next item early. Say which you
chose: `--ack-key`, a separate exit for injected items, or the skew.

**The concurrency test.** If ten items arrive at once, do ten flow through
independently, or does something serialize them? Trace one item's path and name
every point where it could be waiting on a different item: a `stream-runner`
ack, and every exec primitive left at `--max-concurrent 1`. Each one needs a
reason you can state (a rate limit, ordering, an accumulator, a poller that must
not double-process), because otherwise you have capped throughput at one without
deciding to.

**The dead-end test.** For every event, including every `--error-as` topic,
name its subscriber, or write "nobody yet" beside it in the catalog on purpose
(an end-of-batch event, a side result kept for later subscribers). "Nobody" is
never the answer for an error topic or for any event on a `stream-runner` ack
path. For every router group, show that some arm matches any
payload. An event nobody consumes and a payload no arm matches both vanish
silently, and behind a `stream-runner` either one stalls the batch for good.
From 0.14.0 a terminal wildcard is a real subscription, so
`"system.error.*"` and `"issue.*"` do reach every matching type, and a `*` sink
sees everything. On 0.10.10 and earlier both subscribed to nothing, so
topologies targeting those releases list each type.

**The script test.** List every primitive whose command is not a bare args
array. For each, count the commands that touch the world. More than one fails.
Any loop or conditional fails. Any file of your own on disk fails. For each
failure, name the event that belongs between the two halves and split there.

**The swap test.** Can you replace any single primitive's implementation, `jq`
for Python, `claude` for `ollama`, without touching its neighbors?

**The kill test.** Kill one primitive. Does the rest degrade sensibly, or does
everything stop? Local autonomy is what makes the system a system.

**The name test.** Can every primitive be named for its one act or its one
predicate, with no "and"? `extract-url`, `score-severity`, `post-comment`,
`route-confident`, `depth-guard` pass. `fetch-and-format`, `process-request`,
`handle-event` fail, and the name is telling you the truth about the contents.

**The requirement test.** Every gate above argues for more primitives, so this
one argues for fewer. Trace each primitive to a verb in the requirement, to the
failure of one, or to the protocol of a primitive you used (the ack fan-in a
`stream-runner` needs). Anything left is a guess about the future: an inject
door nobody asked for, an archive move, a second opinion. Decomposition is what
makes those cheap to add later, as one subscriber on events that already exist,
so do not build them now. List them in the catalog as possible subscribers and
stop.

**The surprise test.** Where could this system do something you did not
explicitly write? If the honest answer is nowhere, you built a pipeline. That
may be acceptable for a pure transform, but say so out loud rather than letting
it happen by default.

## A brief conversion

Requirement: watch a repo for new issues, triage each with an LLM, label it, and
escalate anything the model is unsure about.

**The monolith an agent reaches for first.** One `exec-source` on a 60s interval
running `triage.py`, which polls the API, loops over issues, calls the LLM per
issue, parses confidence, decides whether to escalate, applies labels, and posts
to Slack. One event type, `exec.output`, carrying a summary nobody consumes.
Every stopping rule broken. Emergent contributed process supervision and nothing
else.

**The decomposition.** `poll-issues` lists unlabeled issues as one JSON array and
`split-issues`, a `stream-runner`, publishes `issue.found` once per issue (loop
becomes a splitter). `prepare-score` and `detect-duplicates` subscribe to `issue.found`. One branch uses `llm-handler` and validates the reply to publish `issue.scored`. The other publishes `issue.dupe-checked`. Three routers subscribe to
`issue.scored` with exclusive predicates: confident publishes `issue.triaged`,
not confident with attempts left publishes `issue.uncertain`, not confident with
none left publishes `issue.escalated` (branch becomes topology, and the third
arm is the depth guard). `enrich-context` subscribes to `issue.uncertain`, adds
recent comments, and publishes `issue.enriched` with `attempt: n+1`, which
`prepare-score` also subscribes to (the feedback edge). `label-issue` consumes
`issue.triaged`, a Slack sink consumes `issue.escalated`, and `settle` turns
either one into the ack that releases the next issue.

Now notice what nobody wrote: **how many times an issue re-triages**. That is a
consequence of confidence scores meeting a threshold meeting a depth guard.
Easy issues settle in one pass, ambiguous ones circulate and accumulate context
until they either resolve or escalate. That behavior is in the topology, not in
any primitive, and it is what the word emergent is pointing at.

`references/worked-example.md` develops this into full TOML.

## Reference material

Consult these as needed rather than reading them all up front.

| File | Read when |
|---|---|
| [references/agents.md](./references/agents.md) | Model loops, parallel tools, access checks, duties, evidence and evaluation design |
| [references/marketplace.md](./references/marketplace.md) | Looking up the CLI flags and example topics for a marketplace binary |
| [references/primitives.md](./references/primitives.md) | Choosing a marketplace primitive or needing its exact CLI flags and payload shapes |
| [references/patterns.md](./references/patterns.md) | Implementing feedback loops, guards, joins, retries, streaming, or system-event triggers |
| [references/worked-example.md](./references/worked-example.md) | Wanting the full monolith-to-topology conversion in complete TOML |
| [references/configuration.md](./references/configuration.md) | Writing emergent.toml: fields, paths, secrets, event store |
| [references/architecture.md](./references/architecture.md) | Needing engine internals, IPC, startup and shutdown ordering |
| [references/sdk-api.md](./references/sdk-api.md) | Writing a custom primitive in Rust, Python, TypeScript, Go, or C# |
| [references/templates.md](./references/templates.md) | Wanting copy-paste primitive implementations |
| [references/error-handling.md](./references/error-handling.md) | Writing Rust primitives, where clippy denies unwrap and expect |

## When a custom primitive really is right

Reaching for the SDK is not a failure. It is the right call when the work is one
irreducible act that exec primitives cannot express:

- **Genuine accumulator state** across messages (a simulation grid, a rolling
  window, a join with complex matching). Keep it to the accumulator alone and
  publish every state change so the rest of the system can still react.
- **A protocol bridge** the marketplace does not cover.
- **A compute kernel** where the parallelism is internal to one atomic result.

The discipline is unchanged: a custom primitive obeys the same five stopping
rules. "I need custom code" justifies one primitive, never a program.
