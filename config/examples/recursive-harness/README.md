# Recursive harnessing

A model writes an `emergent.toml` from a plain-language requirement. The
topology never changes the model. It changes the model's instructions, the
*harness*, and it does so from one kind of evidence only: what the written
config did when it ran. No stage is told the right answer.

Two loops share one topology.

- **Per task.** Run the task with the current harness. Propose three
  one-rule edits. Rerun the same task once per edit. Keep the rules whose run
  was better than the run without them. Repeat.
- **Across tasks.** When a task settles, choose which of its adopted rules
  are worth keeping as lessons and store them in the exact words that were
  run. The next task starts from the seed plus every stored lesson.

## Run it

The example needs engine and primitives 0.18.0 or later, `bwrap`, `sqlite3`,
`jq`, and a model server that speaks the OpenAI chat API. The config points
at `http://127.0.0.1:18892/v1` and a model named `gemma4`. Change the four
`llm-handler` blocks to use another server.

```bash
emergent marketplace install exec-source exec-handler exec-sink \
  stream-runner join-handler llm-handler

cd config/examples/recursive-harness
mkdir -p state && cp improvement.seed.json state/improvement.json
emergent --config emergent.toml
```

Stop it with Ctrl-C after `== all tasks closed`. Three tasks take about
five minutes on a local 26B model with four parallel slots.

Each model-written config runs for seven seconds inside a `bwrap` sandbox
with no network, the home directory hidden apart from the installed
primitives, and one writable directory under `work/`.

## What you see

The `narrate` sink prints one line per step. This is the first task of a
real run, with the proposals shortened.

```text
== task stamped-clock, up to 3 refinement round(s)
   start: seed + 0 lesson(s), improvement revision 0
   round 0 run     [dfb3e6d0cb0b] trial.observed | events: time.raw x7 | refusals and errors: 14 | config errors: 0
   round 0 propose
      e1: When 'enforce_declarations' is set to 'strict', you must include ... 'exec.exit' for sources and 'exec.error' for handlers.
      e2: When using 'exec-handler' to transform data, ensure the jq filter produces a valid, complete JSON object ...
      e3: When using 'exec-source' with complex commands or pipes, always include '--shell', 'sh' ...
   round 0 probe e2  [db73662ae459] trial.observed | events: time.raw x7 | refusals and errors: 14 | config errors: 0
   round 0 probe e3  [c071f083e9ff] trial.observed | events: time.raw x7 | refusals and errors: 14 | config errors: 0
   round 0 probe e1  [6f8966592d64] trial.observed | events: exec.error x7, time.raw x7, exec.exit x7 | refusals and errors: 0 | config errors: 0
   round 0 compose
      e1 ADOPT   errors fell from 14 to 0 ...
      e2 reject  run is the same as the baseline; errors and warnings persist.
      e3 reject  run is the same as the baseline; errors and warnings persist.
   harness refined: 1 rule(s), entering round 1
```

The bracketed value is the hash of the harness text that produced the run.
A probe whose rule is adopted has the same hash as the next round's run.

Afterwards the whole history is in `events.db`, the lessons with the
before-and-after evidence for each are in `state/improvement.json`, and
every config the model wrote is under `work/<run>/<task>/<execution>/` next
to its own event store and log.

```bash
jq -r '.lessons[] | "\(.text)\n  before: \(.evidence.before)\n  after:  \(.evidence.after)\n"' state/improvement.json
```

## Check that lessons transfer

`heldout.json` holds two tasks the refinement never ran. Each gets one
execution and no refinement. Run them with the lessons, then from the bare
seed, and compare the two `run` lines per task.

```bash
TASKS=heldout.json emergent --config emergent.toml
mv state state.learned && mkdir state && cp improvement.seed.json state/improvement.json
TASKS=heldout.json emergent --config emergent.toml
```

## One measured run

These numbers come from one run with Gemma 4 26B on engine and primitives
0.18.0. The scores are from graders kept outside this repository, which
check each trial's event store against the requirement. The topology never
saw them.

The learning pass ran three tasks, 30 sandboxed trials and 564 events in
about eight minutes, and stored three lessons.

| Task | First run | Final run | Rounds |
|---|---|---|---|
| `stamped-clock` | 1 of 6 checks | 6 of 6 | 3 |
| `parity-router` | 0 of 7 | 7 of 7 | 1, then 2 with nothing adopted |
| `countdown` | 2 of 7 | 2 of 7 | 2 with nothing adopted |

Then every task got one execution and no refinement, once from the bare
seed and once from the seed plus the three stored lessons.

| Task | Bare seed | Seed + lessons |
|---|---|---|
| `stamped-clock` | 1 of 6 | 6 of 6 |
| `parity-router` | 2 of 7 | 7 of 7 |
| `countdown` | 1 of 7 | 1 of 7 |
| `dice-split`, never refined | 2 of 7 | 7 of 7 |
| `doubling`, never refined | 0 of 7 | 1 of 7 |

The composer made 24 adopt-or-reject decisions. All three adoptions were
real improvements by the graders. It rejected four probes that had improved
a little, and adopted nothing that had not improved.

The two tasks that need an event to re-enter an earlier stage stayed
broken. No proposal fixed them, so no lesson about loops was stored.

## Events

Every event carries `run`, `task` and `round`. One execution adds
`exec: {id, role, edit, harness}` and ends with `behavior`.

| Event | Fired when | Published by | Consumed by |
|---|---|---|---|
| `tasks.listed` | The task file was read | `read-tasks` | `next-task` |
| `task.opened` | The next task was released | `next-task` | `assemble-harness` |
| `harness.assembled` | A starting harness was built from the seed and the stored lessons | `assemble-harness` | `request-baseline` |
| `execution.requested` | A harness was chosen to be run on the task | `request-baseline`, `request-probe-1..3` | `address-harness` |
| `execution.addressed` | The harness text was rendered and hashed | `address-harness` | `prompt-executor` |
| `candidate.requested` | A config was asked of the model | `prompt-executor` | `generate-candidate` |
| `candidate.generated` | The model replied | `generate-candidate` | `extract-config`, `reject-reply` |
| `candidate.extracted` | The reply held a config | `extract-config` | `write-candidate` |
| `candidate.unparseable` | The reply held no config | `reject-reply` | `summarize-execution` |
| `candidate.written` | The config is on disk | `write-candidate` | `check-candidate` |
| `candidate.checked` | `emergent validate` gave its verdict | `check-candidate` | `route-valid`, `route-invalid` |
| `candidate.valid` | The config would start | `route-valid` | `run-trial` |
| `candidate.invalid` | The config would be refused at startup | `route-invalid` | `summarize-execution` |
| `trial.finished` | The sandboxed engine exited or was stopped | `run-trial` | `read-trial-log` |
| `trial.logged` | The trial's warnings and console output were read | `read-trial-log` | `read-trial-events` |
| `trial.observed` | The trial's event store was read | `read-trial-events` | `summarize-execution` |
| `trial.unreadable` | The trial left no readable event store | `read-trial-events` | `summarize-execution` |
| `execution.failed.<stage>` | A stage of one execution failed | that stage | `summarize-execution` |
| `execution.observed` | One execution reached its end, with what it did | `summarize-execution` | `route-baseline`, `route-probe` |
| `baseline.observed` | The round's harness was run | `route-baseline` | `round-open`, `round-limit` |
| `probe.observed` | One edit's harness was run | `route-probe` | `join-probes` |
| `round.opened` | A run was observed and rounds remain | `round-open`, `stalled-once` | `prompt-proposer` |
| `edits.requested` | Edits were asked of the model | `prompt-proposer` | `propose-edits` |
| `edits.drafted` | The model replied | `propose-edits` | `parse-edits`, `reject-edits` |
| `edits.proposed` | Up to three edits were named `e1` to `e3` | `parse-edits` | `request-probe-1..3`, `join-probes` |
| `edits.malformed` | The reply held no usable edit | `reject-edits` | `abandon-task` |
| `probes.closed` | Every named probe reported | `join-probes` | `prompt-composer` |
| `probes.partial` | The deadline passed with a probe missing | `join-probes` | `prompt-composer` |
| `composition.requested` | Adopt-or-reject decisions were asked of the model | `prompt-composer` | `compose-harness` |
| `composition.drafted` | The model replied | `compose-harness` | `apply-composition`, `reject-composition` |
| `harness.composed` | Each edit was adopted or rejected and the round recorded | `apply-composition` | `adopted-some`, `stalled-once`, `adopted-none` |
| `composition.malformed` | The reply held no decision | `reject-composition` | `abandon-task` |
| `harness.refined` | The harness gained at least one rule | `adopted-some` | `request-baseline` |
| `task.settled` | Nothing more will be tried on this task | `round-limit`, `adopted-none` | `prompt-distiller` |
| `lessons.requested` | Lessons were asked of the model | `prompt-distiller` | `distill-lessons` |
| `lessons.drafted` | The model replied | `distill-lessons` | `check-lessons` |
| `lessons.checked` | Each chosen lesson was matched to an adopted experiment | `check-lessons` | `store-improvement` |
| `improvement.revised` | The improvement file was replaced | `store-improvement` | `close-task` |
| `task.failed.<stage>` | A stage outside an execution failed | that stage | `abandon-task` |
| `task.abandoned` | The task was given up | `abandon-task` | `close-task` |
| `task.closed` | The task ended, either way | `close-task` | `next-task` |
| `tasks.finished` | The task file is exhausted | `next-task` | `narrate` |

`tasks.read-exited` has no subscriber on purpose. `log-problems` prints
every failure topic, `fault.*`, `probes.late` and `probes.conflict`.

## How the topology is shaped

**Two feedback edges.** `harness.refined` re-enters `request-baseline`.
`task.closed` releases the next task from `next-task`, and that task is
assembled from the file `store-improvement` just replaced.

**One fan-out.** `edits.proposed` has three probe subscribers, so three
executions run at once. `join-probes` is armed by the same event with the
edit names it must wait for, keyed on run, task and round.

**One execution path for every role.** A round's first run, each probe and
the final run all pass through the same stages. A run that follows
an adopted edit is both the check on that edit and the starting point of the
next round.

**Failure is behavior.** A config that will not load, a trial that leaves no
event store and a stage that crashes all end in `execution.observed` with
the outcome named. The proposer reads a broken run the same way it reads a
working one, and a join never waits on a probe that failed.

**Nothing the model writes is trusted as identity.** Edit names, execution
names and directories come from the topology. `apply-composition` adopts a
rule only if its probe was observed. `check-lessons` keeps a lesson only if
it names an adopted experiment from this task's own history.

**A rule is only ever the text that was run.** The composer decides adopt or
reject and the distiller decides keep or drop. Neither may reword a rule,
because a reworded rule is one no run has tested.

**Nobody wrote the number of rounds.** A task ends when two rounds in a row
adopt nothing or when `max_rounds` is reached. How many rounds that takes
depends on what the runs do.

## Limits

- The composer is the same model as the executor. In an earlier run it
  adopted a rule whose run was different but not better, and that rule
  became a lesson.
- An adopted rule is one that changed behavior, not one that is true. The
  stored rule about strict declarations removes every refusal, but it
  describes the engine's topics wrongly: `exec-source` names its three
  outputs by position in `publishes`.
- A stored lesson is never retired. A lesson that helps one task can mislead
  the next, and nothing measures that yet.
- A refined harness is not compared with the one it replaced. A new
  `harness.refined` subscriber could do it from the history.
- Each execution is one sample at temperature zero. Parallel requests still
  make repeat runs differ slightly.
- Tasks run one at a time on purpose. Each must start from what the previous
  one stored.
