// Post keys provide stable coordinates. Depth affects projection, never the counters.
const tau = Math.PI * 2;
const clamp = (x) => Math.min(1, Math.max(0, x));
const smooth = (x) => x * x * (3 - 2 * x);
const wrap = (x) => x - Math.round(x);
const el = (id) => document.getElementById(id);

export class Field {
  stars = new Map();
  get(key, at) {
    let star = this.stars.get(key);
    if (!star) {
      star = {
        key,
        x: parseInt(key.slice(0, 6), 16) / 16777216,
        y: parseInt(key.slice(6, 12), 16) / 16777216,
        z: parseInt(key.slice(12), 16) / 65536,
        first: at,
        last: at,
        reactions: [],
        like: 0,
        reply: 0,
        repost: 0,
        pulses: [],
        moons: [],
        flash: -Infinity,
      };
      this.stars.set(key, star);
    }
    return star;
  }
  add(lights, at) {
    for (const [kind, key] of lights) {
      const star = this.get(key, at);
      star.last = Math.max(star.last, at);
      star.first = Math.min(star.first, at);
      if (kind === "post") continue;
      star[kind]++;
      star.reactions.push({ at, kind });
      if (kind === "like") star.flash = Math.max(star.flash, at);
      if (kind === "reply") star.moons = [...star.moons.slice(-7), at];
      if (kind === "repost") star.pulses = [...star.pulses.slice(-4), at];
    }
  }
  prune(now, keep) {
    for (const [key, s] of this.stars) {
      if (s.reactions.length && s.reactions[0].at < now - 20000) {
        s.reactions = s.reactions.filter((e) => now - e.at <= 20000);
      }
      if (key !== keep && (now - s.last > 23000 || this.stars.size > 12000)) this.stars.delete(key);
    }
  }
}

function layer(w, h = w) {
  const c = document.createElement("canvas");
  c.width = w;
  c.height = h;
  return c.getContext("2d");
}
function glow(color) {
  const c = layer(128);
  const g = c.createRadialGradient(64, 64, 0, 64, 64, 64);
  for (
    const [r, col] of [
      [0, "#fff"],
      [.046, "#fffffd"],
      [.096, color],
      [.18, color + "9a"],
      [.34, color + "43"],
      [.62, color + "13"],
      [1, color + "00"],
    ]
  ) g.addColorStop(r, col);
  c.fillStyle = g;
  c.fillRect(0, 0, 128, 128);
  return c.canvas;
}
// Seeded, low-resolution gas clouds. There are no decorative stars in this background.
function dust() {
  const c = layer(660, 390), img = c.createImageData(660, 390);
  let seed = 97;
  const grid = Float32Array.from(
    { length: 65536 },
    () => ((seed = Math.imul(seed, 1664525) + 1013904223 >>> 0) / 4294967296),
  );
  const at = (x, y) => grid[(x & 255) + ((y & 255) << 8)];
  const lerp = (a, b, r) => a + (b - a) * r;
  function noise(x, y) {
    const i = Math.floor(x), j = Math.floor(y), u = smooth(x - i), v = smooth(y - j);
    return lerp(lerp(at(i, j), at(i + 1, j), u), lerp(at(i, j + 1), at(i + 1, j + 1), u), v);
  }
  for (let y = 0; y < 390; y++) {
    for (let x = 0; x < 660; x++) {
      const a = x / 660, b = y / 390;
      const strip = b - .56 + .33 * (a - .4) + .15 * Math.sin(7 * a + 2) + .32 * (noise(a * 5, b * 5) - .5);
      let cloud = 0;
      for (let s = 1; s <= 128; s *= 2) cloud += (noise(a * 6 * s, b * 4 * s) - .43) / Math.pow(s, .63);
      const fog = Math.exp(-10 * strip * strip) * Math.pow(Math.max(0, cloud + .32), 2);
      const blue = noise(a * 3 + 7, b * 4);
      const j = (y * 660 + x) * 4;
      img.data[j] = 3 + fog * (35 - 30 * blue);
      img.data[j + 1] = 6 + fog * (9 + 28 * blue);
      img.data[j + 2] = 17 + fog * 71;
      img.data[j + 3] = 255;
    }
  }
  c.putImageData(img, 0, 0);
  return c.canvas;
}

export function galaxy(canvas, onSelect) {
  const field = new Field(), c = canvas.getContext("2d");
  const nebula = dust();
  const [ice, pink, gold, violet] = ["#6cbcff", "#ff629b", "#ffad50", "#9a72ff"].map(glow);
  const reduced = matchMedia("(prefers-reduced-motion: reduce)").matches;
  const cam = { x: .5, y: .5, z: 1 };
  let w, h, area, compact, target, move, started = 0, lastPrune = 0, hover, visible = [];
  function resize() {
    const r = canvas.getBoundingClientRect();
    if (!r.width || !r.height) return;
    w = r.width;
    h = r.height;
    compact = w <= 800;
    area = compact ? h - 340 : h;
    const scale = Math.min(1.5, devicePixelRatio);
    canvas.width = w * scale;
    canvas.height = h * scale;
    c.setTransform(scale, 0, 0, scale, 0, 0);
  }
  new ResizeObserver(resize).observe(canvas);
  function select(hit, now) {
    if (target?.id === hit?.id) return;
    target = hit;
    started = now;
    const star = hit && field.get(hit.star, hit.at);
    const dx = star ? wrap(star.x - cam.x) : 0, dy = star ? wrap(star.y - cam.y) : 0;
    move = { ...cam, dx, dy, end: star ? 1.86 : 1 };
    hover = null;
  }
  function sprite(image, x, y, r, alpha) {
    c.globalAlpha = clamp(alpha);
    c.drawImage(image, x - r, y - r, 2 * r, 2 * r);
  }
  function circle(x, y, r, color, alpha) {
    c.globalAlpha = clamp(alpha);
    c.strokeStyle = color;
    c.beginPath();
    c.arc(x, y, r, 0, tau);
    c.stroke();
  }
  function nova(s, x, y, r, age, time, focus) {
    const t = age / 1000;
    const energy = focus ? .88 : .55;
    const peak = Math.exp(-Math.pow((t - .9) / .5, 2));
    const flare = r * (.98 + .045 * Math.sin(time * 2.5) + .38 * peak);
    const base = focus ? (s.z > .66 ? ice : s.z > .33 ? gold : pink) : violet;
    sprite(violet, x, y, r * 2.3, .25 * energy);
    sprite(s.z > .5 ? ice : pink, x, y, flare * 1.42, .3 * energy);
    sprite(base, x, y, flare * .82, energy);
    const drift = s.z * tau + time * .024;
    c.save();
    c.translate(x, y);
    c.rotate(drift);
    // Thin filament bursts, with a soft core and expanding wave fronts.
    for (let i = 0; i < (focus ? 115 : 28); i++) {
      const angle = i * 2.39996, dist = .28 + .72 * Math.sin(i * 144 + s.z) ** 8;
      const length = flare * dist * (1 + .11 * Math.sin(i + time));
      c.lineWidth = i % 5 ? .8 : 1.45;
      c.strokeStyle = i % 4 ? "#ff996c" : "#ffd29f";
      c.globalAlpha = (.04 + .16 * dist + .2 * peak) * energy;
      c.beginPath();
      c.moveTo(.12 * flare * Math.cos(angle), .12 * flare * Math.sin(angle));
      c.lineTo(Math.cos(angle) * length, Math.sin(angle) * length);
      c.stroke();
    }
    if (focus) {
      for (let i = 0; i < 340; i++) {
        const a = i * 2.39996;
        const u = (i * .61803 + t * .086) % 1;
        const v = flare * (.1 + u * (.25 + .87 * Math.abs(Math.sin(i * 1.77))));
        const px = Math.cos(a) * v, py = Math.sin(a) * v;
        c.globalAlpha = .9 * (1 - u) ** 1.6;
        c.fillStyle = i % 3 ? "#ffc17a" : "#ff86c9";
        const d = .65 + 1.5 * (i % 13) / 13;
        c.fillRect(px, py, d, d);
      }
    }
    c.restore();
    for (let i = 0; i < 3; i++) {
      const f = (t - .3 * i) / 3.6;
      if (f > 0 && f < 1) {
        circle(x, y, r * (.18 + 1.36 * f), i % 2 ? "#ff8db6" : "#ffdb98", .73 * (1 - f) ** 2);
      }
    }
    sprite(base, x, y, flare * .41, .85);
    sprite(gold, x, y, flare * .21, 1);
    const line = c.createLinearGradient(x - r * 1.3, 0, x + r * 1.3, 0);
    line.addColorStop(0, "#ff9a5a00");
    line.addColorStop(.5, "#fffbea");
    line.addColorStop(1, "#ff9a5a00");
    c.fillStyle = line;
    c.globalAlpha = .9;
    c.fillRect(x - r * 1.3, y - .65, 2.6 * r, 1.3);
  }
  function effects(s, x, y, now, k, focus) {
    c.lineWidth = 1;
    for (const at of s.pulses) {
      const f = (now - at) / 1700;
      if (f >= 0 && f < 1) circle(x, y, (4 + 26 * f) * k, "#4bffdb", .8 * (1 - f) ** 1.7);
    }
    for (let i = 0; i < s.moons.length; i++) {
      const age = (now - s.moons[i]) / 1000;
      const limit = focus ? 20 : 9;
      if (age < 0 || age >= limit) continue;
      const r = (11 + i * 3.2) * k, angle = s.z * 5 + i * 1.9, phase = age * 2 + i * .7;
      const opacity = clamp((limit - age) / 2);
      c.save();
      c.translate(x, y);
      c.rotate(angle);
      c.strokeStyle = "#c79dff";
      c.globalAlpha = opacity * .48;
      c.beginPath();
      c.ellipse(0, 0, r, r * .55, 0, 0, tau);
      c.stroke();
      sprite(violet, Math.cos(phase) * r, Math.sin(phase) * r * .55, Math.min(14, 8 * k), opacity);
      c.restore();
    }
  }
  function prune(now) {
    if (now - lastPrune < 750) return;
    field.prune(now, target?.star);
    lastPrune = now;
    el("active").textContent = field.stars.size.toLocaleString("en-US") + " active posts";
  }
  function draw(now) {
    if (!w) return;
    const time = now / 1000, age = now - started;
    if (move) {
      const f = reduced ? 1 : smooth(clamp(age / 2300));
      cam.x = move.x + move.dx * f;
      cam.y = move.y + move.dy * f;
      cam.z = move.z + (move.end - move.z) * f - (move.z > 1 && target ? .78 : 0) * Math.sin(Math.PI * f);
      if (f === 1) move = null;
    }
    const aimX = w * (compact ? .5 : .32), aimY = area * .435;
    const z = cam.z;
    const dx = (1 + Math.sin(cam.x * tau)) * .045, dy = (1 + Math.sin(cam.y * tau)) * .05;
    c.globalCompositeOperation = "source-over";
    c.globalAlpha = 1;
    c.drawImage(nebula, -dx * w, -dy * h, w * 1.12, h * 1.15);
    c.globalCompositeOperation = "lighter";
    prune(now);
    let focus;
    visible = [];
    const x0 = cam.x + (.5 - aimX / w) / z, y0 = cam.y + (.5 - aimY / area) / z;
    for (const s of field.stars.values()) {
      const featured = target?.star === s.key;
      const depth = 1 + s.z * .18;
      const x = w * (.5 + wrap(s.x - x0) * z * depth) + (.5 - aimX / w) * w * (depth - 1);
      const y = area * (.5 + wrap(s.y - y0) * z * depth) + (.5 - aimY / area) * area * (depth - 1);
      if (x < -100 || x > w + 100 || y < -100 || y > area + 100) continue;
      const since = now - s.last;
      const fade = clamp((23000 - since) / 15500) * clamp((now - s.first + 100) / 420);
      const hit = clamp(1 - (now - s.flash) / 1100);
      const intensity = Math.log2(1 + s.like + s.repost + s.reply);
      const k = (.54 + s.z * .68) * Math.sqrt(z) * (compact ? .68 : 1);
      const lit = s.like > 0;
      const r = k * (3 + intensity * 2.1 + hit * 5);
      const opacity = fade * (.37 + .24 * s.z + .37 * hit) * (compact ? .78 : 1);
      if (featured) {
        focus = { s, x, y };
        continue;
      }
      if (fade <= 0) continue;
      sprite(lit ? pink : ice, x, y, r, opacity);
      if (lit || s.reply || s.repost) sprite(ice, x, y, r * .45, fade * .8);
      if (s.reply || s.repost) effects(s, x, y, now, k, false);
      if (s.story && now - s.story.at < 13500) {
        nova(s, x, y, Math.min(60, 20 + 3 * s.story.during), now - s.story.at, time, false);
      }
      visible.push({ s, x, y });
    }
    if (focus) {
      const { s, x, y } = focus;
      const size = Math.min(compact ? w * .34 : w * .168, area * .32);
      const arrival = reduced ? 1 : smooth(clamp((age - 700) / 1500));
      const power = clamp((target.during - 5) / 24);
      const quiet = clamp((now - s.last - 3000) / 15000);
      const r = (32 + (size - 32) * arrival) * (.8 + .25 * power) *
        (1 - .53 * quiet * smooth(clamp((age - 3500) / 7500)));
      nova(s, x, y, r, Math.max(0, age - 1350), time, true);
      if (now - s.flash < 800) sprite(pink, x, y, r * 1.4, .75 * clamp((800 - (now - s.flash)) / 800));
      effects(s, x, y, now, Math.max(1, r / 24), true);
      visible.push({ s, x, y });
    }
    c.globalAlpha = 1;
    c.globalCompositeOperation = "source-over";
    const tip = el("pointer");
    tip.hidden = true;
    if (hover) {
      const star = nearest(hover.x, hover.y);
      canvas.style.cursor = star?.s.story ? "pointer" : "default";
      if (star) {
        const { s, x, y } = star;
        circle(x, y, 11, "#eaf6ff", .78);
        tip.textContent = [
          s.story
            ? "Breakout · select to focus"
            : "Observed for " + Math.max(0, Math.floor((now - s.first) / 1000)) + "s",
          "Likes " + s.like + " · Replies " + s.reply + " · Reposts " + s.repost,
        ].join("\n");
        tip.hidden = false;
        tip.style.left = Math.max(5, Math.min(x + 15, w - tip.offsetWidth - 6)) + "px";
        tip.style.top = Math.max(4, y - tip.offsetHeight - 8) + "px";
      }
    }
  }
  function nearest(x, y) {
    let best = Infinity, found;
    for (const item of visible) {
      const distance = (item.x - x) ** 2 + (item.y - y) ** 2;
      const score = distance / (item.s.story ? 625 : 72);
      if (score <= 1 && score < best) {
        best = score;
        found = item;
      }
    }
    return found;
  }
  canvas.onpointermove = (e) => hover = { x: e.offsetX, y: e.offsetY };
  canvas.onpointerleave = () => hover = null;
  canvas.onclick = (e) => {
    hover = { x: e.offsetX, y: e.offsetY };
    const story = nearest(hover.x, hover.y)?.s.story;
    if (story) onSelect(story);
  };
  return {
    draw,
    select,
    add(lights, at) {
      field.add(lights, at);
      prune(Date.now());
    },
    reactions(key, now) {
      const records = field.stars.get(key)?.reactions ?? [];
      const totals = { like: 0, reply: 0, repost: 0 };
      for (const e of records) if (now - e.at <= 20000) totals[e.kind]++;
      return totals;
    },
    alert(hit) {
      if (hit.star) field.get(hit.star, hit.at).story = hit;
    },
  };
}
