"""Small stdio MCP peer for the local polling example."""

import json
import sys
import time


def issue(number):
    return {
        "name": "issue.opened",
        "eventId": f"docs-{number}",
        "timestamp": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "data": {"project": "docs", "number": number},
    }


def respond(method, params):
    if method == "server/discover":
        return {
            "supportedVersions": ["2026-07-28"],
            "capabilities": {"extensions": {"io.modelcontextprotocol/events": {}}},
            "ttlMs": 0,
            "cacheScope": "private",
        }
    if method == "events/list":
        return {
            "events": [
                {
                    "name": "issue.opened",
                    "delivery": ["poll"],
                    "inputSchema": {"type": "object"},
                    "payloadSchema": {"type": "object"},
                }
            ]
        }
    if method == "events/poll":
        return {
            "events": [] if params.get("cursor") else [issue(41), issue(42)],
            "cursor": "docs-42",
            "hasMore": False,
            "nextPollMs": 60000,
        }
    return None


for line in sys.stdin:
    request = json.loads(line)
    if "id" not in request:
        continue
    reply = {"jsonrpc": "2.0", "id": request["id"]}
    result = respond(request["method"], request.get("params", {}))
    if result is None:
        reply["error"] = {"code": -32601, "message": "Method not found"}
    else:
        reply["result"] = {"resultType": "complete", **result}
    print(json.dumps(reply), flush=True)
