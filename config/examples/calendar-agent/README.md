# A local calendar agent in five runs

Find the first half-hour that works for Maya and a meeting room. The room is
busy at nine, Maya is busy at ten, and somebody else grabs eleven between
the lookup and the hold. Can the agent recover?

Each file is a complete Emergent configuration. The two calendars and the desk
are deterministic `jq` fixtures. They send no invitations and store no bookings.
The model runs locally, in Ollama by default or on any OpenAI-compatible
server. The event store records the prompt and the conversation on disk, so
use synthetic inputs.

## Run any example

Use Linux with [Emergent](../../../README.md) 0.18.0 or later, marketplace
primitives 0.18.0 or later, [Ollama](https://ollama.com/) and `jq`. These examples use the
default Linux marketplace paths. Start `ollama serve` in another terminal
if Ollama isn't already listening on localhost port 11434.

```sh
ollama pull qwen3:4b-instruct
emergent marketplace install exec-source exec-handler exec-sink llm-handler \
  join-handler timer-handler once-handler
```

From the repository root, choose a file. Use a fresh working directory per run
to keep the logs and join state separate.

```sh
config="$PWD/config/examples/calendar-agent/05-eval.toml"
emergent validate --config "$config"
work=$(mktemp -d)
echo "$work"
(cd "$work" && emergent --config "$config")
```

The source emits one prompt. Watch the JSON lines for `"stop_reason":"end_turn"`
and, in the last example, the `passed` field. Stop the engine with Ctrl+C
before inspecting the log. Wording and tool choices can vary by model build.

| File | What changes | Observed result with Qwen |
| --- | --- | --- |
| [01-one-call.toml](01-one-call.toml) | Return the result with the matching tool call ID and omit tools on the second turn. | The room is busy at 09:00. |
| [02-search.toml](02-search.toml) | Offer the tool again with each updated conversation. | Qwen checks 09:00 and 10:00, then answers 10:00. |
| [03-calendars.toml](03-calendars.toml) | Two independent subscribers answer each request. The check names the calendars that must answer, and the join waits for exactly those, by call ID and turn. | The first shared opening is 11:00. |
| [04-conflict.toml](04-conflict.toml) | Offer a second tool. Only a matching free result on the preceding turn permits a hold. | The desk returns a conflict at 11:00. Qwen checks and holds noon. |
| [05-eval.toml](05-eval.toml) | Another subscriber checks the ordered tool results on the final turn. Every run ends in exactly one score, including runs that fail or stall. | Six tool results, seven model requests, `passed: true`. |

## Inspect a run

List the application events in order after stopping the engine.

```sh
jq -r '.message.message_type | select(startswith("system.") | not)' "$work"/logs/*.jsonl
```

Three subscribers inspect each `llm.completed` reply. A final response
produces `agent.answered`, a single tool call produces `tool.proposed`,
and unsupported replies produce `reply.invalid`. The fifth example adds
`grade` as a subscriber to `agent.answered`.

## Score every run

The fifth example gives each run one correlation ID, which serves as the run
ID in `context.run`. `grade` scores an answered run. `grade-stopped` fails a
run that ends on any other terminal event: `turn.exhausted`, `reply.invalid`,
`call.invalid`, `result.unmatched`, `hold.rejected`, `calendars.partial` or
`llm.error`. Its `outcome` names that event. `deadline` arms on the first
model request and publishes `run.expired` after five minutes without a grade,
which `grade-stopped` also fails. `first-grade` forwards the first grade of
each run as `eval.completed`. An answer that arrives after its run expired
appears as `grade.duplicate` instead of a second score.

Follow the feedback path through the log. A call within the turn limit
produces `call.admitted`. Tool subscribers listen for `call.validated`.
In the first two examples the room publishes `slot.checked`. From the
third, each calendar publishes `calendar.checked`, and `availability`
publishes `slot.checked` after the join. The desk publishes `hold.checked`,
and separate subscribers emit `hold.conflicted` or `hold.placed`.
`match-result` accepts all three outcomes and verifies the call ID.
Each matching `tool.result` triggers a new `llm.requested` event.

Print just the tool results with this command.

```sh
jq -c '.message | select(.message_type == "tool.result") | .payload.result' "$work"/logs/*.jsonl
```

To check the fifth run from a shell, require exactly one passing evaluation.
This also fails if the run ended without a score.

```sh
jq -es '[.[].message | select(.message_type == "eval.completed") | .payload.passed] == [true]' "$work"/logs/*.jsonl
```

Try changing the desk's conflict time from `11:00` to `13:00` in a copy of
the last file. Leave the expected results alone. Eleven now succeeds and
the evaluation fails. This check tests recovery from a specific conflict.
It doesn't grade the final wording or every possible schedule.

## What stops a run?

The examples accept one tool proposal per model turn. Parallel work happens
inside a lookup. The first example allows two model turns, the next two
allow five, and the last two allow eight. A final reply ends the conversation.
Change `limit:5` to `limit:2` in the second example to see `turn.exhausted`
when the model proposes another lookup on the last turn.

Routing subscribers use `jq -c` so an empty selection publishes nothing.
Guards use `jq -ce` so an empty selection makes the command fail.
The corresponding error event identifies the guard that stopped the run.
An invalid tool call produces `call.invalid`, an unchecked hold produces
`hold.rejected`, and a mismatched call ID produces `result.unmatched`.
The sink also prints `calendar.error` and model failures on `llm.error`.

The join waits five seconds from the check request. A missing reply from
either named calendar yields `calendars.partial`. The sink shows that result and any
`handler.error`. Only a complete pair reaches the model. A simulated
booking conflict is a normal tool result, so the model can try again.

## Use another model server

`llm-handler` talks to any server with an OpenAI-compatible API, such as
`llama-server` from llama.cpp. Replace the model arguments in a copy of a
file. Pass the API prefix in the base URL.

```toml
args = ["-s", "llm.requested", "--provider", "openai-compatible",
        "--base-url", "http://127.0.0.1:8080/v1", "--model", "gemma4"]
```
