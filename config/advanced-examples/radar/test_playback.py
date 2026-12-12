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
                """window.EventSource = class {constructor(){window.feed=this}};
                   window.requestAnimationFrame = (fn) => {window.tick=fn;return 1};"""
            )
            page.goto((HERE / "index.html").resolve().as_uri())
            page.evaluate("feed.onopen()")

            def advance(ms):
                return page.evaluate("(ms) => {tick(lastTick + ms); return beam}", ms)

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
            start = advance(0)
            self.assertAlmostEqual(advance(500), start + 30)
            self.assertTrue(0 < page.evaluate("rays") < 120)
            self.assertAlmostEqual(advance(600), start + 66)
            self.assertEqual(page.evaluate("rays"), 120)
            self.assertEqual(
                page.locator("#state").inner_text(), "Waiting for radar data"
            )
            # An empty queue changes neither angular speed nor measurements.
            self.assertAlmostEqual(advance(1000), start + 126)
            self.assertEqual(page.evaluate("rays"), 120)
            send(3, "chunk", second)
            send(4, "end")
            # The next sector was already passed. Wait for the next crossing.
            self.assertAlmostEqual(advance(3900), start)
            self.assertEqual(page.evaluate("rays"), 120)
            self.assertAlmostEqual(advance(1500), start + 90)
            self.assertTrue(120 < page.evaluate("rays") < 240)
            self.assertEqual(page.locator("#chunks").inner_text(), "3")
            self.assertEqual(page.locator("#phase").inner_text(), "Receiving")
            self.assertIsNone(advance(600))
            self.assertEqual(page.locator("#rays").inner_text(), "240")
            self.assertEqual(page.locator("#state").inner_text(), "Complete")
            self.assertEqual(errors, [])
            browser.close()


if __name__ == "__main__":
    unittest.main()
