"""Optional browser regression test. No network, station or engine required."""

import gzip
import json
import shutil
import unittest
from pathlib import Path

from playwright.sync_api import sync_playwright

HERE = Path(__file__).parent


class PlaybackTests(unittest.TestCase):
    def test_bursts_drain_in_order_and_wait_for_real_rays(self):
        with gzip.open(HERE / "krtx.json.gz") as recording:
            first, second = json.load(recording)[:2]

        with sync_playwright() as playwright:
            browser = playwright.chromium.launch(
                executable_path=shutil.which("chromium")
            )
            page = browser.new_page()
            errors = []
            page.on("pageerror", lambda error: errors.append(str(error)))
            page.add_init_script(
                "window.EventSource = class {constructor(){window.feed=this}}"
            )
            page.goto((HERE / "index.html").resolve().as_uri())
            page.evaluate("feed.onopen()")
            # A part spanning UTC midnight still has a 40 ms gap between rays.
            self.assertEqual(
                page.evaluate("rayInterval([[0,0,0,0,0,86399980],[0,0,0,0,0,20]])"), 40
            )
            self.assertEqual(
                page.evaluate("[2000, 9000, 15000, 22500].map(playbackSpeed)"),
                [0.5, 1, 1, 2],
            )

            def send(index, kind, data=None):
                payload = {
                    "stream": "sample",
                    "index": index,
                    "kind": kind,
                    "data": data,
                }
                page.evaluate(
                    "(payload) => feed.onmessage({data:JSON.stringify({payload})})",
                    payload,
                )

            send(0, "start")
            send(
                1,
                "chunk",
                {"site": "KRTX", "stamp": "20261212-003359", "recorded": True},
            )
            send(2, "chunk", first)
            page.wait_for_function("rays > 0 && rays < 120", timeout=3000)
            page.wait_for_function("rays === 120 && beam === null", timeout=3000)
            self.assertEqual(
                page.locator("#state").inner_text(), "Waiting for radar data"
            )

            send(3, "chunk", second)
            send(4, "end")
            page.wait_for_function("rays > 120 && rays < 240", timeout=3000)
            self.assertEqual(page.locator("#chunks").inner_text(), "3")
            self.assertEqual(page.locator("#phase").inner_text(), "Receiving")
            page.wait_for_function("finished", timeout=3000)
            self.assertEqual(page.locator("#rays").inner_text(), "240")
            self.assertEqual(page.locator("#state").inner_text(), "Complete")
            self.assertEqual(errors, [])
            browser.close()


if __name__ == "__main__":
    unittest.main()
