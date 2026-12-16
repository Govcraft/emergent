# Bluesky Live

Watch a public social feed light up a sky of posts. When a post gets a sudden burst of attention, Emergent
checks whether people keep reacting ten seconds later. Emergent computes one topic map and one set of
follow-up results for all viewers.

[Open Starfield](https://starfield.govcraft.ai/) ·
[Read the story](https://www.rodriguez.today/articles/starfield-next-ten-seconds)

![A burst of attention in Bluesky Starfield with post text hidden](../../../docs/images/bluesky-starfield.png)

## Start the demo

Use Linux, Emergent built from this checkout, Deno 2.5 or later and uv. The event store settings require an
engine after 0.16.0. Run from the Emergent repository root. No Bluesky account, GPU or paid service is needed.
Prepare the Python handler before starting the engine. On first use, uv installs the declared dependencies and
the handler caches about 507 MiB of model files from
[Model2Vec's multilingual Potion model](https://huggingface.co/minishlab/potion-multilingual-128M). Use the
same user and cache directory when starting the demo. Text analysis runs locally.

WebSocket chunking and SSE stream forwarding require marketplace primitives
[v0.14.0](https://github.com/Govcraft/emergent-primitives/releases/tag/v0.14.0) or later. The `--force` flag
replaces existing copies of these six binaries.

```sh
emergent marketplace install --force exec-handler once-handler timer-handler join-handler websocket-handler sse-sink
uv run --script config/advanced-examples/bluesky-live/atlas.py --prepare
```

Validate the configuration and run the engine.

```sh
config=config/advanced-examples/bluesky-live/emergent.toml
emergent --config "$config" validate
emergent --config "$config" --log-stdout
```

Open [Bluesky Live](http://127.0.0.1:8860/). Use the loopback IP to match the SSE origin. Allow at least 20
seconds for the first comparison. To check connectivity, visit [SSE health](http://127.0.0.1:8861/health).

Stop the engine with Ctrl+C when done. The event store keeps recent public events, including raw post content
and identifiers. It targets 15 minutes and 1 GiB of live SQLite data with a check every minute. The duplicate
JSONL log is disabled. Allow
[extra space for indexes, WAL and incoming events](../../../docs/configuration.md#plan-disk-space). The page
receives recent highlights, activity counts and short post keys. It never downloads media. Public excerpts may
contain sensitive text. **Hide text** conceals handles and excerpts in the display only.

## Try it

### Starfield

Each star represents a post. Older posts enter when someone reacts to them. Direct replies orbit the parent
and reposts send out rings. A reply also creates its own star. Stars fade after 23 quiet seconds. The display
keeps at most 12,000 stars, eight satellites and five simultaneous rings per post.

The camera moves toward selected bursts, prioritizing recent posts with readable text. The flare marks the
featured burst. Use **Next burst** to look around or turn off **Auto focus** to pin a post. Hover over a star
for its observed activity, or select a highlighted burst to focus on it. The eye button hides public excerpts
in both views.

The **Total** row estimates the post's lifetime likes, replies and reposts. Emergent starts with the counts
reported by Bluesky at the displayed time and adds new reactions from the stream. The next lookup replaces the
estimate, so totals can move down as well as up. The API can cache results, the stream can miss events, and
undoing a reaction only affects the next lookup. A dash means a count was unavailable.

**Last 20s** shows individual reactions observed in the stream. These creations can include reactions later
undone. The numbers overlap with the API totals and should not be added to them. The card shows distinct
accounts in three separate ten-second windows. Someone who likes and reposts contributes two reactions but
only one account in that window.

### Topic map

![The 12 topic groups with lines showing attraction toward active breakouts](../../../docs/images/bluesky-topics.png)

Choose [Topic map](http://127.0.0.1:8860/#map) to see the groups together. Select a flaring star to follow it
in Starfield. Both views use the same map from Emergent.

| Signal     | How to read it                                                                                                                                                               |
| ---------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Position   | The local model compares text with examples for 12 fixed topics. Each has a stable region.                                                                                   |
| Distance   | Within a topic, similar text tends to land closer together. Distances between topic centers are arbitrary.                                                                   |
| Size       | Combined likes, replies and reposts on a log scale, capped at 10,000. Breakouts use the live estimate when available. Other posts use reactions observed while active.       |
| Brightness | Reaction rate over the latest five seconds.                                                                                                                                  |
| Color      | Orange means more reactions than the preceding five seconds, blue means fewer and white means the same.                                                                      |
| Gravity    | Lines connect related posts to a breakout in their topic. Stronger semantic matches move farther toward it. The pull fades during the last six seconds of a 20-second burst. |

**Cooling** describes the pace right now. **Grew** on a breakout card records what happened during the ten
seconds after detection. Both can be true if a post surged and has since slowed down. The star counts
reactions, while the card counts distinct accounts.

Topic matches are approximate. A like can reference a post whose text never appeared in the stream. Textless
posts and weak matches stay in the Starfield background at stable positions derived from their IDs. The topic
map omits them. The model uses up to 128 tokens per post and keeps up to 32,000 classified placements for
returning posts. It uses existing breakout previews and makes no additional post lookups.

### Flow

![Bluesky Live with text hidden, showing four streams and three bursts](../../../docs/images/bluesky-live.png)

- Select **Flow** or [open it directly](http://127.0.0.1:8860/#flow). Click a lane to highlight posts,
  replies, reposts or likes. Click again to restore all four. Each moving light represents one observed
  creation. The browser spreads each incoming batch over a short interval for smooth motion and caps the
  display at 6,000 simultaneous lights. The five-second rates use the full counts.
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
2. Three handlers independently consume `jet.frame`. Traffic classifies new records into four exclusive
   categories and streams `sky.activity` to the SSE sink. Each batch includes the action type and the first 64
   bits of the SHA-256 hash of the target post URI. A new post uses its own URI. These keys let the browser
   attach reactions and alerts to the same star without sending reactor identities. On load, the loopback
   `/sky` endpoint reads the last 24 seconds of activity and map updates to populate the field. The second
   handler groups likes, reposts and direct replies by their target post. It counts each account once per post
   per interval, even if it reacts in several ways.
3. After 20 seconds of warm-up, the example's `Audience` detector compares two sliding ten-second windows on
   every chunk. It updates only posts whose reactions arrived, moved between windows or expired. A post
   crosses the threshold when at least five distinct accounts reacted in the latest window and that count is
   at least twice the previous count. Every crossing produces `sky.surge`, even when several posts cross in
   one chunk. The post must fall below the threshold before it can trigger again. Windows use local chunk
   timestamps and reset on a new stream or gap. Automated accounts can contribute. Edits and deletions do not
   reverse observed activity.
4. The `once-handler` forwards only the first alert per post in two minutes as `sky.breakout`. One subscriber
   fetches a public text preview and post totals. The `join-handler` matches the preview to the counts by
   alert ID and publishes `sky.story`. Missing or labeled posts omit the excerpt. A stalled preview results in
   `sky.partial` after 4.5 seconds.
5. In parallel, the `timer-handler` schedules `sky.elapsed` 10.75 seconds after the breakout. The extra time
   allows the newest chunks to reach disk. A separate handler reads the next ten seconds of stored `jet.frame`
   events. It verifies consecutive indexes in the same stream and publishes `sky.checked` with the third
   count. Missing coverage yields **Incomplete**, never an invented zero.
6. The same SSE connection carries the live stream, joined cards and follow-up results. Late viewers get up to
   one minute of recent cards from the local page server.
7. The `live-totals` handler uses the short post key to match each `sky.preview` to subsequent `sky.activity`
   chunks. Each chunk that changes totals produces one `sky.tally` with an `updates` array of
   `{ id, star, totals }` entries. Even a burst affecting hundreds of posts costs one publish. The SSE sink
   shares the batch with every viewer and the map uses it to resize stars. Revisions keep older history from
   overwriting live updates. Baselines expire after 90 seconds. If the handler fails, Emergent restarts it and
   it rebuilds its in-memory estimates as previews and refreshed snapshots arrive.
8. When the focused snapshot is over 31 seconds old, the viewer requests a refresh. The local source resolves
   the saved breakout ID in the event store and publishes `sky.focused`. Requests from multiple viewers
   coalesce for 30 seconds. The preview handler publishes `sky.totals` to the SSE sink and the live totals
   handler. This resets the estimate to the latest reported values, independent of the burst timer.
9. The Python `star-atlas` handler embeds new post text from `jet.frame` and available `sky.preview` excerpts.
   It combines `sky.activity`, `sky.breakout`, `sky.totals` and `sky.tally` with those embeddings. On incoming
   chunks, at most once every 300 ms, it sends changed stars in `sky.map` through SSE. Each row contains a
   short post key, x, y, topic, normalized size and brightness, momentum color, optional attraction target and
   last activity time. The handler refreshes unchanged positions every 18 seconds for late viewers. Browsers
   interpolate between updates and control the camera. No vectors or raw text travel in map events.

The read-only adapter in `store.ts` uses the Emergent 0.16 SQLite schema and the default Linux path
`$XDG_DATA_HOME/emergent/bluesky-live/events.db` (under `~/.local/share` by default). Adjust it if you change
the engine name, storage location or backend.

## Verify locally

Inside this directory, run the following checks. The tests use constructed events and need no live network
access once imports and model files are cached.

```sh
uv run --script atlas.py --test
uvx ruff check atlas*.py
uvx ruff format --check atlas*.py
deno check *.ts
deno test
deno lint
deno fmt --check
```

## Serving the demo over HTTPS

The [deployment files](deploy/) are for a dedicated Debian 13 container. The engine and its children run under
the unprivileged `starfield` account. The HTTPS proxy sends traffic to nginx in the container. nginx serves
the static page and assets, forwards `/events` to the SSE sink without buffering and sends only `/sky`,
`/recent` and `/focus` to the page source. Both processes stay on loopback. Leave the engine management API
and the sink health endpoint private.

- Set the host name in `deploy/nginx.conf` and the corresponding HTTPS origin in `deploy/starfield.service`.
  The origin is checked for `POST /focus`. Browsers use a same-origin event stream over HTTPS and start with
  excerpts hidden. This is a display preference. The stream still carries public excerpts and authors.
- Preserve the example's repository path under `/opt/starfield`. Install Emergent, Deno and uv in
  `/opt/starfield/bin`, with the six required primitives in `/opt/starfield/primitives/bin`. Link that
  primitives directory at `/var/lib/starfield/.local/share/emergent/primitives`. Keep the installation
  read-only to the service user. Cache the Deno dependencies and prepare the model as that user before
  starting the service. The unit runs uv and the model offline.
- Install and enable `starfield.service`. The engine manages history. For an existing installation, validate
  the new configuration with the upgraded binary first. Retire `starfield-history.timer` and its one-shot
  service at cutover so no external job writes the database. Verify that `event_retention.last_success_ms`
  advances and review any existing JSONL files separately. Disabling the log leaves old files in place.
- Serve the configured nginx vhost behind a TLS proxy that preserves the host header and streams SSE. The
  default configuration limits simultaneous streams to 100. Check sustained delivery and the available
  bandwidth before increasing that limit.

### Search, sharing and analytics

[Starfield](https://starfield.govcraft.ai/) has one canonical URL. The topic map and flow are views of the
same page. The HTML includes Open Graph, X card and WebApplication metadata. The 1200 × 630 JPEG in `deploy/`
shows an actual breakout with the post and author omitted. When hosting a copy, replace the URLs in
`index.html`, `deploy/robots.txt` and `deploy/sitemap.xml` with your own. Keep the four live endpoints out of
search results.

The public nginx configuration uses `http_sub_module` to insert the Pulse tracker only on the homepage. Local
Deno runs load no tracker. Pulse respects Do Not Track, excludes queries and fragments, and counts pageviews
and clicks on controls marked with `data-umami-event`. No post text, post identifiers or live feed events are
attached. For another host, remove the `sub_filter` and tracker CSP entries or replace the domain, tracker URL
and website ID with your own. Check the public HTML and image after deploying, then open the topic map and
verify one `view-topic-map` event in Pulse.
