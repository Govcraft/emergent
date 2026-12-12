const hues = ["#52bfff", "#ad79ff", "#2ef1b2", "#ff5c91"];
const tau = 2 * Math.PI;
function light(hue) {
  const c = document.createElement("canvas");
  c.width = c.height = 64;
  const ctx = c.getContext("2d"), g = ctx.createRadialGradient(32, 32, 0, 32, 32, 32);
  g.addColorStop(0, "white");
  g.addColorStop(.085, hue + "ef");
  g.addColorStop(.26, hue + "55");
  g.addColorStop(1, hue + "00");
  ctx.fillStyle = g;
  ctx.fillRect(0, 0, 64, 64);
  return c;
}
const glows = hues.map(light);
export function flow(canvas, lanes) {
  const ctx = canvas.getContext("2d");
  let width, height, left, right, cy, targets, selected = -1, particles = [], last = 0;
  const stars = Array.from({ length: 350 }, () => [Math.random(), Math.random(), Math.random()]);
  function resize() {
    const rect = canvas.getBoundingClientRect(), scale = Math.min(1.5, devicePixelRatio);
    width = rect.width;
    height = rect.height;
    canvas.width = width * scale;
    canvas.height = height * scale;
    ctx.setTransform(scale, 0, 0, scale, 0, 0);
    left = width <= 680 ? width * .1 : Math.max(width * .222, 175);
    cy = height * (width <= 680 ? .515 : .48);
    right = lanes[0].getBoundingClientRect().left - rect.left - (width <= 680 ? 8 : 26);
    targets = lanes.map((el) => {
      const r = el.getBoundingClientRect();
      return r.top - rect.top + r.height * .5;
    });
  }
  new ResizeObserver(resize).observe(canvas);
  resize();
  function add(counts, now) {
    // Spread the latest group across its observed arrival interval. Nothing moves in on silence.
    const span = Math.min(360, Math.max(60, now - last));
    last = now;
    counts.forEach((n, i) => {
      for (let k = 0; k < n; k++) {
        particles.push({
          i,
          t: now + Math.random() * span,
          d: 2250 + Math.random() * 1550,
          spread: (Math.random() + Math.random() - 1) * 1.45,
          phase: Math.random() * tau,
          size: Math.random(),
        });
      }
    });
    if (particles.length > 6000) particles.splice(0, particles.length - 6000);
  }
  function draw(now) {
    const time = now * .001;
    ctx.clearRect(0, 0, width, height);
    ctx.globalCompositeOperation = "lighter";
    ctx.fillStyle = "#acdaff";
    for (const [x, y, z] of stars) {
      ctx.globalAlpha = .05 + .33 * z;
      ctx.fillRect(x * width, y * height, 1.3 * z + .35, 1.3 * z + .35);
    }
    const length = right - left;
    const yAt = (i, u, spread, phase) => {
      const wave = Math.sin(u * Math.PI);
      const base = cy + (targets[i] - cy) * u * u * (3 - 2 * u);
      const bend = Math.sin(6 * u + time * .44 + i * .8) * .08 +
        Math.sin(9 * u - time * .7 + phase * .6) * .035;
      return base + height * wave * (bend + spread * .099 + Math.sin(u * 10 - time + phase) * .032);
    };
    const dot = (i, x, y, size, opacity) => {
      ctx.globalAlpha = opacity;
      ctx.drawImage(glows[i], x - size / 2, y - size / 2, size, size);
    };
    // Faint guide paths stay visible even when a lane is quiet.
    for (let i = 0; i < 4; i++) {
      const emphasis = selected < 0 || selected === i ? 1 : .09;
      ctx.strokeStyle = hues[i];
      ctx.lineWidth = .85;
      for (let j = 0; j < 22; j++) {
        ctx.beginPath();
        const v = j / 21 - .5;
        for (let k = 0; k <= 72; k++) {
          const u = k / 72;
          ctx.lineTo(left + length * u, yAt(i, u, v * 1.5, j * .29));
        }
        ctx.globalAlpha = .065 * emphasis;
        ctx.stroke();
      }
      dot(i, right, targets[i], 34, .45 * emphasis);
      dot(i, right, targets[i], 12, .85 * emphasis);
    }
    let write = 0;
    for (const p of particles) {
      const u = (now - p.t) / p.d;
      if (u >= 1) continue;
      particles[write++] = p;
      if (u < 0) continue;
      const { i, size, spread, phase } = p;
      const x = left + length * u, y = yAt(i, u, spread, phase);
      const alpha = (selected < 0 || selected === i ? 1 : .045) * (.38 + .6 * size);
      const tail = Math.max(0, u - .015 - .026 * size);
      ctx.lineWidth = .6 + size;
      ctx.strokeStyle = hues[i];
      ctx.globalAlpha = alpha * .65;
      ctx.beginPath();
      ctx.moveTo(x, y);
      ctx.lineTo(left + tail * length, yAt(i, tail, spread, phase));
      ctx.stroke();
      dot(i, x, y, 10 + size * 14, alpha * .75);
      ctx.globalAlpha = alpha;
      ctx.fillStyle = "#eeffff";
      ctx.beginPath();
      ctx.arc(x, y, .75 + size * .87, 0, tau);
      ctx.fill();
    }
    particles.length = write;
    dot(0, left, cy, 120, .5);
    ctx.strokeStyle = "#8fcfff";
    ctx.lineWidth = 1;
    for (let k = 0; k < 3; k++) {
      const r = (time * .35 + k / 3) % 1;
      ctx.globalAlpha = (1 - r) * .5;
      ctx.beginPath();
      ctx.arc(left, cy, 6 + r * 26, 0, tau);
      ctx.stroke();
    }
    ctx.globalAlpha = 1;
    ctx.globalCompositeOperation = "source-over";
  }
  return {
    add,
    draw,
    focus(i) {
      selected = i;
    },
    clear() {
      particles = [];
    },
  };
}
