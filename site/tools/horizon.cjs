// The launch artwork. Run with Node and @napi-rs/canvas from the repository root.
// All marks snap to the landscape's pixel grid.
const { createCanvas } = require("@napi-rs/canvas"),
  fs = require("node:fs");
const mode = process.argv[2] || "desktop",
  narrow = mode === "mobile",
  mid = mode === "tablet";
const W = 1100,
  H = 730,
  canvas = createCanvas(W, H),
  c = canvas.getContext("2d");
let seed = 881;
function rand() {
  seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
  return seed / 4294967296;
}
const noise = Array.from({ length: 50009 }, () => rand() - 0.5);
const n = (x, y) => noise[Math.abs((x * 17 + y * 541) % noise.length)];
const mix = (a, b, t) => a + (b - a) * t;
const smooth = (t) => t * t * (3 - 2 * t);
function per(x, y = 0) {
  const a = Math.floor(x),
    b = Math.floor(y),
    u = smooth(x - a),
    v = smooth(y - b);
  return mix(mix(n(a, b), n(a + 1, b), u), mix(n(a, b + 1), n(a + 1, b + 1), u), v);
}
function px(x, y, col, w = 1, h = 1) {
  c.fillStyle = col;
  c.fillRect(Math.round(x), Math.round(y), Math.round(w), Math.round(h));
}
const grad = c.createLinearGradient(0, 0, 0, H);
for (const [y, color] of [
  [0, "#070910"],
  [0.23, "#101a2a"],
  [0.37, "#203d61"],
  [0.49, "#38699a"],
  [0.57, "#689abd"],
  [0.65, "#e39d64"],
  [0.72, "#ffd196"],
  [1, "#132843"],
])
  grad.addColorStop(y, color);
px(0, 0, grad, W, H);
function glow(x, y, r, color) {
  const halo = c.createRadialGradient(x, y, 0, x, y, r);
  halo.addColorStop(0, color);
  halo.addColorStop(1, color.slice(0, 7) + "00");
  px(x - r, y - r, halo, 2 * r, 2 * r);
}
glow(880, 448, 315, "#ffa45791");
glow(60, 370, 375, "#3d95ff87");
glow(560, 383, 380, "#07091099");
for (let i = 0; i < 1090; i++) {
  const x = Math.floor(rand() * W),
    y = Math.floor(rand() * 330);
  c.globalAlpha = (0.23 + rand() * 0.72) * (1 - y / 370);
  if (i % 42 === 0) {
    glow(x, y, 8, "#b3ebff77");
    px(x - 2, y, "#fffffd", 5);
    px(x, y - 2, "#fff", 1, 5);
  } else px(x, y, i % 3 ? "#fffaf2" : "#8eb4ff");
}
c.globalAlpha = 1;
for (let i = 0; i < 5; i++) {
  const x = [280, 135, 945, 742, 1005][i],
    y = [96, 264, 138, 46, 235][i];
  for (let j = 0; j < 62; j++) {
    c.globalAlpha = (1 - j / 62) ** 2 * 0.8;
    px(x + j, y - j * 0.36, "#fae5cf");
  }
  c.globalAlpha = 1;
  glow(x, y, 6, "#ffc7bb9d");
  px(x, y, "#ffeded", 2);
}
const sunX = narrow ? 902 : 901,
  sunY = narrow ? 419 : 400,
  rx = narrow ? 66 : mid ? 51 : 42,
  ry = narrow ? 31 : 40;
glow(sunX, sunY, 149, "#ff9c5ccc");
glow(sunX, sunY, 81, "#ffca7199");
for (let j = -ry; j <= ry; j++) {
  const dx = rx * Math.sqrt(1 - (j / ry) ** 2);
  px(sunX - dx, sunY + j, j < 0 ? "#fff3ce" : "#ffe0a9", 2 * dx);
}
for (let y = 190; y <= 492; y++) {
  const k = (y - 190) / 302;
  for (let x = 0; x < W; x++) {
    let v =
      per(x / 88, y / 9) * 0.67 +
      per(x / 41, y / 4) * 0.4 +
      per(x / 10, y / 2) * 0.14 +
      per(x / 235, y / 33) * 0.4;
    v += k * 0.07 + Math.abs(x / W - 0.5) * 0.11;
    if (v < 0.225) continue;
    c.globalAlpha = 0.15 + 0.6 * k;
    px(x, y, v < 0.249 ? "#ffc899" : v < 0.32 ? "#8db5d5" : v < 0.38 ? "#496689" : "#294870");
  }
}
c.globalAlpha = 1;
function interp(points, x) {
  let j = 1;
  while (j < points.length - 1 && points[j][0] < x) j++;
  const [a, b] = points[j - 1],
    [u, v] = points[j];
  return mix(b, v, (x - a) / (u - a));
}
function ridge(id, pts, tones, scale) {
  const h = [];
  for (let x = 0; x < W; x++)
    h[x] = Math.round(
      interp(pts, x) +
        scale * (per(x / 64, id) * 37 + per(x / 22, id) * 19 + per(x / 7, id) * 8 + per(x / 3, id) * 4),
    );
  for (let x = 0; x < W; x++) {
    const top = h[x];
    px(x, top, tones[0], 1, H - top);
    for (let dy = 0; dy < 116; dy++) {
      let q = x - (x < 520 ? -1 : 1) * dy * 0.61 + per(x / 30, dy / 24) * 15;
      const k = Math.round(Math.min(W - 8, Math.max(7, q)));
      const diff = (h[k + 6] - h[k - 6]) * (x < 520 ? 1 : -1);
      const a =
        diff / 21 + per(q / 12, dy / 37) * 0.55 + per(q / 4, dy / 11) * 0.28 + rand() * 0.08 - dy * 0.009;
      if (a > 0.12) px(x, top + dy, tones[a > 0.85 ? 3 : a > 0.48 ? 2 : 1]);
    }
  }
  return h;
}
ridge(
  12,
  [
    [0, 360],
    [214, 352],
    [320, 424],
    [526, 479],
    [720, 436],
    [795, 391],
    [828, 411],
    [906, 451],
    [1035, 383],
    [1100, 327],
  ],
  ["#4b6d89", "#688ba0", "#d79760", "#ffb775"],
  0.72,
);
ridge(
  10,
  [
    [0, 290],
    [62, 330],
    [102, 303],
    [175, 385],
    [220, 345],
    [309, 443],
    [389, 410],
    [580, 532],
    [788, 449],
    [808, 471],
    [851, 445],
    [898, 472],
    [1005, 378],
    [1100, 342],
  ],
  ["#284661", "#386181", "#7096ae", "#eaa564"],
  1.1,
);
ridge(
  14,
  [
    [0, 346],
    [90, 402],
    [148, 357],
    [169, 401],
    [257, 455],
    [293, 431],
    [394, 505],
    [574, 562],
    [777, 505],
    [861, 498],
    [964, 428],
    [997, 389],
    [1020, 394],
    [1060, 351],
    [1100, 370],
  ],
  ["#142c48", "#214360", "#406484", "#86b4d6"],
  0.86,
);
function pine(x, y, h, color) {
  px(x, y - h, color, 1, h + 3);
  for (let j = 1; j < h; j++) {
    const w = h * 0.13 * Math.pow(j / h, 0.84) * (0.26 + rand() * 0.91);
    px(x - w, y - h + j, color, w * 2 + 1, 1);
    if (j % 4 === 0) px(x - w + 1, y - h + j + 1, color, w * 2 + 1, 1);
  }
}
for (let i = 0; i < 4; i++) {
  const h = ridge(
    i + 21,
    [
      [0, 392 + 38 * i],
      [128, 462 + i * 38],
      [268, 518 + i * 31],
      [565, 595 + 30 * i],
      [855, 534 + 30 * i],
      [995, 489 + 29 * i],
      [1100, 416 + 44 * i],
    ],
    [
      ["#0b1f32", "#16344b", "#285369", "#316882"],
      ["#0c1929", "#13283a", "#17354b", "#23445d"],
      ["#09141e", "#0d1b28", "#0c1929", "#132737"],
      ["#060a10", "#080c13", "#0a1019", "#09141e"],
    ][i],
    0.76,
  );
  for (let x = 0; x < W; x += 0.8 + rand() * i * 1.85) {
    const j = Math.floor(x);
    pine(
      j,
      h[j] + 5,
      Math.round(5 + rand() * (7 + i * i * 9)),
      ["#0b1f32", "#0c1929", "#09141e", "#060a10"][i],
    );
  }
  if (i === 1) {
    const x = 94,
      y = h[x];
    function line(a, b, x2, y2, color) {
      const steps = Math.max(Math.abs(x2 - a), Math.abs(y2 - b));
      for (let i = 0; i <= steps; i++) px(mix(a, x2, i / steps), mix(b, y2, i / steps), color);
    }
    for (const d of [-1, 1]) {
      line(x + d * 9, y + 5, x, y - 124, "#191e38");
      line(x + d * 48, y + 8, x, y - 85, "#242544");
    }
    px(x - 1, y - 133, "#161d33", 3, 136);
    for (let j = 0; j < 9; j++) {
      const w = Math.max(2, 9 - j * 0.9);
      px(x - w, y - j * 13, "#21243b", w * 2 + 1, 2);
      line(x - w, y - j * 13, x + w, y - j * 13 - 13, "#21243b");
    }
    for (const [dy, dx] of [
      [73, -10],
      [117, 8],
      [95, 11],
    ]) {
      px(x, y - dy, "#1c2239", dx, 2);
      px(x + dx, y - dy - 6, "#10162b", 3, 14);
    }
    px(x - 24, y - 12, "#181d34", 42, 18);
    for (let i = 0; i < 3; i++) px(x - 19 + i * 5, y - 8, "#ffc380", 3, 4);
    glow(x, y - 132, 10, "#62d66cee");
    px(x - 1, y - 134, "#a8ffad", 3, 3);
  }
}
glow(1040, 549, 282, "#62d66c51");
glow(46, 496, 322, "#3d95ff4a");
const fade = c.createLinearGradient(0, 540, 0, H);
fade.addColorStop(0, "#07090e00");
fade.addColorStop(1, "#07090e");
px(0, 540, fade, W, 190);
fs.writeFileSync(
  "site/public/media/horizon" + (mode === "desktop" ? "" : "-" + mode) + ".png",
  canvas.toBuffer("image/png"),
);
