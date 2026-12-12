# Liquidity Ocean

Watch two public order books change in real time. Pick BTC, ETH or SOL against USD, then toggle Coinbase or
Kraken to see how much of each ridge comes from one venue. No exchange account or API key is required.

![BTC depth on Coinbase and Kraken, with bid and ask ridges receding into history](../../../docs/images/liquidity-ocean.png)

## Run locally

Use Emergent 0.16.0, Deno 2.5 or later, and a browser with WebGL 2 for the shaded surface. Browsers without
WebGL 2 use a simpler wireframe. The paths in the configuration use the Linux marketplace installation
directory.

The 0.13.1 marketplace binaries predate WebSocket chunking and SSE stream forwarding. These commands install
the two streaming primitives from a tested revision. They replace any existing binaries of the same name. Run
them from the Emergent repository root.

```sh
emergent marketplace install exec-handler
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

Start the pipeline from the same repository root.

```sh
config=config/advanced-examples/liquidity-ocean/emergent.toml
emergent --config "$config" validate
emergent --config "$config" --log-stdout
```

Open [Liquidity Ocean](http://127.0.0.1:8840/) and give the history twelve seconds to fill. The page connects
to the SSE sink on port 8841. Use the exact loopback address above to match the configured origin. Stop the
engine with Ctrl+C when done. The event store retains a day of data and can grow by gigabytes per hour during
a busy session.

## Watch an instant replay

Leave **Auto replay** on. The live view keeps running while a second ocean shows a single exchange at half
speed. The gold marker follows the price where liquidity dropped. Drag the timeline to inspect the drop, use
the replay pause and restart buttons or cycle through 0.5×, 0.25× and 1×. The top pause button controls the
live surface separately.

![A drop in Kraken buy orders plays beside the live BTC market](../../../docs/images/liquidity-replay.png)

The timeline covers ten seconds before the event and two seconds after it. It shows the dollar value at one
exact price. The ridge combines all the levels in that price band and moves smoothly, so the ridge may stay
high when the marked level disappears. A gap in the gold line means the exact amount was unavailable. It could
have fallen below the $50,000 recording threshold or moved outside the visible bands. A drop in displayed size
can reflect trades, cancellations or both.

On startup, the page looks for recent recordings from the last two minutes. On a cold start the detector needs
eleven seconds of history, then a qualifying drop and another two seconds of market data. Quiet markets may
take longer. Each replay closes four seconds after playback ends. Pausing or scrubbing holds the clip for
inspection. Closing it lets the next matching event open automatically.

## Read the surface

**Read the front edge like a price scale.** Prices rise from left to right. At each price the height
represents how many dollars are waiting in open orders. Ten coins offered at $100 each contribute $1,000 to
the peak near $100. Moving up or down changes the amount waiting at that price. The peaks can also shift
sideways because the scale follows the midpoint.

Hover or tap along the price labels to inspect the latest orders, or point at a ridge further back for an
older sample. Each venue groups prices around its own midpoint. With both selected, the axis gives approximate
prices using their average midpoint. The tooltip shows the separate price ranges.

- Bids sit on the left, asks on the right. The front edge is the latest depth. Each row behind it represents
  an older sample. Pause to inspect a row, then resume to return to the live feed.
- Each side has 48 bands measured outward from each exchange's own midpoint. A band spans 0.25 basis points
  for BTC, 0.5 for ETH or 1 for SOL. One basis point equals 0.01%. Hover or tap a band to see each venue's
  dollar value, rounded to whole dollars.
- Taller ridges mean more resting order value. Green and gold indicate more Coinbase depth. Blue and pink
  indicate more Kraken depth. The surface uses a logarithmic scale and eases toward each new shape over
  successive animation frames. The tooltip and totals use the underlying band values.
- The quote averages the selected venues' midpoints. Change is relative to the oldest displayed sample. Each
  ring marks an incoming execution. Teal means a buyer took an ask, coral means a seller took a bid. Larger
  trades make larger rings. The steadily moving tape samples executions during bursts.
- The footer counts price-level updates and depth chunks over the last second, plus incoming WebSocket frames
  since page load. These counts cover both venues and all three pairs, regardless of selection.

## Follow the stream

1. The local page server (`shore.ts`) publishes `ocean.opened`. The configured `exec-handler` instances issue
   connection and subscription commands for the
   [Coinbase Exchange feeds](https://docs.cdp.coinbase.com/exchange/websocket-feed/channels) and the Kraken v2
   [book](https://docs.kraken.com/exchange/api-reference/spot-websocket-v2/book) and
   [trade](https://docs.kraken.com/exchange/api-reference/spot-websocket-v2/trade) channels.
2. Each `websocket-handler --chunk-ms 50` opens a stream for its connection. A chunk holds an ordered array of
   frames. Coinbase sends batched level 2 changes, matches and heartbeats. Kraken sends up to 500 levels per
   side and live trades.
3. Each `depth.ts` handler maintains the books for one venue. It applies absolute quantities, removes zero
   levels and publishes a complete set of visible bands for every changed pair in an `ocean.depth` stream. The
   browser can join midstream. A detected input gap, invalid book or 15 seconds of inactivity triggers a new
   connection and snapshot.
4. The SSE sink forwards stream events to the browser. If one venue stops reporting, the page can continue
   with the other and shows **Partial**. Check [sink health](http://127.0.0.1:8841/health) and the engine log
   if the display stays on **Waiting**.

This visualization can lag or miss trades. It does not verify exchange checksums or backfill gaps. Do not use
it for trading.

## How replay works

- The SSE sink and `detector.ts` subscribe independently to `ocean.depth`. Each projection includes visible
  levels of at least $50,000 and a final explicit update if a level falls below that floor. The detector
  compares the same exchange, side and exact price across consecutive observations. Levels that simply move
  outside the display cannot trigger a replay.
- After at least half a second above the threshold, a drop of at least 75% in one update qualifies if the
  reduction reaches $150,000 for BTC, $100,000 for ETH or $75,000 for SOL. The detector publishes `ocean.wall`
  with the original depth message as its cause, then waits 30 seconds before another alert for that pair on
  that venue stream.
- `replay.ts` reads the venue's recorded chunks from the engine's SQLite event store. It checks consecutive
  stream indexes, locates the triggering sample, then sends up to 20 observations per chunk in a separate
  `ocean.replay` stream. The browser discards incomplete streams. An incoming recording never interrupts a
  clip already playing.
- The page server's loopback `/latest` endpoint reconstructs recent highlights from stored alerts for viewers
  who join late. New clips arrive over the same SSE connection as live depth. The detector and replay handler
  run even when no browser is connected.

The read-only adapter in `archive.ts` uses the Emergent 0.16 SQLite schema and the Linux default path
`$XDG_DATA_HOME/emergent/liquidity-ocean/events.db` (under `~/.local/share` by default). Adjust the adapter if
you change the engine name, path or storage backend.

## Test offline

After Deno has cached the imports, run these checks inside the example directory.

```sh
deno check depth.ts shore.ts detector.ts replay.ts
deno test
deno lint
deno fmt --check
```
