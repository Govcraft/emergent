import { assertAlmostEquals, assertEquals } from "@std/assert";
import { easeHeight } from "./surface.js";

Deno.test("large changes in either direction stay within the per-frame speed limit", () => {
  assertAlmostEquals(easeHeight(0, 1, 16), 0.0152);
  assertAlmostEquals(easeHeight(1, 0, 16), 0.9848);
  assertEquals(easeHeight(1, 3, 16), 1);
  assertEquals(easeHeight(0, 1, 0), 0);
});

Deno.test("small changes follow the same curve at different refresh rates", () => {
  function afterOneSecond(hz) {
    let h = 0;
    for (let i = 0; i < hz; i++) h = easeHeight(h, 0.1, 1000 / hz);
    return h;
  }
  assertAlmostEquals(afterOneSecond(30), afterOneSecond(120));
  assertAlmostEquals(afterOneSecond(60), 0.1 * (1 - Math.exp(-1000 / 240)));
});
