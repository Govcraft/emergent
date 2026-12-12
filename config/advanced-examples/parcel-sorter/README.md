# Parcel sorter

Send three parcels down a conveyor at once. The browser simulates label,
weight and seal scanners. It shows the decisions that come back from the
marketplace handlers through Server-Sent Events (SSE).

![The first parcel has cleared inspection while the other two have triggered warnings](../../../docs/images/parcel-sorter.png)

## Start the belts

Run from the repository root on Linux with Emergent 0.16.0 and uv. The
topology uses Python 3.12 or newer and the default marketplace paths.
Install any missing primitives on the first run.

```sh
emergent marketplace install once-handler timer-handler join-handler sse-sink
emergent --config config/advanced-examples/parcel-sorter/emergent.toml validate
emergent --config config/advanced-examples/parcel-sorter/emergent.toml --log-stdout
```

Open [the sorting hall](http://127.0.0.1:8820/) and click **Run all three**.
Keep the tab visible so the browser can send scans on time. The first run
may take a few seconds while uv installs dependencies. Use Ctrl+C to stop.
The dashboard and SSE feed use loopback ports 8820 and 8821.

## Try each handler

| Lane | Try this | Watch for |
|---|---|---|
| Repeat scan | Click **Rescan label** on the first belt. | The `once-handler` reports `scan.duplicate`. A label cannot count as a seal. |
| Slow scanner | Wait until the second parcel has been on the belt for six seconds. | The `timer-handler` fires at four seconds. The seal arrives at six and the parcel still ships. A faster parcel cancels the timer. |
| Silent scanner | Wait eight seconds, then click **Send seal**. Repeat with a fresh batch and send it during the warning. | The `join-handler` lists the missing seal in `parcel.held`. A late scan goes to `scan.late`. An on-time seal completes the join. |

## Follow a parcel

The [source](scanners.py) publishes only `parcel.opened` and `scan.read`.
The [topology](emergent.toml) contains the decision rules.

- Opening a parcel starts a four-second warning timer and an eight-second
  join for an explicit list of stations. Both use the parcel ID.
- The first read for each parcel and station becomes `scan.accepted`.
  The once handler remembers this pair for 60 seconds.
- The join emits `parcel.ready` only after receiving all three distinct
  scans. This cancels a pending warning. Each new batch uses fresh IDs.

The browser shows events for its current batch. The handlers persist their
own state across restarts. Reconnecting to SSE does not replay lost events.
For delivery guarantees and storage details, see the
[durable handlers guide](../../../docs/primitives/durable-handlers.md).
