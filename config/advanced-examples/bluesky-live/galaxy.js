// Emergent owns the map. The browser interpolates successive targets and moves the camera.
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
  layout({ at, stars }) {
    for (const [key, x, y, topic, size, light, color, parent, last = at] of stars) {
      const s = this.get(key, last);
      if (s.map?.at >= at) continue;
      s.last = Math.max(s.last, last);
      // A textless background star may acquire a topic on preview. Start it
      // inside its galaxy, then interpolate movement within that galaxy.
      if (s.map?.topic !== topic) {
        s.x = x;
        s.y = y;
        s.phase = x + y;
      }
      s.map = { at, x, y, topic, size, light, color, parent };
      s.size ??= size;
      s.light ??= light;
    }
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
  const haze = layer(256);
  const cloud = haze.createRadialGradient(128, 128, 0, 128, 128, 128);
  cloud.addColorStop(0, "#8654e445");
  cloud.addColorStop(.52, "#437ef61a");
  cloud.addColorStop(1, "#344fff00");
  haze.fillStyle = cloud;
  haze.fillRect(0, 0, 256, 256);
  const [ice, gold, violet, white] = ["#59b6ff", "#ff9446", "#9a72ff", "#c9d9fa"].map(glow);
  const palette = { rising: gold, steady: white, cooling: ice };
  let centers = {}, lastDraw = 0, overview = false;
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
    const star = hit && field.get(hit.star, hit.at).map;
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
    const energy = (focus ? 1 : .72) * s.light;
    const peak = Math.exp(-Math.pow((t - .9) / .5, 2));
    const flare = r * (.98 + .045 * Math.sin(time * 2.5) + .38 * peak);
    const base = palette[s.map.color];
    sprite(base, x, y, r * 2.3, .25 * energy);
    sprite(base, x, y, flare * 1.42, .3 * energy);
    sprite(base, x, y, flare * .82, energy);
    const drift = s.phase * tau + time * .024;
    c.save();
    c.translate(x, y);
    c.rotate(drift);
    // Thin filament bursts, with a soft core and expanding wave fronts.
    for (let i = 0; i < (focus ? 115 : 28); i++) {
      const angle = i * 2.39996, dist = .28 + .72 * Math.sin(i * 144 + s.phase) ** 8;
      const length = flare * dist * (1 + .11 * Math.sin(i + time));
      c.lineWidth = i % 5 ? .8 : 1.45;
      c.strokeStyle = { rising: "#ffae6c", cooling: "#64bcff", steady: "#c9d9fa" }[s.map.color];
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
        c.globalAlpha = energy * (1 - u) ** 1.6;
        c.fillStyle = c.strokeStyle;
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
    sprite(base, x, y, flare * .41, energy);
    sprite(base, x, y, flare * .21, energy);
    const line = c.createLinearGradient(x - r * 1.3, 0, x + r * 1.3, 0);
    line.addColorStop(0, "#ff9a5a00");
    line.addColorStop(.5, "#fffbea");
    line.addColorStop(1, "#ff9a5a00");
    c.fillStyle = line;
    c.globalAlpha = energy;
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
      const r = (11 + i * 3.2) * k, angle = s.phase * 5 + i * 1.9, phase = age * 2 + i * .7;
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
    el("active").textContent = overview
      ? [...field.stars.values()].filter((s) => s.map?.topic).length.toLocaleString("en-US") + " mapped posts"
      : field.stars.size.toLocaleString("en-US") + " active posts";
  }
  function draw(now) {
    if (!w) return;
    const time = now / 1000, age = now - started;
    const ease = reduced ? 1 : 1 - Math.exp(-Math.max(0, now - lastDraw) / 520);
    lastDraw = now;
    const destination = target && field.stars.get(target.star)?.map;
    if (destination && !move) {
      cam.x += wrap(destination.x - cam.x) * ease;
      cam.y += wrap(destination.y - cam.y) * ease;
    }
    if (move) {
      const f = reduced ? 1 : smooth(clamp(age / 2300));
      cam.x = move.x + move.dx * f;
      cam.y = move.y + move.dy * f;
      cam.z = move.z + (move.end - move.z) * f - (move.z > 1 && target ? .78 : 0) * Math.sin(Math.PI * f);
      if (f === 1) move = null;
    }
    const aimX = w * (compact ? .5 : .32), aimY = area * .435;
    const z = overview ? 1 : cam.z;
    const dx = (1 + Math.sin(cam.x * tau)) * .045, dy = (1 + Math.sin(cam.y * tau)) * .05;
    c.globalCompositeOperation = "source-over";
    c.globalAlpha = 1;
    c.drawImage(nebula, -dx * w, -dy * h, w * 1.12, h * 1.15);
    c.globalCompositeOperation = "lighter";
    prune(now);
    let focus;
    visible = [];
    const x0 = cam.x + (.5 - aimX / w) / z, y0 = cam.y + (.5 - aimY / area) / z;
    const height = overview ? h : area;
    const projectX = (x, y) => overview ? w * (.04 + .92 * (compact ? y : x)) : w * (.5 + wrap(x - x0) * z);
    const projectY = (x, y) =>
      overview ? h * (.135 + .78 * (compact ? x : y)) : area * (.5 + wrap(y - y0) * z);
    for (const point of Object.values(centers)) {
      const x = projectX(...point), y = projectY(...point);
      if (x < -w * .2 || x > w * 1.2 || y < -height * .2 || y > height * 1.2) continue;
      const radius = Math.min(w, height) * .225 * z;
      c.globalAlpha = overview ? .7 : .35;
      c.drawImage(haze.canvas, x - radius, y - radius * .71, 2 * radius, 1.42 * radius);
    }
    for (const s of field.stars.values()) {
      if (!s.map || (overview && !s.map.topic)) continue;
      s.x += (s.map.x - s.x) * ease;
      s.y += (s.map.y - s.y) * ease;
      s.size += (s.map.size - s.size) * ease;
      s.light += (s.map.light - s.light) * ease;
      const featured = !overview && target?.star === s.key;
      const x = projectX(s.x, s.y), y = projectY(s.x, s.y);
      if (x < -100 || x > w + 100 || y < -100 || y > height + 100) continue;
      const fade = clamp((23000 - now + s.last) / 4000) * clamp((now - s.first + 100) / 420);
      const k = Math.sqrt(z) * (compact ? .68 : 1);
      const r = k * (overview ? 9 + 22 * s.size : 5 + 35 * s.size);
      const opacity = fade * s.light * (overview ? 1.6 : s.map.topic ? 1.45 : .7);
      if (featured) {
        focus = { s, x, y };
        continue;
      }
      if (fade <= 0) continue;
      const anchor = field.stars.get(s.map.parent);
      if (anchor?.map) {
        c.beginPath();
        c.moveTo(x, y);
        if (overview) c.lineTo(projectX(anchor.x, anchor.y), projectY(anchor.x, anchor.y));
        else c.lineTo(x + wrap(anchor.x - s.x) * w * z, y + wrap(anchor.y - s.y) * area * z);
        c.lineWidth = .8;
        c.strokeStyle = "#acbdff";
        c.globalAlpha = fade * (overview || s.map.parent === target?.star ? .5 : .18);
        c.stroke();
      }
      sprite(palette[s.map.color], x, y, r, opacity);
      if (s.map.topic) sprite(white, x, y, r * .56, opacity);
      if (s.reply || s.repost) effects(s, x, y, now, k, false);
      if (s.story && now - s.story.at < 13500) {
        nova(s, x, y, (overview ? .74 : 1) * (21 + 48 * s.size), now - s.story.at, time, false);
      }
      visible.push({ s, x, y });
    }
    if (focus) {
      const { s, x, y } = focus;
      const size = Math.min(compact ? w * .34 : w * .168, area * .32);
      const arrival = reduced ? 1 : smooth(clamp((age - 700) / 1500));
      const r = (32 + (size - 32) * arrival) * (.57 + .62 * s.size);
      nova(s, x, y, r, Math.max(0, age - 1350), time, true);
      effects(s, x, y, now, Math.max(1, r / 24), true);
      visible.push({ s, x, y });
    }
    c.globalAlpha = 1;
    c.globalCompositeOperation = "source-over";
    c.font = (compact ? "10" : overview ? "13" : "11") + "px ui-monospace,monospace";
    c.textAlign = "center";
    for (const [topic, point] of Object.entries(centers)) {
      const x = projectX(...point),
        y = projectY(...point) - height * (overview ? (compact ? .088 : .108) : .108 * z);
      if (!overview && (x < 48 || x > w - 48 || y < area * .14 || y > area * .88)) continue;
      if (focus && Math.abs(x - focus.x) < w * .16 && Math.abs(y - focus.y) < area * .21) continue;
      c.fillStyle = "#cfdbff";
      c.shadowColor = "#030617";
      c.shadowBlur = 5;
      c.globalAlpha = overview ? 1 : .76;
      const text = topic.toUpperCase();
      const maxWidth = compact ? w * .295 : 190;
      c.lineWidth = 4;
      c.strokeStyle = "#070b19";
      c.strokeText(text, x, y, maxWidth);
      c.fillText(text, x, y, maxWidth);
      c.shadowBlur = 0;
    }
    c.globalAlpha = 1;
    const tip = el("pointer");
    tip.hidden = true;
    if (hover) {
      const star = nearest(hover.x, hover.y);
      canvas.style.cursor = star?.s.story ? "pointer" : "default";
      if (star) {
        const { s, x, y } = star;
        circle(x, y, 11, "#eaf6ff", .78);
        tip.textContent = [
          (s.map.topic || "Unclassified") + " · " + s.map.color,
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
    overview(on) {
      overview = on;
      lastPrune = 0;
      hover = null;
    },
    layout(data) {
      centers = data.centers;
      field.layout(data);
    },
    details(key) {
      return field.stars.get(key)?.map;
    },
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
