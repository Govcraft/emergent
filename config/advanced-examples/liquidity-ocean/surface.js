// Screen-projected depth mesh. Time runs away from the viewer, price outward.
const N = 48, duration = 12000, pitch = 100, rows = duration / pitch + 2;
const teal = "#45ffdd", coral = "#ff8260";
const bound = (x, lo, hi) => Math.max(lo, Math.min(hi, x));
// Bound the speed during abrupt book changes and ease toward smaller changes.
// Use elapsed milliseconds so faster displays show the same motion.
export function easeHeight(height, target, dt, ease = -Math.expm1(-dt / 240)) {
  const limit = dt * .00095;
  return height + bound((bound(target, 0, 1) - height) * ease, -limit, limit);
}
function renderer(canvas) {
  const gl = canvas.getContext("webgl2", { alpha: true, antialias: false, premultipliedAlpha: false });
  if (!gl) return null;
  const prog = gl.createProgram();
  function shader(type, source) {
    const s = gl.createShader(type);
    gl.shaderSource(s, source);
    gl.compileShader(s);
    if (!gl.getShaderParameter(s, gl.COMPILE_STATUS)) throw Error(gl.getShaderInfoLog(s));
    gl.attachShader(prog, s);
  }
  shader(
    gl.VERTEX_SHADER,
    `#version 300 es
 layout(location=0) in vec2 pos;
 layout(location=1) in vec4 props;
 layout(location=2) in vec2 uv;
 out vec4 info;
 out vec2 grid;
 void main(){
   gl_Position=vec4(pos.x*2.-1.,1.-pos.y*2.,0.,1.);
   info=props;grid=uv;
 }`,
  );
  shader(
    gl.FRAGMENT_SHADER,
    `#version 300 es
 precision highp float;
 in vec4 info;
 in vec2 grid;
 out vec4 outColor;
 void main(){
   float h=info.x, z=info.y, light=info.z, ratio=info.w;
   vec2 edge=abs(fract(grid+0.5)-0.5)/max(fwidth(grid),vec2(0.0001));
   vec2 line=1.-smoothstep(vec2(0.05),vec2(1.05),edge);
   float bright=clamp(h*.82+light*.32,0.,1.);
   vec3 bid=mix(vec3(.04,.54,.99),vec3(.02,1.,.75),ratio);
   vec3 ask=mix(vec3(1.,.16,.38),vec3(1.,.56,.17),ratio);
   vec3 color=grid.x<0.?bid:ask;
   float wire=line.y*.39+line.x*.135;
   float near=pow(1.-z,.65);
   vec3 deep=vec3(.018,.057,.104);
   vec3 surface=deep+color*(.025+.4*bright+wire*(.18+.65*bright));
   surface+=vec3(.64,.95,1.)*pow(h,4.)*(.2+.55*wire);
   surface+=color*.1*light;
   float fade=1.-smoothstep(.6,1.,z);
   outColor=vec4(mix(vec3(.05,.105,.16),surface,.14+.86*near),fade);
 }`,
  );
  gl.linkProgram(prog);
  if (!gl.getProgramParameter(prog, gl.LINK_STATUS)) throw Error(gl.getProgramInfoLog(prog));
  gl.useProgram(prog);
  gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer());
  for (const [index, size, offset] of [[0, 2, 0], [1, 4, 2], [2, 2, 6]]) {
    gl.enableVertexAttribArray(index);
    gl.vertexAttribPointer(index, size, gl.FLOAT, false, 32, offset * 4);
  }
  const indices = [];
  for (let r = 0; r < rows - 1; r++) {
    for (let side = 0; side < 2; side++) {
      for (let b = 0; b < N - 1; b++) {
        const a = (r * 2 + side) * N + b, c = a + N * 2;
        indices.push(a, c, a + 1, c, c + 1, a + 1);
      }
    }
  }
  gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, gl.createBuffer());
  gl.bufferData(gl.ELEMENT_ARRAY_BUFFER, new Uint16Array(indices), gl.STATIC_DRAW);
  return (vertices, count) => {
    gl.viewport(0, 0, canvas.width, canvas.height);
    gl.clear(gl.COLOR_BUFFER_BIT);
    gl.bufferData(gl.ARRAY_BUFFER, vertices, gl.DYNAMIC_DRAW);
    if (count > 1) gl.drawElements(gl.TRIANGLES, (count - 1) * 2 * (N - 1) * 6, gl.UNSIGNED_SHORT, 0);
  };
}
function slice(book) {
  const sides = [];
  for (const side of ["bids", "asks"]) {
    const a = book.coinbase?.[side], b = book.kraken?.[side];
    const levels = Array.from({ length: N }, (_, i) => (a?.[i] || 0) + (b?.[i] || 0));
    // Smooth adjacent price bands only in the mesh. Tooltips retain exact band sums.
    const heights = levels.map((v) => Math.log1p(v / 4500));
    const shape = heights.map((v, i) =>
      v * .48 + .21 * ((heights[i - 1] || 0) + (heights[i + 1] || 0)) +
      .05 * ((heights[i - 2] || 0) + (heights[i + 2] || 0))
    );
    const ratio = levels.map((v, i) => v ? (a?.[i] || 0) / v : .5);
    sides.push({ shape, ratio });
  }
  return sides;
}
const tickFormats = [0, 1, 2, 3].map((d) =>
  new Intl.NumberFormat("en-US", {
    style: "currency",
    currency: "USD",
    minimumFractionDigits: d,
    maximumFractionDigits: d,
  })
);

// Use exactly the projected x coordinate of each labelled front-row vertex.
export function axisTicks(book) {
  const markets = Object.values(book);
  const mid = markets.reduce((sum, m) => sum + (m.ask + m.bid) / 2, 0) / markets.length;
  const width = mid * markets[0].bps / 10000;
  return [-48, -24, 0, 24, 48].map((n) => ({
    index: n === 0 ? null : (n > 0 ? N : 0) + Math.abs(n) - 1,
    price: mid + Math.sign(n) * (Math.abs(n) - .5) * width,
  }));
}
function priceAxis(ctx, book, w, h, y, vertices, offset, replay) {
  const ticks = axisTicks(book);
  const short = w < 490;
  const digits = ticks[2].price > 10000 ? 0 : ticks[2].price > 100 ? 1 : 3;
  ctx.save();
  ctx.font = (short ? 10 : replay ? 11 : 12) + "px ui-monospace, monospace";
  ctx.textAlign = "center";
  ctx.strokeStyle = "#9db8cf5c";
  ctx.beginPath();
  ctx.moveTo(.035 * w, y);
  ctx.lineTo(.965 * w, y);
  ctx.stroke();
  for (const [i, tick] of ticks.entries()) {
    if (short && i % 2) continue;
    const j = offset + (tick.index ?? 0) * 8;
    const x = tick.index === null ? w / 2 : vertices[j] * w;
    ctx.beginPath();
    ctx.moveTo(x, y);
    ctx.lineTo(x, y + 5);
    ctx.stroke();
    if (tick.index !== null) {
      ctx.save();
      ctx.setLineDash([2, 4]);
      ctx.beginPath();
      ctx.moveTo(x, y);
      ctx.lineTo(x, vertices[j + 1] * h);
      ctx.stroke();
      ctx.restore();
    }
    ctx.fillStyle = i < 2 ? teal : i > 2 ? coral : "#edf5ff";
    const text = tickFormats[digits].format(tick.price);
    const margin = ctx.measureText(text).width / 2 + 5;
    ctx.fillText(text, bound(x, margin, w - margin), y + 18);
  }
  ctx.restore();
}
export function oceanSurface(canvas, overlay, replay = false) {
  const render = renderer(canvas);
  const ctx = overlay.getContext("2d");
  const vertices = new Float32Array(rows * 2 * N * 8);
  const front = replay ? .77 : .825;
  let w = 0, h = 0, back = .33, amplitude = .39;
  let history = [], ripples = [], last = 0, scale = 0, target, tip, previous;
  function resize() {
    const rect = canvas.getBoundingClientRect(), dpr = Math.min(devicePixelRatio, 1.35);
    if (!rect.width || !rect.height) return;
    w = rect.width;
    h = rect.height;
    for (const c of [canvas, overlay]) {
      // Keep the labels and contours crisp while sharing GPU time between two meshes.
      const ratio = c === canvas && document.body.classList.contains("split") ? dpr * .85 : dpr;
      c.width = Math.round(w * ratio);
      c.height = Math.round(h * ratio);
    }
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    const compact = w < 741;
    const stacked = document.body.classList.contains("split") && innerWidth <= 800;
    const smallHeader = document.body.classList.contains("split") && innerWidth <= 1150;
    const top = stacked ? 102 : smallHeader || compact ? 223 : 195;
    back = replay ? .16 : Math.min(.65, Math.max(.37, top / h));
    amplitude = replay ? .5 : Math.min(.37, (front - back) * .8);
    if (history.length) paint(previous, false);
  }
  new ResizeObserver(resize).observe(canvas);
  resize();
  function clear() {
    history = [];
    ripples = [];
    last = scale = 0;
    target = tip = previous = undefined;
  }
  function record(book) {
    const sides = slice(book);
    target = { book, sides, maximum: Math.max(2, ...sides[0].shape, ...sides[1].shape) };
  }
  // The newest contour stays anchored. Only completed rows move into history.
  // Ease the display values in elapsed time and preserve raw depth for inspection.
  function advance(now) {
    if (!target) return;
    if (!tip || now - previous > 1000) {
      history = [];
      scale = target.maximum;
      tip = target.sides.map(({ shape, ratio }) => ({
        shape: shape.map((v) => v / scale),
        ratio: ratio.slice(),
      }));
      last = previous = now;
    } else {
      history.pop();
    }
    const dt = Math.max(0, Math.min(50, now - previous));
    previous = now;
    const ease = -Math.expm1(-dt / 240);
    scale += (target.maximum - scale) * -Math.expm1(-dt / 2200);
    for (let s = 0; s < 2; s++) {
      const { shape, ratio } = tip[s], goal = target.sides[s];
      for (let i = 0; i < N; i++) {
        shape[i] = easeHeight(shape[i], goal.shape[i] / scale, dt, ease);
        ratio[i] += (goal.ratio[i] - ratio[i]) * ease;
      }
    }
    if (now - last >= pitch) {
      // Skip missed intervals if a slow frame spans multiple samples.
      last += Math.floor((now - last) / pitch) * pitch;
      history.push({
        t: last,
        sides: tip.map(({ shape, ratio }) => ({ shape: shape.slice(), ratio: ratio.slice() })),
        book: target.book,
      });
    }
    history.push({ t: now, sides: tip, book: target.book });
    while (history.length > rows || now - history[0].t > duration) history.shift();
  }
  function pulse(trade, t) {
    ripples.push({ ...trade, t });
    if (ripples.length > 80) ripples.shift();
  }
  function paint(now, advanceTime = true) {
    ctx.clearRect(0, 0, w, h);
    if (advanceTime) advance(now);
    let k = 0;
    // Rows converge toward the horizon. An empty history stays empty.
    for (let r = 0; r < history.length; r++) {
      const item = history[r], z = bound((now - item.t) / duration, 0, 1), near = (1 - z) / (1 + 1.2 * z);
      const y = back + near * (front - back);
      const size = .28 + .72 * near;
      item.y = y;
      item.size = size;
      for (let side = 0; side < 2; side++) {
        const { shape, ratio } = item.sides[side], sign = side ? 1 : -1;
        for (let i = 0; i < N; i++) {
          const x = .5 + sign * (.041 + .424 * i / (N - 1)) * size;
          const height = shape[i];
          const slope = shape[i] - (shape[i - 1] ?? shape[i]);
          const light = bound(.35 + slope * 1.8, 0, 1);
          vertices[k++] = x;
          vertices[k++] = y - height * size * amplitude;
          vertices[k++] = height;
          vertices[k++] = z;
          vertices[k++] = light;
          vertices[k++] = ratio[i];
          vertices[k++] = sign * (i + 1);
          vertices[k++] = r;
        }
      }
    }
    if (render) render(vertices, history.length);
    if (!history.length) return;
    ctx.lineJoin = "round";
    // Draw the front contour, or the entire wireframe without WebGL.
    for (let r = render ? history.length - 1 : 0; r < history.length; r++) {
      for (let side = 0; side < 2; side++) {
        const base = (r * 2 + side) * N * 8;
        const color = side ? coral : teal;
        const current = r === history.length - 1;
        const y = history[r].y * h;
        ctx.beginPath();
        for (let i = 0; i < N; i++) {
          const j = base + i * 8;
          ctx.lineTo(vertices[j] * w, vertices[j + 1] * h);
        }
        ctx.save();
        ctx.globalAlpha = current ? 1 : .1 + .6 * r / history.length;
        ctx.strokeStyle = color;
        if (current) {
          ctx.shadowBlur = 10;
          ctx.shadowColor = color;
        }
        ctx.lineWidth = current ? 1.65 : .8;
        ctx.stroke();
        ctx.restore();
        ctx.lineTo(vertices[base + (N - 1) * 8] * w, y);
        ctx.lineTo(vertices[base] * w, y);
        ctx.closePath();
        const wash = ctx.createLinearGradient(0, y - amplitude * h, 0, y);
        wash.addColorStop(0, color + "75");
        wash.addColorStop(1, color + "03");
        ctx.fillStyle = current ? wash : "#081422b0";
        ctx.fill();
        if (current) {
          ctx.fillStyle = "#e6ffff";
          for (let i = 0; i < N; i++) {
            const j = base + i * 8;
            if (vertices[j + 2] > .2) {
              ctx.globalAlpha = bound((vertices[j + 2] - .2) * 4, 0, 1);
              ctx.beginPath();
              ctx.arc(vertices[j] * w, vertices[j + 1] * h, 1.7, 0, Math.PI * 2);
              ctx.fill();
            }
          }
        }
      }
    }
    ctx.globalAlpha = 1;
    ctx.save();
    ctx.globalCompositeOperation = "lighter";
    const mid = w * .5;
    const line = ctx.createLinearGradient(0, back * h, 0, front * h);
    line.addColorStop(0, "#84caff00");
    line.addColorStop(1, "#a3c9fc75");
    ctx.strokeStyle = line;
    ctx.setLineDash([2, 5]);
    ctx.beginPath();
    ctx.moveTo(mid, back * h);
    ctx.lineTo(mid, front * h);
    ctx.stroke();
    ctx.setLineDash([]);
    ripples = ripples.filter((p) => now - p.t < 1900);
    for (const p of ripples) {
      const f = Math.max(0, (now - p.t) / 1900), sz = bound(Math.log10(p.usd + 1) / 5, .12, 1.2);
      const x = mid + (p.buy ? 1 : -1) * w * .023;
      const y = (front - .07 - f * .16) * h;
      const radius = 4 + f * (.075 + .115 * sz) * w;
      ctx.strokeStyle = ctx.fillStyle = p.buy ? teal : coral;
      ctx.globalAlpha = (1 - f) ** 1.5 * (.40 + .5 * sz);
      ctx.lineWidth = 1 + sz;
      ctx.beginPath();
      ctx.ellipse(x, y, radius, radius * .34, 0, 0, Math.PI * 2);
      ctx.stroke();
      ctx.beginPath();
      ctx.arc(x, y, 2 + 3 * sz * (1 - f), 0, Math.PI * 2);
      ctx.fill();
    }
    ctx.restore();
    priceAxis(ctx, history.at(-1).book, w, h, h * front, vertices, (history.length - 1) * 2 * N * 8, replay);
  }
  function inspect(x, y) {
    if (!history.length) return;
    const side = x > w / 2 ? 1 : 0;
    // The price scale doubles as a scrub area for the bright front row.
    if (y >= front * h - 16 && y <= front * h + 30 && Math.abs(x / w - .5) >= .035) {
      const i = bound(Math.round((Math.abs(x / w - .5) - .041) * (N - 1) / .424), 0, N - 1);
      const j = ((2 * (history.length - 1) + side) * N + i) * 8;
      return { ...history.at(-1), side, i, px: vertices[j] * w, py: vertices[j + 1] * h, base: front * h };
    }
    let best = 45 * 45, result;
    for (let r = 0; r < history.length; r++) {
      const item = history[r];
      for (let i = 0; i < N; i++) {
        const j = ((r * 2 + side) * N + i) * 8;
        const d = (vertices[j] * w - x) ** 2 + (vertices[j + 1] * h - y) ** 2;
        if (d < best) {
          best = d;
          result = { ...item, side, i, px: vertices[j] * w, py: vertices[j + 1] * h, base: item.y * h };
        }
      }
    }
    return result ?? null;
  }
  // Follow a fixed price as the midpoint shifts through the sampled bands.
  function point(side, price) {
    if (!history.length) return;
    const market = Object.values(history.at(-1).book)[0];
    const mid = (market.ask + market.bid) / 2;
    const offset = side === "bid" ? mid - price : price - mid;
    const band = Math.floor(offset * 10000 / (mid * market.bps));
    if (band < 0 || band >= N) return;
    const j = ((2 * (history.length - 1) + (side === "bid" ? 0 : 1)) * N + band) * 8;
    return { x: vertices[j] * w, y: vertices[j + 1] * h };
  }
  return { paint, record, pulse, inspect, clear, advance, point };
}
