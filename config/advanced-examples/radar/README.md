# Watch a weather radar volume arrive in chunks

See the first sector of a radar scan while the station is still collecting
the rest. Compare a complete Oregon sweep with one missing the same sector
on every replay. Both buttons send the recording through the real engine.

![The missing sector covers 60 degrees southeast of the Oregon radar](../../../docs/images/radar.png)

This educational display can lag, omit observations and show older scans.
**Never use it for weather decisions or alerts.**

## Run the demo

Start in the repository root on Linux with Emergent 0.16.0 and uv. Install
the marketplace SSE sink once. The [topology](emergent.toml) uses its
default Linux path. On first launch uv downloads Python 3.13 and the
dependencies it needs, including MetPy.

```sh
emergent marketplace install sse-sink
emergent --config config/advanced-examples/radar/emergent.toml validate
emergent --config config/advanced-examples/radar/emergent.toml --log-stdout
```

Open [the radar display](http://127.0.0.1:8830/) once the source starts.
Use this address so the browser origin matches the SSE sink on port 8831.
One scan runs at a time. Use **Stop** to interrupt a scan and Ctrl+C to
shut down the engine.

| Action | What to watch |
|---|---|
| **Replay Oregon** | The first 120 rays appear before the scan ends. Six pieces fill the circle with 720 rays. The chunk counter includes one header. |
| **Skip one sector** | Part 4 never arrives. The 600 remaining rays cover about 83% of the circle. The striped wedge marks missing coverage. |
| **Watch live** | Pick a station. Available pieces arrive first. The display turns once every six seconds. Sweeps and volumes advance automatically. |

## Read the live display

**Chunks in** jumps as each part arrives over SSE. **Rays drawn** advances
as the beam paints those measurements. The UTC time beside the beam
statistics is the observation time of the newest ray drawn. The time above
the station name marks the start of the volume.

The line is a display cursor. It turns clockwise at 10 rpm even while
the station is quiet. It reveals each new observation the next time it
crosses that bearing, in stream order. A turn of the line does not imply
a new sweep from the station. While the queue is empty, the cursor keeps
moving and older returns keep fading. The ray count and observation time
hold steady until fresh measurements arrive.
A backlog of earlier sweeps can put the display well behind the live feed.

In automatic mode each incoming ray replaces the previous ray at that
bearing, including bins with no return. A freshly drawn ray starts at full
brightness. Its contrast fades to 30% over six seconds and stays there
until a new reading replaces it. Only new measurements brighten a sector.
The fade affects the display only. It leaves reflectivity and coverage intact.

Sectors carried forward from the previous sweep can come from a different
elevation and do not count toward the current sweep's coverage. The last
sweep of a complete volume can carry over to the next live volume at the
same station.

Select a sweep number to inspect that elevation at full brightness while
other sweeps arrive.
**Follow live** jumps to the latest sweep and resumes automatic advancement.
Each new volume starts in automatic mode. The Oregon replay contains one sweep.

Each sweep samples a different pass of the beam. North is up. Rings mark
40 km steps in slant range. The display keeps the strongest finite
reflectivity in each 1 km bin out to 160 km, rounded to whole dBZ and
clipped to −30 through 70. Dark pixels within a received ray have no
plotted value. The peak and ray counters cover all rays drawn in this volume.
The coverage percentage applies to the selected sweep.

## Follow a stream

1. [radar.py](radar.py) opens one `radar.volume` stream per volume or replay.
   Its first chunk identifies the station and UTC scan time. Each subsequent
   chunk carries a numbered data part with the decoded rays. When a part is
   missing, the source waits one second between checks and interrupts the
   stream after a minute without that part.
2. [frames.py](frames.py) uses the Python SDK's `StreamSubscriber` to check
   frame order and detect 90 seconds of inactivity. It publishes the stream
   ID, frame index, event kind and payload as `radar.frame` events because
   the marketplace SSE sink forwards payloads without SDK stream metadata.
3. [The browser](index.html) checks indices again after SSE delivery and
   paints rays in order. It can request the next volume while the last rays
   are still playing. A detected gap or interruption hides
   the previous sweep so missing sectors remain visible.

There are two independent sequences. **Skip one sector** leaves out an
upstream radar part before publication. The SDK frame indices remain
consecutive. A lost SDK frame instead produces a subscriber gap when the
next index arrives. See [chunked delivery](../../../docs/streaming.md) for
how gaps, errors and terminal frames work. Reconnecting does not backfill
a missed SSE event. Restart the scan for a fresh view.

The default event store saves both the source and forwarded payloads.
Stop the demo when finished to limit disk and network use.

## Data and reproducibility

[NOAA NEXRAD Level II data](https://registry.opendata.aws/noaa-nexrad/)
comes from Unidata's public S3 bucket. [nexrad.py](nexrad.py) looks for
the end of a contiguous run of volume numbers, which wrap at 999. It tries
up to five candidates with an opening record. Check the displayed UTC
timestamp because this heuristic can select an older scan during outages
or gaps in the public listing.

The bundled `krtx.json.gz` contains the first sweep from KRTX volume 601
at 00:33:59 UTC on December 12, 2026. It uses the same decoder as live mode
on parts 002 through 007 under `KRTX/601/20261212-003359-`. Each ray holds
azimuth, angular spacing, sweep number, elevation and 160 base64-encoded
bytes. Live rays also carry UTC milliseconds since midnight. Zero marks an empty bin. Subtract 31 from other codes to get dBZ.
Playback uses a shortened interval of 0.9 seconds per piece.

Run the offline checks from the repository root after installing dependencies.

```sh
uv run --no-project --python 3.13 --with emergent-client==0.16.0 \
  --with metpy==1.7.1 --with 'aiohttp>=3.12,<4' \
  python -B config/advanced-examples/radar/test_radar.py
```

With Chromium and Playwright for Python installed, run the optional browser
test to check gradual playback, waiting for more data and draining the last
part before reporting completion.

```sh
python3 config/advanced-examples/radar/test_playback.py
```
