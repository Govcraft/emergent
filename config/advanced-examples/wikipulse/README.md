# WikiPulse

Watch Wikipedia change across language editions. Each trail starts at a
language code and travels inward for five seconds. Tap a code to isolate
an edition, or open a title to read that revision.

![WikiPulse showing a minute of recorded edits](../../../docs/images/wikipulse.png)

## Run through Emergent

Start in the repository root on Linux with Emergent 0.16.0, uv and Python 3.
The source uses uv to select Python 3.12 or newer and the published Python SDK.
Install the sink once. Adjust its path in [emergent.toml](emergent.toml) if
you use a different marketplace directory.

```sh
emergent marketplace install sse-sink
emergent --config config/advanced-examples/wikipulse/emergent.toml validate
emergent --config config/advanced-examples/wikipulse/emergent.toml --log-stdout
```

In another terminal, also from the repository root, serve the dashboard.

```sh
python3 -m http.server 8818 --bind 127.0.0.1 --directory config/advanced-examples/wikipulse
```

Open [the local dashboard](http://127.0.0.1:8818/). **Live · Emergent**
means a revision has arrived through the engine. The SSE sink listens on
loopback port 8819 and allows this exact browser origin. Stop both commands
with Ctrl+C.

## Follow one edit

1. [edits.py](edits.py) reads [Wikimedia EventStreams](https://wikitech.wikimedia.org/wiki/Event_Platform/EventStreams_HTTP_Service).
   It keeps article edits and creations, excluding test wikis.
2. The Python source publishes one complete `article.changed` event per
   revision. It includes the language, title, revision ID, signed byte
   change, creation flag and bot flag. The engine stores these events
   locally. Usernames and edit summaries stay out of the payload.
3. The marketplace `sse-sink` forwards each event to connected browsers.
   The dashboard counts the last 60 seconds of arrivals. For a single
   result split across messages, see [test-progress](../../../docs/streaming.md#try-it-with-a-live-test-run).

From the rim inward, the four rings mark changes of 10, 100, 1,000 and
10,000 bytes on a logarithmic scale. Larger changes stop at the innermost
ring. Equal gains and losses reach the same depth in opposite directions.
A rewrite can leave the byte count unchanged.

**Hide bots** filters edits marked as automated. The feed can lag, skip
or repeat changes. Pausing live mode discards incoming edits. Returning
live starts a fresh window.

## Preview without the engine

Open [index.html](index.html) from disk to connect directly to Wikimedia.
Select **Recorded edits** to play the built-in sample offline. Direct mode
also switches to the labeled replay after 14 seconds without edits.
Emergent mode stays on the local feed even if it disconnects.

The sample uses public revision metadata captured on December 12, 2026 UTC.
Titles link to the work of [Wikipedia contributors](https://www.wikipedia.org/).
