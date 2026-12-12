/** Reduce two venues' public spot feeds to dollar depth by distance from midpoint. */
export type Venue = "coinbase" | "kraken";
type Side = "bid" | "ask";
type Level = { price: number; qty: number };
type Trade = { price: number; usd: number; buy: boolean };
export type Frame = {
  type?: string;
  channel?: string;
  product_id?: string;
  side?: string;
  price?: string;
  size?: string;
  asks?: string[][];
  bids?: string[][];
  changes?: string[][];
  success?: boolean;
  error?: string;
  message?: string;
  data?: {
    price?: number;
    qty?: number;
    symbol: string;
    side?: string;
    bids?: Level[];
    asks?: Level[];
  }[];
};
export const bins = 48;
const step: Record<string, number> = { BTC: 0.25, ETH: 0.5, SOL: 1 };

// Exact prices let a detector distinguish a withdrawn level from a moving band.
const floor = 50_000;
export type LevelQuote = [Side, number, number];
class Book {
  private reductions = new Map<string, LevelQuote>();
  bid = new Map<number, number>();
  ask = new Map<number, number>();
  ready = false;
  constructor(readonly asset: string) {}
  snapshot() {
    this.bid.clear();
    this.ask.clear();
    this.reductions.clear();
    this.ready = true;
  }
  set(side: Side, price: number, qty: number) {
    if (!(price > 0) || !(qty >= 0) || !Number.isFinite(price * qty)) {
      throw new Error("Invalid book level");
    }
    const key = side + price;
    if ((this[side].get(price) ?? 0) * price >= floor || this.reductions.has(key)) {
      if (price * qty < floor) this.reductions.set(key, [side, price, Math.round(qty * price)]);
      else this.reductions.delete(key);
    }
    if (qty === 0) this[side].delete(price);
    else this[side].set(price, qty);
  }
  // Kraken removes levels that slide beyond the subscribed depth without sending deletions.
  trim(side: Side) {
    const levels = this[side];
    if (levels.size <= 500) return;
    const prices = [...levels.keys()].sort(
      side === "bid" ? (a, b) => b - a : (a, b) => a - b,
    );
    for (const price of prices.slice(500)) levels.delete(price);
  }
  view() {
    let bid = 0, ask = Infinity;
    for (const p of this.bid.keys()) if (p > bid) bid = p;
    for (const p of this.ask.keys()) if (p < ask) ask = p;
    if (!bid || !Number.isFinite(ask) || bid >= ask) {
      throw new Error("Missing or crossed market");
    }
    const mid = (bid + ask) / 2;
    const bps = step[this.asset];
    const width = mid * bps / 10000;
    // Include a final explicit update below the floor. Falling outside the
    // displayed range or being trimmed by Kraken must never imply a removal.
    const levels: LevelQuote[] = [...this.reductions.values()].filter(([, p]) =>
      Math.abs(p - mid) < bins * width
    );
    this.reductions.clear();
    const depth = (side: Side) => {
      const amounts = Array<number>(bins).fill(0);
      for (const [price, qty] of this[side]) {
        const i = Math.floor(Math.abs(price - mid) / width);
        if (i >= bins) continue;
        amounts[i] += qty * price;
        if (qty * price >= floor) levels.push([side, price, Math.round(qty * price)]);
      }
      return amounts.map(Math.round);
    };
    return {
      asset: this.asset,
      bid,
      ask,
      bps,
      bids: depth("bid"),
      asks: depth("ask"),
      levels,
    };
  }
}

export class Market {
  books = new Map<string, Book>();
  constructor(readonly venue: Venue) {}
  update(frames: Frame[]) {
    const changed = new Map<Book, { updates: number; trades: Trade[] }>();
    const get = (product: string) => {
      const asset = product.split(/[-/]/)[0];
      if (!Object.hasOwn(step, asset)) throw new Error("Unknown product");
      if (!this.books.has(asset)) this.books.set(asset, new Book(asset));
      const book = this.books.get(asset)!;
      if (!changed.has(book)) changed.set(book, { updates: 0, trades: [] });
      return book;
    };
    const trade = (book: Book, price: number, size: number, buy: boolean) => {
      if (
        book.ready && price > 0 && size > 0 && Number.isFinite(price * size)
      ) {
        changed.get(book)!.trades.push({
          price,
          usd: Math.round(price * size),
          buy,
        });
      }
    };
    for (const f of frames) {
      if (f.type === "error" || f.success === false) {
        throw new Error(f.message ?? f.error ?? "Subscription rejected");
      }
      if (this.venue === "coinbase") {
        if (
          !f.product_id ||
          !["snapshot", "l2update", "match"].includes(f.type ?? "")
        ) continue;
        const book = get(f.product_id);
        if (f.type === "snapshot") {
          book.snapshot();
          for (const [p, q] of f.bids!) book.set("bid", +p, +q);
          for (const [p, q] of f.asks!) book.set("ask", +p, +q);
        } else if (f.type === "l2update") {
          if (!book.ready) throw new Error("Missing Coinbase snapshot");
          for (const [side, p, q] of f.changes!) {
            book.set(side === "buy" ? "bid" : "ask", +p, +q);
            changed.get(book)!.updates++;
          }
        } else {
          // Coinbase reports the maker side. Show aggressor side on both venues.
          trade(book, Number(f.price), Number(f.size), f.side === "sell");
        }
      } else if (f.channel === "book" || f.channel === "trade") {
        for (const row of f.data ?? []) {
          const book = get(row.symbol);
          if (f.channel === "trade") {
            if (f.type === "update") {
              trade(book, Number(row.price), Number(row.qty), row.side === "buy");
            }
            continue;
          }
          if (f.type === "snapshot") {
            book.snapshot();
          }
          if (!book.ready) throw new Error("Missing Kraken snapshot");
          for (const side of ["bid", "ask"] as const) {
            for (
              const { price, qty } of row[side === "bid" ? "bids" : "asks"] ??
                []
            ) {
              book.set(side, price, qty);
              if (f.type === "update") changed.get(book)!.updates++;
            }
            book.trim(side);
          }
        }
      }
    }
    const markets = [];
    for (const [book, activity] of changed) {
      if (book.ready) markets.push({ ...book.view(), ...activity });
    }
    return { venue: this.venue, frames: frames.length, markets };
  }
}
