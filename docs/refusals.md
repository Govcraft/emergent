# Trace a refused publish

An agent may publish `action.proposed`. Only the booking service may publish
`action.observed`. With `[engine].enforce_declarations = "strict"`, what can
you learn if the agent tries to issue its own receipt?

The agent gets `ACCESS_DENIED`. A sink on `system.error.*` receives a
[rejection report](configuration.md#engine-section). The receipt never reaches a
subscriber or becomes an application event. The engine records a redacted
attempt locally so you can investigate without retaining the receipt.

For a live summary alongside policy decisions and receipts, use
[the tally handler](primitives/tally.md). To check a finished run, use
the retained event history below.

## Count refusals by run

Open the SQLite file at [`event_store.sqlite_path`](configuration.md#event-store-section)
read-only. Count the reports once. Counting all events with the same
correlation ID would also count the proposal and the attempt.

```sql
SELECT correlation_id, count(*) AS refusals
FROM events
WHERE source = 'emergent-engine'
  AND message_type = 'system.error.agent'
  AND json_extract(payload_json, '$.kind') = 'rejection'
  AND json_extract(payload_json, '$.operation') = 'publish'
GROUP BY correlation_id;
```

Replace `agent` with the primitive name. A `NULL` group contains attempts
without a usable run ID. Those attempts may come from different runs.
Older reports lack `kind` and the submitted IDs. This query skips them.

## Follow a refusal to the proposal

Bind `:report_id` to the ID of the error **envelope** received by the sink.
A left join keeps the report visible when earlier history is missing.

```sql
SELECT e.id AS report_id, e.correlation_id, a.id AS attempt_id,
       json_extract(e.payload_json, '$.rejected_message_id') AS submitted_id,
       json_extract(e.payload_json, '$.message_type') AS attempted_topic,
       a.causation_id AS claimed_parent_id, p.message_type AS parent_topic
FROM events AS e
LEFT JOIN events AS a ON a.id = e.causation_id
  AND a.source = 'emergent-engine' AND a.message_type = 'system.attempt.agent'
LEFT JOIN events AS p ON p.id = a.causation_id
WHERE e.id = :report_id AND e.source = 'emergent-engine'
  AND e.message_type = 'system.error.agent'
  AND json_extract(e.payload_json, '$.kind') = 'rejection'
  AND json_extract(e.payload_json, '$.operation') = 'publish';
```

In this example `attempted_topic` is `action.observed` and `parent_topic`
is `action.proposed`. The publisher sets the submitted ID, correlation ID
and parent ID. It can reuse an ID or name the wrong parent. Treat those IDs
as claims, even when the engine verified the connection. Use the engine's
`attempt_id` to distinguish repeated attempts with the same submitted ID.

The engine timestamps both records when it refuses the publish. The local
attempt carries the same correlation ID as the report. Its
`causation_id` is the submitted parent. Its payload contains `status`
(`refused`), `operation` (`publish`), `primitive`, `message_type`,
`rejected_message_id`, `source_verified` and `verified_agent`.
`source_verified` says the engine linked the connection to a managed
process. A fallback name supplied by the client has `source_verified: false`.
`verified_agent` holds the public attributes of a verified
[Agent URI](agent-identity.md) when available. Otherwise it is `null`.
The submitted body and metadata are absent from both records.

## Know what the history covers

- The engine records named, strict declaration refusals. A refused subscribe
  generates one report with null submitted IDs. Unattributed violations stay
  in the engine log. Admission failures, authentication failures and external
  grant checks occur separately. A policy decision such as `authorization.denied`
  is an application event in its own right.
- Only `system.error.<name>` goes to subscribers. `system.attempt.<name>` is
  reserved for local history even with wildcard subscriptions. Neither system
  topic is available through [IPC replay](event-replay.md).
- The reporter writes both rows in one SQLite transaction. Retention removes
  them together, although their parent can expire first. Budget for two rows
  per refused publish and, by default, two lines in the separate JSON log.
  The JSON log is a best-effort copy. A denial can reach the client before
  the reporter writes to disk. If SQLite fails, the live report keeps the
  submitted IDs and omits the link to the missing attempt. An ID conflict
  never replaces existing evidence. Check the engine log for write failures and
  [check for expired history](configuration.md#check-retention-and-detect-expired-history)
  before interpreting an empty result.
