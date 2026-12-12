"""Optional browser regression test. No network, station or engine required."""

import base64
import gzip
import json
import shutil
import unittest
from pathlib import Path

from playwright.sync_api import sync_playwright

HERE = Path(__file__).parent


class PlaybackTests(unittest.TestCase):
    def setUp(self):
        playwright = self.enterContext(sync_playwright())
        browser = playwright.chromium.launch(executable_path=shutil.which("chromium"))
        self.addCleanup(browser.close)
        self.page = browser.new_page()
        self.errors = []
        self.page.on("pageerror", lambda error: self.errors.append(str(error)))
        self.page.add_init_script(
            """window.EventSource = class {constructor(){window.feed=this}};
               window.requestAnimationFrame = (fn) => {window.tick=fn;return 1};"""
        )
        self.page.goto((HERE / "index.html").resolve().as_uri())
        self.page.evaluate("feed.onopen()")
        self.send(0, "start")
        self.send(
            1, "chunk", {"site": "KRTX", "stamp": "20261212-003359", "recorded": True}
        )

    def tearDown(self):
        self.assertEqual(self.errors, [])

    def advance(self, ms):
        return self.page.evaluate("(ms) => {tick(lastTick + ms); return beam}", ms)

    def send(self, index, kind, data=None):
        payload = {"stream": "sample", "index": index, "kind": kind, "data": data}
        self.page.evaluate(
            "(payload) => feed.onmessage({data:JSON.stringify({payload})})", payload
        )

    def test_fade_follows_each_ray_across_north_and_sweep_changes(self):
        # The same echo on opposite sides of north, drawn 1.5 seconds apart.
        codes = base64.b64encode(bytes([61]) * 160).decode()
        west = [315, 1, 1, 0.5, codes]
        east = [45, 1, 2, 1.0, codes]
        self.send(2, "chunk", {"part": 2, "rays": [west, east]})

        def pixel(x):
            return self.page.evaluate(
                "(x) => Array.from(g.getImageData(x,325,1,1).data).slice(0,3)", x
            )

        self.advance(0)
        fresh = [232, 221, 85]
        dim = [142, 142, 67]
        self.assertEqual(pixel(325), fresh)
        self.advance(1500)
        self.assertEqual(pixel(325), [210, 201, 80])
        self.assertEqual(pixel(575), fresh)
        self.advance(1500)
        self.assertEqual(pixel(325), [187, 182, 76])
        self.advance(3000)
        self.assertEqual(pixel(325), dim)
        self.assertNotEqual(pixel(575), dim)
        self.advance(1500)
        self.assertEqual(pixel(325), dim)
        self.assertEqual(pixel(575), dim)
        self.assertEqual(self.page.evaluate("rays"), 2)
        self.page.evaluate('el("sweeps").firstChild.click()')
        self.assertEqual(pixel(325), fresh)
        self.page.evaluate('el("follow").click()')
        self.assertEqual(pixel(325), dim)
        self.send(3, "chunk", {"part": 3, "rays": [[315, 1, 2, 1.0, codes]]})
        self.advance(4500)
        self.assertEqual(pixel(325), fresh)
        self.assertEqual(pixel(575), dim)

    def test_bursts_drain_in_order_and_wait_for_real_rays(self):
        with gzip.open(HERE / "krtx.json.gz") as recording:
            first, second = json.load(recording)[:2]
        self.send(2, "chunk", first)
        start = self.advance(0)
        self.assertAlmostEqual(self.advance(500), start + 30)
        self.assertTrue(0 < self.page.evaluate("rays") < 120)
        self.assertAlmostEqual(self.advance(600), start + 66)
        self.assertEqual(self.page.evaluate("rays"), 120)
        self.assertEqual(
            self.page.locator("#state").inner_text(), "Waiting for radar data"
        )
        # An empty queue changes neither angular speed nor measurements.
        self.assertAlmostEqual(self.advance(1000), start + 126)
        self.assertEqual(self.page.evaluate("rays"), 120)
        self.send(3, "chunk", second)
        self.send(4, "end")
        # The next sector was already passed. Wait for the next crossing.
        self.assertAlmostEqual(self.advance(3900), start)
        self.assertEqual(self.page.evaluate("rays"), 120)
        self.assertAlmostEqual(self.advance(1500), start + 90)
        self.assertTrue(120 < self.page.evaluate("rays") < 240)
        self.assertEqual(self.page.locator("#chunks").inner_text(), "3")
        self.assertEqual(self.page.locator("#phase").inner_text(), "Receiving")
        self.assertIsNone(self.advance(600))
        self.assertEqual(self.page.locator("#rays").inner_text(), "240")
        self.assertEqual(self.page.locator("#state").inner_text(), "Complete")


if __name__ == "__main__":
    unittest.main()
