# Bluesky Live

Watch a public social feed turn into four moving streams. When a post gets a sudden burst of attention,
Emergent checks whether people keep reacting ten seconds later. Each browser shares the same upstream
connection and follow-up results.

![Bluesky Live with text hidden, showing four streams and three bursts](../../../docs/images/bluesky-live.png)

## Start the demo

Use Linux, Emergent 0.16.0 and Deno 2.5 or later. No Bluesky account is needed. Run the commands from the
Emergent repository root.

```sh
emergent marketplace install exec-handler once-handler timer-handler join-handler
```

This example needs WebSocket chunking and SSE stream support. Marketplace 0.13.1 predates those features. If
you don't already have the streaming binaries, the following commands install a tested source revision over
the two local binaries.

```sh
(
  set -e
  src=$(mktemp -d)
  dest="$HOME/.local/share/emergent/primitives/bin"
  git clone https://github.com/Govcraft/emergent-primitives.git "$src"
  git -C "$src" checkout --detach f5d783fc105675afe151ca3298023f989260a43b
  for name in websocket-handler sse-sink; do
    (
      \cd "$src/primitives/$name"
      deno compile --allow-env --allow-read --allow-write --allow-net --output "$src/$name" main.ts
      install -m 755 "$src/$name" "$dest/$name"
    )
  done
)
```

Validate the configuration and run the engine.

```sh
config=config/advanced-examples/bluesky-live/emergent.toml
emergent --config "$config" validate
emergent --config "$config" --log-stdout
```

Open [Bluesky Live](http://127.0.0.1:8860/). Use the loopback IP to match the SSE origin. Allow at least 20
seconds for the first comparison. To check connectivity, visit [SSE health](http://127.0.0.1:8861/health).

Stop the engine with Ctrl+C when done. The event store retains a day of public events, including raw post
content and identifiers. A long run can use many gigabytes of disk. The page only requests recent highlights
and activity counts. It never downloads media. Public excerpts may contain sensitive text. **Hide text**
conceals handles and excerpts in the display only.

## Try it

- Click a lane to highlight posts, replies, reposts or likes. Click again to restore all four. Each moving
  light represents one observed creation. The browser spreads each incoming batch over a short interval for
  smooth motion and caps the display at 6,000 simultaneous lights. The five-second rates use the full counts.
- Under **Did the buzz last?**, find a post marked **Checking** and click **Hold posts**. The cards stay put
  as the next ten seconds of results arrive. The numbers count distinct accounts per interval. If a post goes
  from 2 to 8 to 3, the burst slowed even though the last count still beats the first.
- Open **Inside Emergent** to compare the number of joined alerts and completed checks received over the last
  minute. The two counts can differ because checks arrive later. The page samples alerts for readability. The
  detector and follow-up keep running when the display is paused or closed.

## Follow one burst through the topology

1. The page source publishes `sky.opened`. An `exec-handler` connects the WebSocket handler to the public
   [Jetstream v1 feed](https://github.com/bluesky-social/jetstream-legacy#consuming-jetstream). The socket
   groups incoming frames in 80 ms batches. A disconnect, gap or idle timeout triggers a fresh connection.
   There is no backfill.
2. Two handlers independently consume `jet.frame`. Traffic classifies new records into four exclusive
   categories and streams `sky.activity` to the SSE sink. The second handler groups likes, reposts and direct
   replies by their target post. It counts each account once per post per interval, even if it reacts in
   several ways.
3. Every four seconds the detector compares two consecutive ten-second intervals using local chunk timestamps.
   A post qualifies with at least five accounts and at least twice its previous count. The two largest
   qualifying increases produce `sky.surge`. A new stream or gap resets the observation window. This is a
   sample of bursts, not a ranking of all Bluesky posts. Automated accounts can contribute. Edits and
   deletions do not reverse observed activity.
4. The `once-handler` forwards only the first alert per post in two minutes as `sky.breakout`. One subscriber
   fetches a public text preview. The `join-handler` matches the preview to the counts by alert ID and
   publishes `sky.story`. Missing or labeled posts omit the excerpt. A stalled preview results in
   `sky.partial` after 4.5 seconds.
5. In parallel, the `timer-handler` schedules `sky.elapsed` 10.75 seconds after the breakout. The extra time
   allows the newest chunks to reach disk. A separate handler reads the next ten seconds of stored `jet.frame`
   events. It verifies consecutive indexes in the same stream and publishes `sky.checked` with the third
   count. Missing coverage yields **Incomplete**, never an invented zero.
6. The same SSE connection carries the live stream, joined cards and follow-up results. Late viewers get up to
   one minute of recent cards from the local page server.

The read-only adapter in `store.ts` uses the Emergent 0.16 SQLite schema and the default Linux path
`$XDG_DATA_HOME/emergent/bluesky-live/events.db` (under `~/.local/share` by default). Adjust it if you change
the engine name, storage location or backend.

## Verify locally

Inside this directory, run the following checks. The tests use constructed events and need no live network
access once imports are cached.

```sh
deno check *.ts
deno test
deno lint
deno fmt --check
```
