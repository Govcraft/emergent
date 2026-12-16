"""Append one alert per line, including when the workflow runs again."""

import json
import sys

alert = json.load(sys.stdin)
with open("alerts.jsonl", "a", encoding="utf-8") as output:
    output.write(json.dumps(alert, separators=(",", ":")) + "\n")
