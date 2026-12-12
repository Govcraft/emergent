import { flow } from "./flow.js";
const el = (id) => document.getElementById(id);
const lanes = [...document.querySelectorAll(".lanes button")];
const sky = flow(el("flow"), lanes);
let selected = -1, paused = false, hold = false, hidden = false;
let actions = 0, chunks = 0, last = 0, connected = false, painted = 0, since = 0;
const rates = [], stories = new Map(), outcomes = new Map();
const fmt = new Intl.NumberFormat("en-US");
const slots = Array.from({ length: 3 }, () => {
  const card = el("tile").content.firstElementChild.cloneNode(true);
  el("stories").append(card);
  card.querySelector("a").textContent = "Watching for a burst";
  card.querySelector(".excerpt").textContent = "Looking for a post that doubled its audience in ten seconds.";
  for (const n of card.querySelectorAll("strong")) n.textContent = "·";
  return { card };
});
function collect({ type, payload, timestamp }) {
  if (type === "sky.checked") {
    outcomes.set(payload.id, { ...payload, timestamp });
    if (outcomes.size > 160) outcomes.delete(outcomes.keys().next().value);
  } else if (type === "sky.story" || type === "sky.partial") {
    const parts = payload.join.results;
    const counts = parts.find((p) => p.part === "counts");
    if (!counts) return;
    const post = parts.find((p) => p.part === "preview")?.post;
    if (!stories.has(counts.id)) stories.set(counts.id, { ...counts, post, timestamp });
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
function updateCards() {
  const now = Date.now();
  const candidates = [...stories.values()].sort((a, b) => b.at - a.at);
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
  for (const { card, hit } of slots) {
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
const feed = new EventSource("http://127.0.0.1:8861/events");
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
  const { post, reply, repost, like } = evt.payload;
  const counts = [post, reply, repost, like];
  last = performance.now();
  actions += post + reply + repost + like;
  chunks++;
  rates.push({ counts, at: last });
  while (rates.length && last - rates[0].at > 5000) rates.shift();
  if (!paused && !document.hidden) sky.add(counts, last);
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
  updateCards();
}
function frame(now) {
  if (!paused) sky.draw(now);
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
  for (const s of slots) if (s.hit) label(s);
};
el("hold").onclick = () => {
  hold = !hold;
  el("hold").textContent = hold ? "Resume" : "Hold posts";
  el("hold").setAttribute("aria-pressed", hold);
};
el("pause").onclick = () => {
  paused = !paused;
  if (!paused) sky.clear();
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
