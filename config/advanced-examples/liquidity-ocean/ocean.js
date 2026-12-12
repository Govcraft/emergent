import { oceanSurface } from "./surface.js";
import { replayPlayer } from "./player.js";
const el = (id) => document.getElementById(id);
const sea = oceanSurface(el("sea"), el("spray"));
const venues = ["coinbase", "kraken"], names = { coinbase: "Coinbase", kraken: "Kraken" };
const chosen = new Set(venues), books = new Map(), streams = new Map();
const comma = new Intl.NumberFormat("en-US");
const cash = new Intl.NumberFormat("en-US", { style: "currency", currency: "USD", maximumFractionDigits: 2 });
const sol = new Intl.NumberFormat("en-US", { style: "currency", currency: "USD", minimumFractionDigits: 3 });
const compact = new Intl.NumberFormat("en-US", {
  style: "currency",
  currency: "USD",
  notation: "compact",
  maximumFractionDigits: 2,
});
let asset = "BTC",
  paused = 0,
  connected = false,
  frames = 0,
  history = [],
  latestTrade,
  lastUI = -Infinity,
  pointer,
  tapeMotion;
const stats = [];
let fresh = false;
const player = replayPlayer(() => asset, chosen, compact, cash, names);
const feed = new EventSource("http://127.0.0.1:8841/events");
feed.onopen = () => connected = true;
feed.onerror = () => {
  connected = false;
  player.disconnected();
  books.clear();
  streams.clear();
};
function discard(id) {
  const v = streams.get(id);
  if (v && books.get(v)?.id === id) books.delete(v);
  streams.delete(id);
}
feed.onmessage = ({ data }) => {
  const { type, stream, payload } = JSON.parse(data);
  if (type === "ocean.replay" || (!type && stream && player.pending(stream.id))) {
    return player.receive(stream, payload);
  }
  if (!stream) return;
  if (stream.kind !== "chunk") {
    if (stream.kind !== "start") discard(stream.id);
    return;
  }
  const { venue, markets } = payload;
  if (!venues.includes(venue)) return;
  const now = performance.now();
  const previous = books.get(venue);
  if (previous?.id !== stream.id || previous.index + 1 !== stream.index) {
    books.set(venue, { id: stream.id, markets: {} });
  }
  const book = books.get(venue);
  book.index = stream.index;
  book.time = now;
  streams.set(stream.id, venue);
  let updates = 0;
  for (const m of markets) {
    book.markets[m.asset] = m;
    if (asset === m.asset && chosen.has(venue)) fresh = true;
    updates += m.updates;
    if (!paused && asset === m.asset && chosen.has(venue)) {
      for (const trade of m.trades) {
        latestTrade = { ...trade, venue };
        sea.pulse(trade, now);
      }
    }
  }
  frames += payload.frames;
  stats.push({ now, updates });
  while (stats.length && now - stats[0].now > 1000) stats.shift();
};
function recent(v, now) {
  const b = books.get(v);
  return b && now - b.time < 3500 ? b.markets[asset] : null;
}
function midpoint(book) {
  return (book.ask + book.bid) / 2;
}
// Admit the freshest trade as the preceding one clears the left edge.
// Under load this samples the tape. The ring overlay still sees each execution.
function paintTape() {
  if (!latestTrade || tapeMotion?.playState === "running") return;
  const t = latestTrade;
  latestTrade = null;
  const tape = el("trades"), node = document.createElement("span");
  node.className = "fill";
  const size = document.createElement("span"), venue = document.createElement("em");
  size.className = t.buy ? "bid" : "ask";
  size.textContent = (t.buy ? "↗ " : "↘ ") + (t.usd < 1 ? "<$1" : compact.format(t.usd));
  venue.textContent = names[t.venue];
  node.append(size, venue);
  tape.prepend(node);
  if (tape.children.length > 20) tape.lastChild.remove();
  const width = node.getBoundingClientRect().width;
  tapeMotion = tape.animate([{ transform: "translateX(-" + width + "px)" }, { transform: "translateX(0)" }], {
    duration: width * 6,
    easing: "linear",
  });
}
function clear() {
  sea.clear();
  history = [];
  latestTrade = null;
  tapeMotion?.cancel();
  el("trades").replaceChildren();
  pointer = null;
  el("probe").hidden = el("tip").hidden = true;
  el("price").textContent = el("bids").textContent = el("asks").textContent = "···";
  el("drift").textContent = "";
  el("share").style.width = "50%";
  lastUI = -Infinity;
  fresh = true;
}
function update(now) {
  const book = {};
  for (const v of venues) {
    const m = recent(v, now), btn = el(v);
    btn.classList.toggle("active", !!m);
    btn.querySelector("span").textContent = m ? cash.format(midpoint(m)) : "Waiting";
    if (m && chosen.has(v)) book[v] = m;
  }
  const all = Object.values(book);
  const live = all.length === chosen.size;
  el("state").textContent = !connected ? "Reconnecting" : live ? "Live" : all.length ? "Partial" : "Waiting";
  el("state").className = live ? "live" : "";
  el("waiting").hidden = !!all.length;
  el("waiting").textContent = connected ? "Waiting for fresh depth…" : "Connecting to Emergent…";
  el("time").textContent = new Date().toISOString().slice(11, 19) + " UTC";
  const current = stats.filter((s) => now - s.now <= 1000);
  el("rate").textContent = comma.format(current.reduce((sum, s) => sum + s.updates, 0));
  el("batch").textContent = current.length;
  el("count").textContent = comma.format(frames);
  if (!all.length) {
    if (history.length) clear();
    return;
  }
  const mid = all.reduce((n, m) => n + midpoint(m), 0) / all.length;
  const total = (side) => all.reduce((sum, m) => sum + m[side].reduce((a, b) => a + b, 0), 0);
  const bids = total("bids"), asks = total("asks");
  el("bids").textContent = compact.format(bids);
  el("asks").textContent = compact.format(asks);
  el("share").style.width = (100 * bids / Math.max(1, bids + asks)) + "%";
  el("price").textContent = cash.format(mid);
  const radius = all[0].bps * all[0].bids.length;
  el("range").textContent = "±" + cash.format(mid * radius / 10000);
  el("distance").textContent = (all.length > 1 ? "Approx. price" : "Price") + " per " + asset;
  history.push({ now, mid });
  while (history[0].now < now - 12000) history.shift();
  const delta = mid - history[0].mid;
  el("drift").textContent = (delta > 0 ? "+" : "") + cash.format(delta);
  el("drift").className = delta >= 0 ? "bid" : "ask";
  sea.record(book);
  fresh = false;
}
function draw(now) {
  if (!paused) {
    if (now - lastUI >= 220) {
      lastUI = now;
      update(now);
    } else if (fresh) {
      const book = {};
      for (const v of chosen) {
        const m = recent(v, now);
        if (m) book[v] = m;
      }
      if (Object.keys(book).length) sea.record(book);
      fresh = false;
    }
    paintTape();
    sea.paint(now);
  }
  if (pointer) {
    const { x, y } = pointer, item = sea.inspect(x, y), tip = el("tip");
    const probe = el("probe");
    probe.hidden = tip.hidden = !item;
    if (item) {
      const { i, side, book, t, px, py, base } = item;
      probe.style.transform = "translate(" + px + "px," + py + "px)";
      probe.style.height = Math.max(0, base - py) + "px";
      const lines = [
        (side ? "Sell orders" : "Buy orders") + " · " + (((paused || now) - t) / 1000).toFixed(1) + " s ago",
        ...Object.entries(book).map(([v, m]) => {
          const mid = midpoint(m), width = mid * m.bps / 10000;
          const low = mid + (side ? i : -i - 1) * width;
          const fmt = asset === "SOL" ? sol : cash;
          const dollars = m[side ? "asks" : "bids"][i];
          return names[v] + "  " + cash.format(dollars) + "\n" + fmt.format(low) + " – " +
            fmt.format(low + width);
        }),
      ];
      tip.textContent = lines.join("\n");
      tip.style.left = Math.max(4, Math.min(x + 12, el("sea").clientWidth - tip.offsetWidth - 4)) + "px";
      tip.style.top = Math.max(4, y - tip.offsetHeight - 8) + "px";
    }
  }
  requestAnimationFrame(draw);
}
requestAnimationFrame(draw);
function select(btn, yes) {
  btn.setAttribute("aria-pressed", yes);
}
for (const btn of document.querySelectorAll("nav button")) {
  btn.onclick = () => {
    if (paused) toggle();
    asset = btn.textContent;
    for (const b of btn.parentNode.children) select(b, b === btn);
    el("pair").textContent = asset + " / USD";
    clear();
    player.select();
  };
}
for (const v of venues) {
  el(v).onclick = () => {
    if (paused) toggle();
    if (chosen.has(v)) {
      if (chosen.size === 1) return;
      chosen.delete(v);
    } else chosen.add(v);
    select(el(v), chosen.has(v));
    clear();
    player.select();
  };
}
document.addEventListener("pointerdown", (e) => {
  if (e.target !== el("spray")) {
    pointer = null;
    el("probe").hidden = el("tip").hidden = true;
  }
});
function toggle() {
  paused = paused ? 0 : performance.now();
  el("pause").querySelector("path").setAttribute("d", paused ? "M7 5L18 12L7 19Z" : "M8 5v14M16 5v14");
  el("pause").title = el("pause").ariaLabel = paused ? "Resume live" : "Pause display";
  if (!paused) clear();
  else {
    tapeMotion?.pause();
    el("state").textContent = "Paused";
    el("state").className = "";
  }
}
el("pause").onclick = toggle;
el("guide").onclick = () => el("help").showModal();
el("expand").onclick = () =>
  document.fullscreenElement ? document.exitFullscreen() : document.documentElement.requestFullscreen();
el("spray").onpointermove = el("spray").onpointerdown = (e) => pointer = { x: e.offsetX, y: e.offsetY };
el("spray").onpointerleave = (e) => {
  if (e.pointerType === "touch") return;
  pointer = null;
  el("probe").hidden = el("tip").hidden = true;
};
