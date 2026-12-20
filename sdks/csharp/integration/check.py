"""Check the actual NuGet package, generated files and engine without publishing anything."""

import argparse
import json
import os
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from xml.etree import ElementTree

SDK = Path(__file__).resolve().parents[1]
ROOT = SDK.parents[1]
EXAMPLE = ROOT / "config/examples/csharp"


def command(cwd: Path, *args: str | Path) -> str:
    result = subprocess.run(
        args,
        cwd=cwd,
        capture_output=True,
        text=True,
        timeout=300,
        check=False,
    )
    if result.returncode:
        raise RuntimeError(f"{args}\n{result.stderr}\n{result.stdout}")
    return result.stdout


def prepare(root: Path) -> None:
    feed = root / "feed"
    command(SDK, "dotnet", "pack", "Govcraft.Emergent", "-c", "Release", "-o", feed)
    if len(list(feed.glob("Govcraft.Emergent.*.nupkg"))) != 1:
        raise AssertionError("Expected a single SDK package")
    # Never accidentally test an earlier local cache entry or a public copy.
    os.environ["NUGET_PACKAGES"] = str(root / "packages")
    (root / "data").mkdir()
    (root / "config").mkdir()
    os.environ["XDG_RUNTIME_DIR"] = str(root)
    os.environ["XDG_DATA_HOME"] = str(root / "data")
    os.environ["XDG_CONFIG_HOME"] = str(root / "config")
    config = ElementTree.parse(EXAMPLE / "NuGet.Config")
    checkout = config.find("./packageSources/add[@key='checkout']")
    assert checkout is not None
    checkout.set("value", str(feed))
    config.write(root / "NuGet.Config", encoding="utf-8", xml_declaration=True)


def build(root: Path, source: Path) -> None:
    command(root, "dotnet", "build", source, "-p:TreatWarningsAsErrors=true")


def run(
    engine: Path, root: Path, label: str, config: str, expected: str
) -> list[sqlite3.Row]:
    path = root / f"{label}.toml"
    database = root / f"{label}.db"
    config = config.replace("[engine]", f'[engine]\nsocket_path = "{root}/ipc.sock"')
    config += f'\n[event_store]\nsqlite_path = "{database}"\njson_log = false\n'
    path.write_text(config)
    command(root, engine, "validate", "--config", path, "--json")
    output = root / f"{label}.log"
    with output.open("w") as log:
        process = subprocess.Popen(
            [engine, "--config", path, "--log-stdout"],
            cwd=root,
            stdout=log,
            stderr=subprocess.STDOUT,
        )
        try:
            deadline = time.monotonic() + 25
            while process.poll() is None and time.monotonic() < deadline:
                if expected in output.read_text():
                    break
                time.sleep(0.05)
            else:
                raise AssertionError(
                    f"Missing {expected} in {label}\n{output.read_text()}"
                )
        finally:
            if process.poll() is None:
                process.terminate()
            try:
                process.wait(timeout=12)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
                raise
    if process.returncode or "shutdown complete" not in output.read_text():
        raise AssertionError(output.read_text())
    with sqlite3.connect(database) as db:
        db.row_factory = sqlite3.Row
        rows = db.execute("SELECT * FROM events ORDER BY rowid").fetchall()
    print(f"Passed {label}", flush=True)
    return rows


def trace(rows: list[sqlite3.Row], first: str, second: str) -> list[sqlite3.Row]:
    origins = {r["id"]: r for r in rows if r["message_type"] == first}
    results = [r for r in rows if r["message_type"] == second]
    assert results
    for row in results:
        origin = origins[row["causation_id"]]
        assert row["correlation_id"] == origin["correlation_id"]
    return results


def orders(rows: list[sqlite3.Row]) -> None:
    results = trace(rows, "order.placed", "order.tax-calculated")
    assert len(results) == 1
    assert results[0]["correlation_id"].startswith("cor_")
    assert results[0]["source"] == "calculate-tax"
    assert json.loads(results[0]["payload_json"]) == {"Id": "A42", "TaxCents": 825}


def scaffold(engine: Path, root: Path) -> None:
    config = '[engine]\napi_port = 0\nenforce_declarations = "strict"\n'
    for role, name, options in [
        ("source", "ticker", ["-p", "timer.tick"]),
        ("handler", "forward", ["-S", "timer.*", "-p", "result.forwarded"]),
        ("sink", "console", ["-S", "result.forwarded"]),
    ]:
        output = command(
            root, engine, "scaffold", "-l", "csharp", "-t", role, "-n", name, *options
        )
        build(root, Path(name) / "main.cs")
        # Execute the snippets actually printed by the CLI.
        config += (
            "\n" + output[output.index("[[") : output.index("4. Start")].strip() + "\n"
        )
    rows = run(engine, root, "scaffold", config, '{"sequence":1}')
    result = trace(rows, "timer.tick", "result.forwarded")[0]
    assert json.loads(result["payload_json"]) == {"sequence": 1}


def identity(engine: Path, root: Path, cli: Path) -> None:
    uri = "agent://agents.example/assistant/chat/llm_chat_01h455vb4pex5vsknk084sn02q"
    public = {}
    for name in ("issuer", "assistant"):
        key = f"{name}.key"
        command(root, cli, "key", "generate", "--out", key)
        public[name] = command(root, cli, "key", "public", "--key", key).strip()
    token = command(
        root,
        cli,
        "attest",
        "issue",
        "--key",
        "issuer.key",
        "--agent",
        uri,
        "--agent-key",
        public["assistant"],
        "--capability",
        "assistant/chat/propose",
        "--audience",
        "emergent:test",
        "--ttl",
        "5m",
    )
    (root / "assistant.token").write_text(token)
    shutil.copy(SDK / "integration/identity.cs", root)
    build(root, Path("identity.cs"))
    config = f"""
[engine]
api_port = 0
enforce_declarations = "strict"

[agent_identity]
audience = "emergent:test"
trusted_roots = {{ "agents.example" = ["{public["issuer"]}"] }}

[agent_identity.primitives.assistant]
uri = "{uri}"
capability = "assistant/chat/propose"

[[handlers]]
name = "assistant"
path = "dotnet"
args = ["run", "--file", "identity.cs", "--no-build"]
publishes = ["action.proposed"]
subscribes = ["action.proposed"]
"""
    rows = run(engine, root, "identity", config, f"Verified {uri}")
    proposal = next(r for r in rows if r["message_type"] == "action.proposed")
    assert json.loads(proposal["metadata_json"])["verified_agent"]["uri"] == uri


def launcher(name: str) -> str:
    return f'path = "dotnet"\nargs = ["run", "--file", "{name}.cs", "--no-build"]'


def mixed(engine: Path, root: Path, config: str) -> None:
    shutil.copy(SDK / "integration/mixed.py", root)
    python = f'path = {json.dumps(sys.executable)}\nargs = ["mixed.py"]'
    for name in ("orders", "receipt"):
        assert launcher(name) in config
        config = config.replace(launcher(name), python)
    rows = run(engine, root, "mixed", config, "Python received all C# results")
    results = trace(rows, "order.placed", "order.tax-calculated")
    assert len(results) == len({row["correlation_id"] for row in results}) == 3


def check(engine: Path, root: Path, aot: bool, python: bool) -> None:
    prepare(root)
    config = (EXAMPLE / "emergent.toml").read_text()
    native = config
    for source in sorted(EXAMPLE.glob("*.cs")):
        shutil.copy(source, root)
        build(root, Path(source.name))
        if aot:
            destination = root / "native" / source.stem
            command(
                root,
                "dotnet",
                "publish",
                source.name,
                "-c",
                "Release",
                "-o",
                destination,
                "-p:TreatWarningsAsErrors=true",
                "-p:IlcTreatWarningsAsErrors=true",
            )
            command_line = launcher(source.stem)
            assert command_line in native
            native = native.replace(
                command_line, f'path = "{destination / source.stem}"'
            )
    expected = '{"Id":"A42","TaxCents":825}'
    orders(run(engine, root, "managed", config, expected))
    if aot:
        orders(run(engine, root, "native", native, expected))
    if python:
        mixed(engine, root, config)
    for source in ("anonymous.cs", "permissions.cs"):
        shutil.copy(SDK / "integration" / source, root)
        build(root, Path(source))
    jit = config.replace("calculate-tax.cs", "anonymous.cs")
    rows = run(engine, root, "anonymous", jit, '{"id":"A42","taxCents":825}')
    assert len(trace(rows, "order.placed", "order.tax-calculated")) == 1

    probe = config.replace("calculate-tax.cs", "permissions.cs")
    rows = run(engine, root, "permissions", probe, '{"chunk":123}')
    assert not any(r["message_type"] == "undeclared.action" for r in rows)
    assert any(r["message_type"] == "system.attempt.calculate-tax" for r in rows)
    frames = trace(rows, "order.placed", "order.tax-calculated")
    metadata = [json.loads(row["metadata_json"]) for row in frames]
    assert [m["stream"] for m in metadata] == ["start", "chunk", "end"]
    assert [m["index"] for m in metadata] == [0, 1, 2]
    assert len({m["stream_id"] for m in metadata}) == 1
    scaffold(engine, root)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--engine", type=Path, default=ROOT / "target/debug/emergent")
    parser.add_argument(
        "--agent-uri",
        type=Path,
        help="path to agent-uri 0.5.1 for an Ed25519 login test",
    )
    parser.add_argument(
        "--aot",
        action="store_true",
        help="also publish and run all three Native AOT apps",
    )
    parser.add_argument(
        "--python",
        action="store_true",
        help="also run a Python source and sink using this interpreter's Emergent SDK",
    )
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="ec-", dir="/tmp") as temp:
        check(args.engine.resolve(), Path(temp), args.aot, args.python)
        if args.agent_uri:
            identity(args.engine.resolve(), Path(temp), args.agent_uri.resolve())
