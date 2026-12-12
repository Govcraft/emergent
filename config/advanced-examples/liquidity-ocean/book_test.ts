import { assertEquals, assertThrows } from "@std/assert";
import { Market } from "./book.ts";

const snapshot = {
  type: "snapshot",
  product_id: "BTC-USD",
  bids: [["9999.9", "2"], ["9999.5", "3"], ["9800", "99"]],
  asks: [["10000.1", "4"]],
};
Deno.test("project only the visible bands and replace quantities instead of adding them", () => {
  const book = new Market("coinbase");
  const first = book.update([snapshot]).markets[0];
  assertEquals(first.bids.slice(0, 3), [20000, 0, 29999]);
  assertEquals(first.bids.reduce((a, b) => a + b), 49999);
  const second = book.update([{
    type: "l2update",
    product_id: "BTC-USD",
    changes: [["buy", "9999.9", "1"], ["buy", "9999.5", "0"]],
  }]).markets[0];
  assertEquals(second.bids.slice(0, 3), [10000, 0, 0]);
  assertEquals(second.updates, 2);
  assertEquals(second.asks[0], 40000);
  assertEquals(first.bids[0], 20000);
});
Deno.test("skip historical prints and report the taker side consistently", () => {
  const book = new Market("coinbase");
  const print = { product_id: "BTC-USD", price: "10000", side: "sell", size: "0.1" };
  const chunk = book.update([snapshot, { ...print, type: "last_match" }, { ...print, type: "match" }]);
  assertEquals(chunk.frames, 3);
  assertEquals(chunk.markets[0].trades, [{ price: 10000, usd: 1000, buy: true }]);
  const kraken = new Market("kraken");
  const row = { symbol: "BTC/USD", price: 10000, qty: 0.1, side: "buy" };
  const batch = kraken.update([{ channel: "trade", type: "snapshot", data: [row] }, {
    channel: "book",
    type: "snapshot",
    data: [{ symbol: "BTC/USD", bids: [{ price: 9999.9, qty: 2 }], asks: [{ price: 10000.1, qty: 4 }] }],
  }, { channel: "trade", type: "update", data: [row] }]);
  assertEquals(batch.markets[0].trades, chunk.markets[0].trades);
  assertEquals(batch.markets[0].bids[0], 20000);
});
Deno.test("Kraken book drops off-screen levels at the subscribed depth", () => {
  const book = new Market("kraken"), symbol = "SOL/USD";
  book.update([{
    channel: "book",
    type: "snapshot",
    data: [{
      symbol,
      bids: Array.from({ length: 500 }, (_, i) => ({ price: 999 - i, qty: 2 })),
      asks: [{ price: 1001, qty: 1 }],
    }],
  }]);
  book.update([{ channel: "book", type: "update", data: [{ symbol, bids: [{ price: 1000, qty: 2 }] }] }]);
  assertEquals(book.books.get("SOL")?.bid.has(500), false);
  assertEquals(book.books.get("SOL")?.bid.size, 500);
});
Deno.test("an unusable book signals resync, quiet frames contribute no changes", () => {
  const book = new Market("coinbase");
  const change = { type: "l2update", product_id: "BTC-USD", changes: [["buy", "10001", "1"]] };
  assertThrows(() => book.update([change]), Error, "Missing Coinbase snapshot");
  assertThrows(() => book.update([snapshot, change]), Error, "crossed");
  assertThrows(() => book.update([{ type: "error", message: "invalid" }]), Error, "invalid");
  assertEquals(book.update([{ type: "heartbeat" }]).markets, []);
});
