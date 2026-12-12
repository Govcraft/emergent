#!/bin/sh
# This demo's readers use the last minute of SQLite history. Keep 15 minutes
# and reclaim old rows in small transactions alongside the active WAL writer.
set -eu
store=/var/lib/starfield/.local/share/emergent/bluesky-live
[ -f "$store/events.db" ] || exit 0
# The engine opens this redundant debug copy in append mode. Never unlink
# an active file or let a day's worth of raw Jetstream frames accumulate.
for log in "$store"/logs/events-*.jsonl; do
    [ -f "$log" ] || continue
    truncate -s 0 "$log"
done
cutoff=$(( ($(date +%s) - 900) * 1000 ))
while [ "$(sqlite3 -cmd '.timeout 4000' "$store/events.db" "
  DELETE FROM events WHERE rowid IN (
    SELECT rowid FROM events WHERE timestamp_ms < $cutoff ORDER BY timestamp_ms LIMIT 250
  );
  SELECT changes();")" = 250 ]; do
    sleep 0.05
done
