"""Run the agent-events topology once with local, synthetic OTLP input."""

import json
import os
import secrets
import select
import shutil
import sqlite3
import subprocess
import tempfile
import time
from contextlib import closing
from http.client import HTTPConnection
from pathlib import Path

HERE = Path(__file__).resolve().parent
SERVER = Path.home() / ".local/share/emergent/primitives/bin/mcp-server"
EXTENSION = "io.modelcontextprotocol/events"
META = {
    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
    "io.modelcontextprotocol/clientInfo": {"name": "agent-events", "version": "1"},
    "io.modelcontextprotocol/clientCapabilities": {"extensions": {EXTENSION: {}}},
}


def result(call, success):
    fields = {
        "event.name": "tool_result",
        "tool_name": "Read",
        "success": success,
        "tool_use_id": call,
    }
    return {
        "body": {"stringValue": "private log body"},
        "attributes": [
            {"key": key, "value": {"stringValue": value}}
            for key, value in fields.items()
        ],
    }


def export(token):
    # A successful call and a retried export must not count as two failures.
    records = [
        result("one", "true"),
        result("two", "false"),
        result("two", "false"),
        result("three", "false"),
    ]
    service = {"key": "service.name", "value": {"stringValue": "claude-code"}}
    logs = {
        "resource": {"attributes": [service]},
        "scopeLogs": [{"logRecords": records}],
    }
    http = HTTPConnection("127.0.0.1", 4318, timeout=10)
    try:
        http.request(
            "POST",
            "/v1/logs",
            json.dumps({"resourceLogs": [logs]}),
            {"Content-Type": "application/json", "Authorization": f"Bearer {token}"},
        )
        response = http.getresponse()
        if response.status != 200 or json.loads(response.read()).get("partialSuccess"):
            raise RuntimeError(f"OTLP export failed (HTTP {response.status})")
    finally:
        http.close()


def failed_calls(root):
    db = (root / ".state/events.db").as_uri()
    with closing(sqlite3.connect(f"{db}?mode=ro", uri=True)) as conn:
        rows = conn.execute(
            "SELECT payload_json FROM events WHERE message_type = 'tool.failed'"
        )
        return [json.loads(payload)["call"] for (payload,) in rows]


def receive(client):
    if not select.select([client.stdout], [], [], 10)[0]:
        raise TimeoutError("No MCP response within 10 seconds")
    message = json.loads(client.stdout.readline())
    if "error" in message:
        raise RuntimeError(message["error"])
    return message


def send(client, request_id, method, **params):
    params["_meta"] = META
    request = {"jsonrpc": "2.0", "id": request_id, "method": method, "params": params}
    client.stdin.write(json.dumps(request).encode() + b"\n")


def check(client, token, root):
    send(client, 1, "server/discover")
    discovery = receive(client)["result"]
    assert EXTENSION in discovery["capabilities"]["extensions"]
    send(client, 2, "events/list")
    assert [e["name"] for e in receive(client)["result"]["events"]] == ["tool.alert"]
    send(client, 3, "events/stream", name="tool.alert", arguments={}, cursor=None)
    assert receive(client)["method"] == "notifications/events/active"
    export(token)
    notice = receive(client)
    assert notice["method"] == "notifications/events/event"
    event = notice["params"]
    assert event["data"]["source_verified"] and event["data"]["source"] == "burst"
    assert "threshold" not in event["data"]
    send(
        client,
        4,
        "tools/call",
        name="get_event",
        arguments={"event_id": event["eventId"]},
    )
    result = receive(client)["result"]["structuredContent"]
    assert result["untrusted"] and "private log body" not in json.dumps(
        [notice, result]
    )
    threshold = result["payload"]["threshold"]
    assert threshold["key"] == ["Read"] and threshold["current"] == 2
    # The alert fires at the second failure whatever the filter passed, so
    # check the filter itself: only the failed calls, the retried one once.
    assert sorted(failed_calls(root)) == ["three", "two", "two"]
    print(f"{event['eventId']} tool.alert from burst, 2 distinct failed Read calls")


def run(root):
    token = secrets.token_hex(32)
    shutil.copy(HERE / "emergent.toml", root)
    (root / ".state").mkdir(mode=0o700)
    log = root / "engine.log"
    with (
        log.open("w") as output,
        subprocess.Popen(
            ["emergent", "--config", "emergent.toml", "--log-stdout"],
            cwd=root,
            env=dict(os.environ, AGENT_OTLP_TOKEN=token),
            stdout=output,
            stderr=subprocess.STDOUT,
        ) as engine,
    ):
        try:
            deadline = time.monotonic() + 15
            while "Engine ready" not in log.read_text():
                if engine.poll() is not None or time.monotonic() > deadline:
                    raise RuntimeError(log.read_text()[-2000:])
                time.sleep(0.05)
            with subprocess.Popen(
                [SERVER, "--stdio", "--socket", root / ".state/mcp.sock"],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                bufsize=0,
            ) as client:
                check(client, token, root)
        finally:
            engine.terminate()


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Run this check with Python assertions enabled")
    with tempfile.TemporaryDirectory() as directory:
        run(Path(directory))
