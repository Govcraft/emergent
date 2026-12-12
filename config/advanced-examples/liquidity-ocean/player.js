import { oceanSurface } from "./surface.js";

const el = (id) => document.getElementById(id);
const start = -10000, end = 2000;
const fraction = (t) => (t - start) / (end - start);

// Replay shares the SSE connection with live depth. Never play partial clips.
export class Clips {
  pending = new Map();
  push(stream, payload) {
    if (!stream) return;
    const { kind, id, index } = stream;
    if (kind === "start") {
      this.pending.set(id, { next: 1, frames: [] });
      return;
    }
    const clip = this.pending.get(id);
    if (!clip) return;
    if (kind === "chunk" && index === clip.next && clip.frames.length < 600) {
      clip.wall = payload.wall;
      clip.frames.push(...payload.frames);
      clip.next++;
      return;
    }
    this.pending.delete(id);
    if (kind === "end" && !stream.error && index === clip.next && clip.wall) return clip;
  }
}

function plot(frames) {
  const max = Math.max(...frames.map((f) => f.value ?? 0));
  let line = "", area = "", segment = "", x = 0;
  // Unknown levels leave gaps. Each reported amount holds until the next observation.
  function finish() {
    if (!segment) return;
    line += segment;
    area += segment + "V62H" + left + "Z";
    segment = "";
  }
  let left = 0;
  for (const f of frames) {
    x = Math.max(0, fraction(f.t) * 600);
    if (segment) segment += "H" + x;
    if (f.value === null) {
      finish();
      continue;
    }
    const y = 59 - 54 * f.value / max;
    if (!segment) {
      left = x;
      segment = "M" + x + " " + y;
    } else segment += "V" + y;
  }
  finish();
  el("curve").setAttribute("d", line);
  el("area").setAttribute("d", area);
}

export function replayPlayer(asset, chosen, compact, cash, names) {
  const panel = el("replay"), seek = el("seek"), pin = el("pin");
  const clips = new Clips(), latest = new Map();
  let surface, clip, position, prev, next, raf, playing, expiry;
  let speed = .5, auto = true;
  function play(on) {
    playing = on;
    el("play").textContent = on ? "Ⅱ" : "▶";
    el("play").ariaLabel = on ? "Pause replay" : "Play replay";
    prev = performance.now();
    cancelAnimationFrame(raf);
    if (on) raf = requestAnimationFrame(tick);
  }
  function close() {
    play(false);
    clip = undefined;
    panel.hidden = true;
    document.body.classList.remove("split");
    clearTimeout(expiry);
  }
  function tick(now) {
    const t = Math.min(end, position + Math.max(0, now - prev) * speed);
    prev = now;
    render(t);
    if (t < end) raf = requestAnimationFrame(tick);
    else {
      play(false);
      expiry = setTimeout(close, 4000);
    }
  }
  function render(t) {
    const { wall, frames } = clip;
    if (t < position || position === undefined) {
      surface.clear();
      next = 0;
      position = start;
    }
    // Rebuild the smoothed mesh in short steps on a seek. Only draw once.
    do {
      position = Math.min(t, position + 32);
      while (next < frames.length && frames[next].t <= position) {
        const frame = frames[next++];
        surface.record({ [wall.venue]: frame });
        for (const trade of frame.trades) surface.pulse(trade, frame.t - start);
      }
      surface.advance(position - start);
    } while (position < t);
    surface.paint(t - start, false);
    const frame = frames[next - 1];
    movePin();
    el("amount").textContent = frame.value === null
      ? (pin.hidden ? "Outside view" : "Below $50K")
      : compact.format(frame.value);
    panel.classList.toggle("impact", t >= 0 && t < 600);
    el("clock").textContent = (Math.abs(t) / 1000).toFixed(2) + " s" +
      (t < 0 ? " before drop" : " after drop");
    seek.value = t / 1000;
    el("cursor").style.left = (fraction(t) * 100) + "%";
  }
  function movePin() {
    if (!clip) return;
    const { wall } = clip;
    const point = surface.point(wall.side, wall.price);
    pin.hidden = !point;
    if (point) pin.style.transform = "translate(" + point.x + "px," + point.y + "px)";
  }
  new ResizeObserver(() => requestAnimationFrame(movePin)).observe(el("scene"));
  function startClip(candidate) {
    clearTimeout(expiry);
    clip = candidate;
    const { wall, frames } = clip;
    panel.hidden = false;
    document.body.classList.add("split");
    surface ??= oceanSurface(el("past"), el("effects"), true);
    el("stamp").textContent = new Date(wall.at).toISOString().slice(11, 19) + " UTC";
    const side = wall.side === "bid" ? "Buy" : "Sell";
    const dollars = (n) => "$" + n.toLocaleString("en-US");
    const price = cash.format(wall.price);
    el("headline").textContent = side + " orders fell by " + dollars(wall.before - wall.after);
    el("origin").textContent = "At " + price + " per " + wall.asset + " on " + names[wall.venue] + ", " +
      side.toLowerCase() + " orders went from " + dollars(wall.before) + " to " + dollars(wall.after) + ".";
    el("level").textContent = side + " orders at " + price;
    plot(frames);
    position = undefined;
    render(start);
    play(true);
  }
  function remember(candidate) {
    const { asset: pair, venue, at } = candidate.wall;
    const key = venue + pair;
    if (latest.get(key)?.wall.at >= at) return;
    latest.set(key, candidate);
    if (auto && !clip && pair === asset() && chosen.has(venue)) startClip(candidate);
  }
  function select() {
    close();
    if (!auto) return;
    const options = Array.from(chosen, (v) => latest.get(v + asset())).filter(Boolean);
    if (options.length) startClip(options.sort((a, b) => b.wall.at - a.wall.at)[0]);
  }
  el("auto").onclick = () => {
    auto = !auto;
    el("auto").setAttribute("aria-pressed", auto);
    select();
  };
  el("closeClip").onclick = close;
  el("play").onclick = () => {
    clearTimeout(expiry);
    if (position === end) render(start);
    play(!playing);
  };
  el("restart").onclick = () => {
    clearTimeout(expiry);
    render(start);
    play(true);
  };
  el("speed").onclick = () => {
    speed = speed === .5 ? .25 : speed === .25 ? 1 : .5;
    el("speed").textContent = speed + "×";
  };
  seek.oninput = () => {
    clearTimeout(expiry);
    play(false);
    render(Number(seek.value) * 1000);
  };
  fetch("/latest").then((r) => r.json()).then((all) => all.forEach(remember))
    .catch(() => console.warn("Recent clips unavailable, listening for live highlights"));
  return {
    pending(id) {
      return clips.pending.has(id);
    },
    receive(stream, payload) {
      const complete = clips.push(stream, payload);
      if (complete) remember(complete);
    },
    select,
    disconnected() {
      clips.pending.clear();
    },
  };
}
