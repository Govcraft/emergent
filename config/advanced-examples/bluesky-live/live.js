import { galaxy } from "./galaxy.js";
import { flow } from "./flow.js";
const el = (id) => document.getElementById(id);
const lanes = [...document.querySelectorAll(".lanes button")];
const sky = flow(el("flow"), lanes);
let selected = -1, paused = false, hold = false, hidden = false;
let actions = 0, chunks = 0, last = 0, connected = false, painted = 0, since = 0;
const rates = [], stories = new Map(), outcomes = new Map();
const fmt = new Intl.NumberFormat("en-US");
function makeCard(container) {
  const card = el("tile").content.firstElementChild.cloneNode(true);
  el(container).append(card);
  card.querySelector("a").textContent = "Watching for a burst";
  card.querySelector(".excerpt").textContent = "Looking for a post that doubled its audience in ten seconds.";
  for (const n of card.querySelectorAll("strong")) n.textContent = "·";
  return { card };
}
const slots = Array.from({ length: 3 }, () => makeCard("stories"));
const feature = makeCard("feature");
const title = document.createElement("p");
title.className = "audience";
title.textContent = "Distinct accounts per 10 seconds";
feature.card.querySelector(".series").before(title);
let stars = location.hash !== "#flow", automatic = true, changed = 0, firstLive = Infinity;
const universe = galaxy(el("cosmos"), (hit) => {
  changeAuto(false);
  view(true);
  show(hit);
});
function show(hit) {
  if (!hit || !hit.star) return;
  changed = Date.now();
  feature.hit = hit;
  hit.viewed = true;
  label(feature);
  el("focusState").textContent = "Breakout";
  el("stamp").textContent = new Date(hit.at).toISOString().slice(11, 19) + " UTC";
  universe.select(hit, changed);
  feature.card.animate([{ opacity: .1, transform: "translateY(5px)" }, { opacity: 1, transform: "none" }], {
    duration: 520,
  });
}
function choose(candidates, manual = false) {
  const now = Date.now();
  const recent = candidates.filter((c) => c.star && universe.details(c.star) && now - c.at < 60000);
  const options = recent.filter((c) => c.id !== feature.hit?.id && !c.viewed);
  const fresh = options.filter((c) => now - c.at < 16000);
  const pool = manual ? options : (feature.hit ? fresh : options);
  const readable = pool.find((c) => c.post?.text && universe.details(c.star)?.topic) ??
    pool.find((c) => c.post?.text);
  if (manual && !pool.length) {
    const i = recent.findIndex((c) => c.id === feature.hit?.id);
    show(recent[(i + 1) % recent.length]);
  } else show(readable ?? pool[0]);
}
function changeAuto(on) {
  automatic = on;
  el("auto").setAttribute("aria-pressed", on);
  el("auto").textContent = on ? "Auto focus" : "Pinned";
}
function sorted() {
  return [...stories.values()].sort((a, b) => b.at - a.at);
}
let overview = false;
function view(active, map = false) {
  overview = map;
  document.body.classList.toggle("map", map);
  universe.overview(map);
  el("showMap").setAttribute("aria-pressed", map);
  stars = active;
  document.body.classList.toggle("stars", active);
  el("showSky").setAttribute("aria-pressed", active && !map);
  el("showFlow").setAttribute("aria-pressed", !active);
  if (!active) sky.clear();
}
view(stars, location.hash === "#map");
el("showMap").onclick = () => view(true, true);
el("showSky").onclick = () => view(true);
el("showFlow").onclick = () => view(false);
el("next").onclick = () => {
  if (!paused) choose(sorted(), true);
};
el("auto").onclick = () => changeAuto(!automatic);
el("hide").onclick = () => el("privacy").click();
async function restore() {
  try {
    const response = await fetch("/sky");
    if (response.ok) {
      const { activity, maps } = await response.json();
      for (const [at, lights] of activity) if (at < firstLive) universe.add(lights, at);
      for (const map of maps) universe.layout(map);
    }
  } catch { /* New posts and reactions will populate the view. */ }
}
restore();
const snapshots = new Map();
function rememberTotals(id, totals) {
  const previous = snapshots.get(id);
  if (!totals || previous?.asOf > totals.asOf) return;
  if (previous?.asOf === totals.asOf && (previous.revision ?? 0) >= (totals.revision ?? 0)) return;
  snapshots.delete(id);
  snapshots.set(id, totals);
  if (snapshots.size > 160) snapshots.delete(snapshots.keys().next().value);
}
function collect({ type, payload, timestamp }) {
  if (type === "sky.map") return universe.layout(payload);
  if (type === "sky.totals" || type === "sky.tally") {
    // API snapshots and older entries from /recent contain a single estimate.
    for (const { id, totals } of payload.updates ?? [payload]) rememberTotals(id, totals);
    return;
  }
  if (type === "sky.checked") {
    outcomes.set(payload.id, { ...payload, timestamp });
    if (outcomes.size > 160) outcomes.delete(outcomes.keys().next().value);
  } else if (type === "sky.story" || type === "sky.partial") {
    const parts = payload.join.results;
    const counts = parts.find((p) => p.part === "counts");
    if (!counts) return;
    const preview = parts.find((p) => p.part === "preview");
    const post = preview?.post;
    rememberTotals(counts.id, preview?.totals);
    if (!stories.has(counts.id)) {
      const hit = { ...counts, post, timestamp, ref: preview?.ref };
      stories.set(counts.id, hit);
      universe.alert(hit);
    }
  }
}
function label(slot) {
  const { card, hit } = slot;
  const link = card.querySelector("a");
  const uri = hit.uri.match(
    /^at:\/\/(did:(?:web|plc):[A-Za-z0-9._:%-]+)\/app\.bsky\.feed\.post\/([a-zA-Z0-9._~-]+)$/,
  );
  if (uri && hit.post) {
    link.href = "https://bsky.app/profile/" + encodeURIComponent(uri[1]) + "/post/" + uri[2];
  } else link.removeAttribute("href");
  link.textContent = hidden || !hit.post
    ? "Post at " + new Date(hit.at).toISOString().slice(11, 19) + " UTC"
    : "@" + hit.post.handle;
  const summary = hit.before === 0
    ? hit.during + " accounts reacted in ten seconds after a quiet ten seconds."
    : "Reactions jumped from " + hit.before + " to " + hit.during + " distinct accounts in ten seconds.";
  card.querySelector(".excerpt").textContent = (!hidden && hit.post?.text) || summary;
}
function flashCount(node) {
  node.animate([{ textShadow: "0 0 18px currentColor", color: "white" }, { textShadow: "none" }], {
    duration: 550,
  });
}
function updateCards() {
  const now = Date.now();
  const candidates = sorted();
  if (stars && !overview && !paused) {
    if (
      !feature.hit || (automatic && now - changed > 14000 && !feature.card.matches(":hover, :focus-within"))
    ) choose(candidates);
    if (feature.hit && automatic && now - changed > 28000 && !feature.card.matches(":hover, :focus-within")) {
      universe.select(null, now);
      feature.hit = undefined;
      el("focusState").textContent = "Watching for a breakout";
      el("stamp").textContent = "";
      const link = feature.card.querySelector("a");
      link.removeAttribute("href");
      link.textContent = "Across Bluesky";
      feature.card.querySelector(".badge").textContent = "";
      feature.card.querySelector(".excerpt").textContent = "Watching for a sudden rise in reactions.";
      feature.card.querySelectorAll("strong").forEach((n) => n.textContent = "·");
      feature.card.querySelectorAll("i").forEach((n) => n.style.width = "0");
    }
    el("tally").hidden = !feature.hit;
    if (feature.hit) {
      const totals = snapshots.get(feature.hit.id);
      const hit = feature.hit;
      const map = universe.details(hit.star);
      el("focusState").textContent = map ? (map.topic || "Unclassified") + " · " + map.color : "Breakout";
      if (
        hit.ref && connected && !document.hidden &&
        now - Math.max(totals?.asOf ?? hit.at, hit.requested ?? 0) > 31000
      ) {
        hit.requested = now;
        fetch("/focus", { method: "POST", headers: { "X-Breakout": hit.ref } }).catch(
          () => {/* Keep the dated snapshot. */},
        );
      }
      const recent = universe.reactions(feature.hit.star, now);
      for (const [kind, n] of Object.entries(recent)) {
        const reported = totals?.[kind];
        const totalCell = el("all-" + kind);
        const formatted = reported == null ? "–" : fmt.format(reported);
        if (totalCell.textContent !== formatted) {
          totalCell.textContent = formatted;
          if (totalCell.dataset.id === hit.id && totals?.revision) flashCount(totalCell);
        }
        if (totalCell.dataset.id !== hit.id) totalCell.dataset.id = hit.id;
        const node = el(kind);
        if (Number(node.textContent) < n) flashCount(node);
        if (node.textContent !== String(n)) node.textContent = n;
      }
      el("asOf").textContent = totals
        ? "Live estimate · Bluesky " + new Date(totals.asOf).toISOString().slice(11, 19) + " UTC"
        : "Post totals unavailable";
    }
    el("next").disabled = !candidates.some((c) =>
      c.star && universe.details(c.star) && c.id !== feature.hit?.id && now - c.at < 60000
    );
  }
  if (el("info").open) {
    const recent = candidates.filter((c) => now - c.timestamp < 60000);
    const results = [...outcomes.values()].filter((o) => now - o.timestamp < 60000);
    el("found").textContent = recent.length;
    el("measured").textContent = results.length;
    el("growing").textContent = results.filter((r) => r.verdict === "Grew").length;
    el("cooling").textContent = results.filter((r) => r.verdict === "Slowed").length;
    el("activity").textContent = fmt.format(chunks) + " chunks → " + fmt.format(actions) +
      " actions since opening";
  }
  for (const item of candidates) if (now - item.at > 90000) stories.delete(item.id);
  for (const slot of slots) {
    if (hold || slot.card.matches(":hover, :focus-within")) continue;
    if (slot.hit && now - slot.hit.at < 16000) continue;
    const available = candidates.filter((c) => c.at > (slot.hit?.at ?? 0) && !c.shown && now - c.at < 60000);
    // Prefer readable posts among near-simultaneous bursts without hiding missing previews.
    const next = available.find((c) => c.post?.text && available[0].at - c.at < 9000) ?? available[0];
    if (!next) continue;
    next.shown = true;
    slot.hit = next;
    label(slot);
    slot.card.animate([{ opacity: .35, transform: "translateY(4px)" }, { opacity: 1, transform: "none" }], {
      duration: 340,
    });
  }
  for (const { card, hit } of [...slots, feature]) {
    if (!hit) continue;
    const result = outcomes.get(hit.id);
    const wait = Math.ceil((hit.at + 10750 - now) / 1000);
    const status = card.querySelector(".badge");
    const verdict = result?.verdict ??
      (wait > 0 ? "Checking " + wait + "s" : wait > -4 ? "Checking…" : "Incomplete");
    status.className = "badge " +
      (verdict === "Grew" ? "up" : verdict === "Slowed" ? "down" : result ? "neutral" : "");
    status.textContent = ({ Grew: "↗ Grew", Slowed: "↘ Slowed" })[verdict] ?? verdict;
    const nums = [hit.before, hit.during, result?.after];
    const peak = Math.max(hit.during, result?.after ?? 0);
    card.querySelectorAll(".series div").forEach((row, i) => {
      const val = nums[i];
      row.querySelector("strong").textContent = val ?? (verdict === "Incomplete" ? "?" : "…");
      row.querySelector("i").style.width = 100 * (val ?? 0) / peak + "%";
      if (i === 2) {
        row.style.setProperty(
          "--tone",
          verdict === "Grew" ? "#5bf4ca" : verdict === "Slowed" ? "#ff92ae" : "#a6bcd7",
        );
      }
    });
  }
}
async function recent() {
  try {
    const res = await fetch("/recent");
    if (res.ok) (await res.json()).forEach(collect);
  } catch { /* New alerts arrive independently via SSE. */ }
}
const published = location.protocol === "https:";
const feed = new EventSource(published ? "/events" : "http://127.0.0.1:8861/events");
feed.onopen = () => {
  connected = true;
  rates.length = 0;
  since = performance.now();
  last = 0;
  recent();
};
feed.onerror = () => {
  connected = false;
};
feed.onmessage = ({ data }) => {
  const evt = JSON.parse(data);
  if (evt.type !== "sky.activity") {
    collect(evt);
    return;
  }
  if (evt.stream.kind !== "chunk") return;
  const { post, reply, repost, like, lights } = evt.payload;
  firstLive = Math.min(firstLive, evt.timestamp);
  if (lights) universe.add(lights, evt.timestamp);
  const counts = [post, reply, repost, like];
  last = performance.now();
  actions += post + reply + repost + like;
  chunks++;
  rates.push({ counts, at: last });
  while (rates.length && last - rates[0].at > 5000) rates.shift();
  if (!paused && !stars && !document.hidden) sky.add(counts, last);
};
function stats(now) {
  const live = connected && last > 0 && now - last < 3000;
  el("status").textContent = paused ? "Paused" : live ? "Live" : connected ? "Waiting" : "Connecting";
  el("status").className = !paused && live ? "on" : "";
  if (paused) return;
  const samples = rates.filter((s) => now - s.at < 5000);
  const elapsed = Math.max(1, Math.min(5, (now - since) / 1000));
  const perSec = lanes.map((lane, i) => {
    const n = Math.round(samples.reduce((sum, item) => sum + item.counts[i], 0) / elapsed);
    lane.querySelector("b").textContent = live ? fmt.format(n) : "·";
    return n;
  });
  el("total").textContent = live ? fmt.format(perSec.reduce((a, b) => a + b, 0)) : "···";
  el("actions").textContent = fmt.format(actions);
  el("chunks").textContent = fmt.format(chunks);
  el("utc").textContent = new Date().toISOString().slice(11, 19) + " UTC";
  el("perSecond").textContent = el("total").textContent;
  updateCards();
}
function frame(now) {
  if (!paused) {
    if (stars) universe.draw(Date.now());
    else sky.draw(now);
  }
  if (now - painted > 250) {
    stats(now);
    painted = now;
  }
  requestAnimationFrame(frame);
}
lanes.forEach((button, i) =>
  button.onclick = () => {
    selected = selected === i ? -1 : i;
    sky.focus(selected);
    lanes.forEach((b, k) => b.setAttribute("aria-pressed", k === selected));
  }
);
el("privacy").onclick = () => {
  hidden = !hidden;
  el("privacy").textContent = hidden ? "Show text" : "Hide text";
  el("privacy").setAttribute("aria-pressed", hidden);
  el("hide").setAttribute("aria-pressed", hidden);
  el("hide").ariaLabel = el("hide").title = hidden ? "Show post text" : "Hide post text";
  for (const s of [...slots, feature]) if (s.hit) label(s);
};
// Keep public excerpts hidden on the first paint of a hosted demo.
if (published) el("privacy").click();
el("hold").onclick = () => {
  hold = !hold;
  el("hold").textContent = hold ? "Resume" : "Hold posts";
  el("hold").setAttribute("aria-pressed", hold);
};
el("pause").onclick = () => {
  paused = !paused;
  if (!paused) sky.clear();
  el("next").disabled = paused;
  el("pause").querySelector("path").setAttribute("d", paused ? "M7 5L18 12L7 19Z" : "M8 5v14M16 5v14");
  el("pause").ariaLabel = el("pause").title = paused ? "Resume live" : "Pause display";
  stats(performance.now());
};
el("how").onclick = () => {
  el("info").showModal();
  updateCards();
};
el("full").onclick = () =>
  document.fullscreenElement ? document.exitFullscreen() : document.documentElement.requestFullscreen();
requestAnimationFrame(frame);
