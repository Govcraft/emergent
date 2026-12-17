# Count activity by run

An editor proposes publishing a report. Cedar grants access. Did anyone
publish it? A separate receipt is the evidence for that last step. A
policy decision alone cannot answer the question.

Use `tally-handler` from marketplace 0.18.0 to count events from several
topics with the same correlation ID. Use engine 0.18.0 or later to include
refused publishes in the run that claimed them.

## Compare three runs

[Run the publishing rules verifier](../../config/examples/deontic/README.md)
from the repository root with the example’s prerequisites installed.

```sh
python3 config/examples/deontic/verify.py
```

The verifier starts a private engine for each case. It compares each
`tally.closed` message with the events recorded in SQLite. Three of the
eight cases illustrate why the distinction matters.

| Case | Proposed | Granted | Denied | Refused publishes | Observed |
| --- | ---: | ---: | ---: | ---: | ---: |
| Clear for publication | 1 | 1 | 0 | 0 | 1 |
| Guest editor | 1 | 0 | 1 | 0 | 0 |
| Undeclared exit status during an embargo | 1 | 1 | 0 | 1 | 0 |

In the last case the engine refuses the exit status from `exec-source`.
The embargo prevents dispatch. Counting every refusal as an attempt by the
agent to bypass policy would misdescribe the run. [Trace the refusal](../refusals.md)
to see the primitive and the topic involved.

## Add the counter to a workflow

Copy the `count-run` handler from the [tested configuration](../../config/examples/deontic/emergent.toml).
Subscribe an observer to `tally.closed` and `tally.error`. Keep both outputs
outside the input patterns so the counter cannot count its own output.

- Give each run its own correlation ID. The default `tally.key` is an array
  containing that ID. If every event carries a business key in the payload,
  repeat `--key` to group by those fields instead. Missing keys produce a
  diagnostic. They never share a bucket.
- Read `tally.counts` by topic. An absent topic contributed zero events to
  this summary. Use `--count-by .kind --count-by .operation` to split each
  topic into `tally.breakdown` rows. For `system.error.*`, only rows whose
  values are `["rejection","publish"]` represent refused publishes.
  A subscription refusal and a failed process have different meanings.
  The private `system.attempt.*` record never reaches the counter.
- Use `tally.first_ms` and `tally.last_ms` for the earliest and latest
  message timestamps. The handler measures quiet time from local receipt.
  Select only fields safe to expose to every reader of the summary.

## Choose when to stop counting

The example closes a group after 750 ms without a matching event. Set
`--idle-ms` for the longest pause you expect within a run. If you have a
reliable end signal, subscribe to it and name it with `--close-on`. The
signal itself counts. A refusal can arrive after that signal because the
engine reports it separately. Set `--grace-ms` to keep counting for a fixed
period after the first signal. Neither timer proves that every event arrived.

The handler reports late input for recently closed keys. After their
retention period or eviction, another event may start a new group.
`--max-groups` limits open groups and remembered keys. `--max-buckets`
limits the number of topics and breakdown rows per group. Watch diagnostics
and `tally.skipped` before using a summary to make a decision.

## Check coverage before scoring a run

Counts cover live deliveries. A duplicate delivery counts again. Open groups
live in memory. At graceful shutdown the handler tries to publish remaining
summaries while the engine can still accept them. A crash loses open groups.
A restarted counter begins empty. The engine does not replay system topics
over IPC. For offline evaluation, check the [retained event history](../configuration.md#event-store-section)
for missing or duplicate evidence and [count refusal reports once](../refusals.md#count-refusals-by-run).
A correlation ID is a claim supplied by the publisher. Verify the publisher
and the evidence before trusting a result.
