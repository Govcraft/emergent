"""Exercise the actual engine and marketplace binaries with isolated state."""

import json
import os
import shutil
import signal
import sqlite3
import subprocess
import tempfile
import time
from collections import Counter
from contextlib import closing
from pathlib import Path

HERE = Path(__file__).resolve().parent
ENGINE = os.environ.get("EMERGENT_BIN", "emergent")


def messages(root):
    # JSONL may still be buffered while a test is running.
    db = root / "events.db"
    if not db.is_file():
        return []
    with closing(sqlite3.connect(f"{db.as_uri()}?mode=ro", uri=True)) as conn:
        if not conn.execute(
            "SELECT 1 FROM sqlite_master WHERE name='events'"
        ).fetchone():
            return []
        conn.row_factory = sqlite3.Row
        rows = conn.execute(
            "SELECT * FROM events WHERE message_type NOT LIKE 'system.%' "
            "OR message_type LIKE 'system.error.%'"
        )
        return [dict(row, payload=json.loads(row["payload_json"])) for row in rows]


def run(root, goal):
    env = os.environ.copy()
    for key in (
        "XDG_RUNTIME_DIR",
        "XDG_STATE_HOME",
        "XDG_DATA_HOME",
        "XDG_CONFIG_HOME",
    ):
        env[key] = str(root)
    config = root / "emergent.toml"
    subprocess.run(
        [ENGINE, "validate", "--config", config],
        cwd=root,
        env=env,
        check=True,
        stdout=subprocess.DEVNULL,
    )
    log = root / "engine.log"
    with log.open("w") as stream:
        engine = subprocess.Popen(
            [ENGINE, "--config", config],
            cwd=root,
            env=env,
            stdout=stream,
            stderr=subprocess.STDOUT,
        )
        try:
            end = time.monotonic() + 12
            topics = set()
            while engine.poll() is None and time.monotonic() < end:
                topics = {m["message_type"] for m in messages(root)}
                if goal <= topics:
                    break
                time.sleep(0.05)
            else:
                raise RuntimeError(
                    f"Waiting for {goal}, saw {topics}\n{log.read_text()}"
                )
        finally:
            if engine.poll() is None:
                engine.send_signal(signal.SIGINT)
                try:
                    engine.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    engine.kill()
                    engine.wait()
                    raise
    return messages(root)


def check_tally(events, summary, refused):
    """Compare the live subscriber with independent counts from SQLite."""
    inputs = [
        event
        for event in events
        if event["message_type"] in {"action.proposed", "action.observed"}
        or event["message_type"].startswith(("authorization.", "system.error."))
    ]
    tally = summary["payload"]["tally"]
    assert summary["source"] == "count-run"
    assert tally["key"] == [summary["correlation_id"]]
    assert tally["reason"] == "idle" and tally["skipped"] == 0, tally
    assert tally["counts"] == Counter(event["message_type"] for event in inputs)
    assert tally["first_ms"] == min(event["timestamp_ms"] for event in inputs)
    assert tally["last_ms"] == max(event["timestamp_ms"] for event in inputs)
    assert summary["causation_id"] in {event["id"] for event in inputs}
    expected = Counter(
        (e["message_type"], e["payload"].get("kind"), e["payload"].get("operation"))
        for e in inputs
    )
    rows = tally["breakdown"]
    assert len(rows) == len(expected)
    assert {(r["topic"], *r["values"]): r["count"] for r in rows} == expected
    assert expected["system.error.assignment", "rejection", "publish"] == int(refused)


def exercise(root, scenario):
    for fixture in HERE.iterdir():
        if fixture.suffix in {".json", ".cedar", ".cedarschema", ".toml"}:
            shutil.copy(fixture, root)
    config = root / "emergent.toml"
    if "PRIMITIVE_BIN" in os.environ:
        config.write_text(
            config.read_text().replace(
                "~/.local/share/emergent/primitives/bin",
                str(Path(os.environ["PRIMITIVE_BIN"]).resolve()),
            )
        )
    case = json.loads((root / "case.json").read_text())
    goal = {"report.opened"}
    if scenario == "refused":
        # The source still publishes its exit status. Strict enforcement now
        # refuses that one event, independently of Cedar's decision.
        config.write_text(config.read_text().replace(', "exec.exit"', ""))
    elif scenario == "clear":
        case["context"]["embargo"] = False
        goal = {"obligation.fulfilled"}
    elif scenario == "breach":
        record = dict(case, evidence="external-receipt")
        (root / "evidence.json").write_text(json.dumps([record]))
        goal = {"obligation.fulfilled", "prohibition.violated"}
    elif scenario == "denied":
        case["principal"] = 'Agent::"guest"'
    elif scenario == "unavailable":
        case["context"]["embargo"] = False
        (root / "tools.json").write_text("[]")
    elif scenario == "unknown":
        case["context"] = {}
        goal = {"handler.error", "decision.partial", "report.opened"}
    elif scenario == "restart":
        goal = {"conflict.detected"}
    (root / "case.json").write_text(json.dumps(case))

    events = run(root, goal | {"tally.closed"})
    if scenario == "restart":
        # Leave the database in place and restart with no new assignment.
        text = config.read_text()
        config.write_text(
            text[: text.index("[[sources]]")] + text[text.index("[[handlers]]") :]
        )
        due = next(
            m["payload"]["assessment"]["due_ms"]
            for m in events
            if m["message_type"] == "obligation.opened"
        )
        time.sleep(max(0, due / 1000 - time.time() + 0.1))
        events = run(root, {"obligation.violated"})

    def one(topic):
        items = [m for m in events if m["message_type"] == topic]
        assert len(items) == 1, (topic, items)
        return items[0]

    topics = {m["message_type"] for m in events}
    assert not topics & {"workflow.error", "exec.error", "tally.error"}
    assert len({m["correlation_id"] for m in events}) == 1
    check_tally(events, one("tally.closed"), scenario == "refused")
    if scenario == "refused":
        assert "exec.exit" not in topics
        assert one("system.error.assignment")["payload"]["message_type"] == "exec.exit"
    assert ("action.observed" in topics) == (scenario in {"clear", "breach"})
    assert ("prohibition.violated" in topics) == (scenario == "breach")
    assert ("conflict.detected" in topics) == (
        scenario in {"embargo", "breach", "restart", "refused"}
    )
    if scenario in {"clear", "breach"}:
        observed = one("action.observed")
        assert one("obligation.fulfilled")["causation_id"] == observed["id"]
        assert "obligation.violated" not in topics
        if scenario == "breach":
            assert observed["payload"]["evidence"] == "external-receipt"
            breach = one("prohibition.violated")
            assert breach["causation_id"] == observed["id"]
            assert breach["payload"]["assessment"]["rules"] == ["publication-embargo"]
    else:
        overdue = one("obligation.violated")["payload"]["assessment"]
        assert overdue["on_restart"] == (scenario == "restart")
        assert "obligation.fulfilled" not in topics
        if scenario != "restart":
            assert one("report.opened")["payload"]["missed"] == overdue["opened_by"]

    if scenario == "unknown":
        assert set(one("decision.partial")["payload"]["join"]["missing"]) == {
            "authorization",
            "prohibition",
        }
        assert "action.assessed" not in topics
        return
    assert not topics & {"handler.error", "decision.partial"}
    f = one("action.assessed")["payload"]["findings"]
    assert f["obligation"]["verdict"] == "required"
    assert f["capability"]["available"] == (scenario != "unavailable")
    if scenario == "denied":
        assert f["authorization"]["reason"] == "default_deny"
        assert f["permission"]["verdict"] == f["prohibition"]["verdict"] == "no_match"
    else:
        assert f["authorization"]["verdict"] == "granted"
        assert f["permission"]["verdict"] == "permitted"
        assert (f["prohibition"]["verdict"] == "forbidden") == case["context"][
            "embargo"
        ]


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Enable Python assertions to run these checks")
    for name in (
        "embargo",
        "clear",
        "breach",
        "denied",
        "unavailable",
        "unknown",
        "restart",
        "refused",
    ):
        with tempfile.TemporaryDirectory(prefix="duties-") as folder:
            exercise(Path(folder), name)
            print(f"PASS  {name}", flush=True)
