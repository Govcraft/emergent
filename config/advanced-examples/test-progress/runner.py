"""Run a fixed local suite and publish each line as nextest produces it."""

import asyncio
import os

from emergent import EmergentHandler, EmergentMessage


async def run_tests(handler: EmergentHandler, request: EmergentMessage) -> None:
    async with await handler.open_stream("tests.output", request) as output:
        # The trigger supplies trace IDs only. Never execute commands from a message.
        env = os.environ.copy()
        env.pop("EMERGENT_SOCKET", None)
        process = await asyncio.create_subprocess_exec(
            "cargo",
            "nextest",
            "run",
            "--color",
            "never",
            "-p",
            "emergent-client",
            "--lib",
            "chunked",
            stdout=asyncio.subprocess.PIPE,
            stderr=asyncio.subprocess.STDOUT,
            env=env,
        )
        try:
            assert process.stdout is not None
            async for line in process.stdout:
                await output.chunk({"line": line.decode(errors="replace").rstrip()})
            status = await process.wait()
            if status:
                await output.interrupt(f"nextest exited with status {status}")
        finally:
            if process.returncode is None:
                process.kill()
                await process.wait()


async def main() -> None:
    async with await EmergentHandler.connect("runner") as handler:
        async with await handler.subscribe(["tests.requested"]) as requests:
            async for request in requests:
                await run_tests(handler, request)


if __name__ == "__main__":
    asyncio.run(main())
