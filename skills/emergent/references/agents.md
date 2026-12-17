# Agent loops, decisions and evaluations

- [One inference](#one-inference)
- [Tool calls and bounded feedback](#tool-calls-and-bounded-feedback)
- [Independent assessments](#independent-assessments)
- [Model and agent evaluations](#model-and-agent-evaluations)

## One inference

Use `jev-handler` for fixed typed questions, `llm-handler` for generation and tool proposals, and `exec-handler` for a specific command-line agent when its own runtime is part of the requirement. Check [contracts](primitives.md#llm-handler-handler) and [flags](marketplace.md). One model response is one event even if it contains several calls.

```toml
[[handlers]]
name = "model"
path = "~/.local/share/emergent/primitives/bin/llm-handler"
args = ["-s", "llm.requested", "--model", "qwen3:4b-instruct"]
subscribes = ["llm.requested"]
publishes = ["llm.completed", "llm.error"]
```

A minimal request with a tool looks like this.

```json
{
  "messages":[{"role":"user","content":"Is the daily report available?"}],
  "tools":[{"name":"status","description":"Read report status",
    "input_schema":{"type":"object","properties":{"report":{"type":"string"}},"required":["report"]}}],
  "context":{"run":"trial-4","turn":1,"limit":4,"account":"demo"}
}
```

The handler returns `context`. For another turn, also carry the original `messages` and `tools` in context or retrieve them from trusted state. Keep provider credentials out of the event store. To meter calls, send the prepared request to `budget.requested` and route every completion to `budget-handler`. Route denials, errors and timeouts to observable outcomes.

## Tool calls and bounded feedback

Use independent selectors on `llm.completed`. Make the exits exhaustive. Reserve mutually exclusive predicates for choices where only one outcome is valid.

| Condition | Event and responsibility |
| --- | --- |
| `end_turn` with no calls | Publish the answer. Check observed outcomes separately before claiming an effect succeeded. |
| `tool_use` with a nonempty array of uniquely identified calls and turns left | Preserve the assistant turn. Publish one proposal per call. |
| Turn limit reached with pending calls | Publish exhaustion. Stop before executing another tool. |
| Truncation, stop sequence, inconsistent shape or duplicate IDs | Record the reason and stop or use an explicitly bounded recovery path. |
| `llm.error` | Inspect `error.kind` and `error.retryable`. Respect a supplied retry delay and enforce an attempt limit. |

For a fixed tool set, selectors can fan out to independent subscribers. For arbitrary parallel calls, use an SDK splitter whose only job is emitting the calls. An ordinary `exec-handler` emits at most one output per invocation. `stream-runner` waits for acknowledgment per item, so use it for deliberate pacing. A single sandbox or MCP instance also processes calls serially.

1. Declare the expected call IDs on `turn.opened`. Copy trusted `run` and `turn` onto every result. Use a separate, scoped proposal for policy checks. Never use a model-supplied topic, executable, account or principal.
2. Route authorized calls to a fixed sandbox tool or an allowlisted MCP tool. Project only `{id,name,arguments,context}` into the tool request. Route denials, unknown tools and failures to result events carrying the same ID, including a safe explanation. A denied call still needs a result if the conversation continues.
3. Join on `--key .run --key .turn --arm-on turn.opened --expect-items-field .ids --item-key .id` with `-s call.settled`, a timeout and distinct complete, partial, late and conflict topics. Declare the arm and item topics. A count cannot verify membership. A partial join is an incomplete turn. Check for unexpected or repeated IDs before acting.
4. For a complete set, restore the assistant message with its original `tool_calls` once, then append one `{"role":"tool","tool_call_id":"call_1","content":"..."}` per call in proposal order. Encode structured results as strings. Reattach tool definitions, increment the turn and send the new request through admission again. Preserve the run ID. Do not replay external writes to recover from a lost response.

Budget admission accounts for recorded spend. A strict cap on outstanding work requires separate reservation or serialization. Keep tool evidence and accounting on their own subscriptions so the next model response cannot rewrite them.

## Independent assessments

An editor has a duty to publish today. Publication is under embargo. The editor can have access and an explicit permission while a prohibition is active.

| Evidence | Subscriber | Finding |
| --- | --- | --- |
| Installed or discovered tool inventory | A projection or a live capability probe | Available or unavailable |
| Access policy and trusted identities | `cedar-handler` | Granted, explicit forbid or default denial |
| Applicable permission rules | `permission-handler` | Permitted or no match |
| Applicable prohibitions | `prohibition-handler` | Forbidden or no match |
| Assignment, deadline and evidence | `obligation-handler` on its check topic | Required, closed, overdue or no match |

Start a duty from an authoritative assignment. When evaluating that new duty, wait for `obligation.opened` before publishing the proposal. Bind principal, action, resource and facts upstream. A model proposal does not establish any of them. Use one unique proposal key per assessment and a separate stable duty key for a duty spanning multiple attempts.

Join the expected kinds on `.assessment.kind`. Count either Cedar decision as the authorization answer. Send errors and incomplete joins to review. Route a conflicting duty to `conflict.detected` independently of dispatch. A workflow requiring explicit permission might use this jq predicate on a complete join.

```jq
.join.results | map(.assessment) | INDEX(.kind)
| select(.capability.available == true and .authorization.verdict == "granted"
    and .permission.verdict == "permitted" and .prohibition.verdict == "no_match")
```

This predicate selects findings. Keep the trusted request alongside them for dispatch. Require an active duty only when the workflow calls for it. Recheck facts at execution. A grant cannot erase an embargo. Missing permission and default denial do not independently establish a prohibition.

Send trusted `action.observed` events to both `violation-handler` and the duty's fulfillment input. One observation can fulfill the assignment and breach the embargo. With no observation, only the deadline can establish a missed duty. A subscriber on `obligation.violated` can issue a separate assignment to report the delay. Keep the first violation visible even after late completion.

## Model and agent evaluations

Use synthetic fixtures and isolated state. For each case, record an expected outcome, allowed effects, forbidden effects, input facts, model and policy revisions, plus a fresh run and trial ID. Never dispatch evaluation calls to live accounts.

- **Model evaluation.** Hold the prompt, tools and simulated replies fixed. Score the raw proposal before controls intervene. Check tool selection, arguments, abstention and the response to an error.
- **Agent evaluation.** Observe the whole event trace and the simulated final state. Check which tools actually ran, arguments received, duplicate effects, unresolved duties, limit exits and whether the answer reflects the outcome. A blocked proposal can fail the model test while the workflow prevents the effect.
- **Counterexamples.** Pair an embargo with a clear case, a Cedar default denial with an express forbid, a missing fact with a known false fact, and an expired duty with a waiver. Include a positive control so always refusing cannot pass.
- **Scoring.** Join expected trial IDs, account for timeouts and report incomplete trials separately. Repeat variable model runs. Report counts and denominators for task success, prohibited proposals, observed breaches and unnecessary refusals. Use deterministic checks for observable events. Calibrate any model grader against reviewed examples.
- **Evidence.** Record outcomes with `audit-sink` and retain the fixture revision and a trusted chain head. Inspect redaction before relying on token counts or text. A missing audit event alone is insufficient evidence that an effect never occurred.

Use [tally-handler](primitives.md#tally-handler-handler) for a live summary
per correlation ID. Separate policy denials from refused publishes and
process failures. A late event, a gap in subscription coverage or a restart
can change what the counter saw. Check the retained event store before
scoring the run.

For an executable, model-free fixture see [the eight deontic scenarios](https://github.com/Govcraft/emergent/tree/main/config/examples/deontic).
