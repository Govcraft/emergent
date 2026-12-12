"""Offline checks for scan selection, recording playback and missing pieces."""

import base64
import unittest
from unittest.mock import AsyncMock, patch

from nexrad import candidates
from radar import live, replay


class RadarTests(unittest.IsolatedAsyncioTestCase):
    def test_volume_numbers_wrap_and_older_fragments_survive(self):
        self.assertEqual(candidates({997, 998, 999, 1, 2, 15}), [2, 15])

    async def test_replay_has_six_sectors_and_a_header(self):
        output = AsyncMock()
        with patch("radar.asyncio.sleep", new_callable=AsyncMock):
            await replay(output, skip=False)
        header, *parts = [call.args[0] for call in output.chunk.await_args_list]
        self.assertTrue(header["recorded"])
        self.assertEqual([part["part"] for part in parts], list(range(2, 8)))
        for part in parts:
            self.assertEqual(len(part["rays"]), 120)
            for _, _, sweep, _, codes in part["rays"]:
                self.assertEqual(sweep, 1)
                self.assertEqual(len(base64.b64decode(codes, validate=True)), 160)

    async def test_skip_preserves_upstream_part_numbers(self):
        output = AsyncMock()
        with patch("radar.asyncio.sleep", new_callable=AsyncMock):
            await replay(output, skip=True)
        parts = [call.args[0]["part"] for call in output.chunk.await_args_list[1:]]
        self.assertEqual(parts, [2, 3, 5, 6, 7])

    async def test_live_scan_does_not_jump_over_a_missing_piece(self):
        output = AsyncMock()
        objects = {3: ("later", "E")}
        with (
            patch("radar.parts", return_value=("stamp", objects)),
            patch("radar.monotonic", side_effect=[0, 0, 1, 60]),
            patch("radar.asyncio.sleep", new_callable=AsyncMock) as wait,
        ):
            await live(None, output, "KRTX", 12, "stamp", objects)
        self.assertEqual(wait.await_count, 2)
        wait.assert_awaited_with(1)
        output.chunk.assert_awaited_once()
        output.interrupt.assert_awaited_once_with("No radar part 2 after 60 seconds")


if __name__ == "__main__":
    unittest.main()
