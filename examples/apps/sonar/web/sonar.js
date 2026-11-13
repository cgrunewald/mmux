const $ = (q) => document.querySelector(q),
  app = window.mmux?.app,
  grid = $("#grid");
let current = "",
  result,
  fetching = false;
function svg(el, tag, attrs) {
  const node = document.createElementNS("http://www.w3.org/2000/svg", tag);
  for (const [k, v] of Object.entries(attrs)) node.setAttribute(k, v);
  el.append(node);
  return node;
}
function draw() {
  const { station, rows } = result;
  const focus = rows.find((r) => r.name === current) || rows[0];
  const selected = focus?.name;
  const activeEl = document.activeElement,
    focused = activeEl?.dataset.node,
    area = activeEl?.parentElement?.id;
  $("#hub").textContent = station + " / " + rows.filter((r) => r.age < 30000).length + " reporting";
  grid.replaceChildren();
  $("#nodes").replaceChildren();
  $("#list").replaceChildren();
  for (let r = 45; r <= 225; r += 45)
    svg(grid, "circle", {
      cx: 250,
      cy: 250,
      r,
      stroke: "#2e5567",
      fill: "none",
      "stroke-dasharray": r === 225 ? "" : "3 4",
    });
  for (let i = 0; i < 120; i++) {
    const a = (i * Math.PI) / 60,
      l = i % 10 === 0 ? 13 : 4;
    const line = (r, to, stroke) =>
      svg(grid, "line", {
        x1: 250 + Math.sin(a) * r,
        y1: 250 + Math.cos(a) * r,
        x2: 250 + Math.sin(a) * to,
        y2: 250 + Math.cos(a) * to,
        stroke,
      });
    line(229, 229 + l, "#527c8a");
    if (i % 10 === 0) line(18, 225, "#244458");
  }
  const leaves = rows.filter((r) => r.name !== station);
  const points = leaves.map((r, i) => {
    const a = (i * 2 * Math.PI) / leaves.length - 0.72;
    return [250 + Math.cos(a) * 155, 250 + Math.sin(a) * 155];
  });
  for (const [i, [x, y]] of points.entries()) {
    const active = leaves[i].name === selected;
    svg(grid, "path", {
      d: "M250 250 Q" + (x - 18) + " 250 " + x + " " + y,
      stroke: active ? "#54efd2" : "#45818a",
      "stroke-width": active ? 2 : 1.3,
      fill: "none",
      "stroke-dasharray": active ? "" : "4 4",
    });
  }

  for (const r of rows) {
    const silent = r.age >= 30000,
      v = silent ? "Silent" : r.samples.at(-1).ms.toFixed(1) + " ms";
    const item = () => {
      const b = document.createElement("button");
      b.dataset.node = r.name;
      b.setAttribute("aria-pressed", r.name === selected);
      b.classList.toggle("silent", silent);
      b.onclick = () => {
        current = r.name;
        draw();
      };
      const name = document.createElement("span");
      name.textContent = r.name;
      b.append(name);
      return b;
    };
    const b = item();
    const dot = document.createElement("i");
    dot.textContent = silent ? "◌" : "●";
    b.prepend(dot);
    const ms = document.createElement("small");
    ms.textContent = v;
    b.append(ms);
    $("#list").append(b);
    if (leaves.length <= 8 || r.name === station || r.name === selected) {
      const [x, y] = r.name === station ? [250, 250] : points[leaves.indexOf(r)];
      const n = item();
      n.style.left = x / 5 + "%";
      n.style.top = y / 5 + "%";
      n.title = r.name + " · " + v;
      $("#nodes").append(n);
      if (area === "nodes" && focused === r.name) n.focus({ preventScroll: true });
    }
    if (area === "list" && focused === r.name) b.focus({ preventScroll: true });
  }
  const box = $("#summary");
  if (!focus) {
    box.textContent = "Waiting for the first probe…";
    return;
  }
  box.innerHTML =
    '<small></small><div><strong></strong> <small>ms</small></div><svg viewBox="0 0 360 80" preserveAspectRatio="none"></svg><small></small>';
  const values = focus.samples.map((s) => s.ms),
    low = Math.min(...values),
    high = Math.max(...values);
  box.firstChild.textContent = focus.name + " / " + (focus.age >= 30000 ? "LAST SEEN" : "ROUND TRIP");
  box.querySelector("strong").textContent = values.at(-1).toFixed(1);
  const chart = box.querySelector("svg");
  for (let i = 0; i < 5; i++)
    svg(chart, "line", { x1: 0, x2: 360, y1: 5 + i * 18, y2: 5 + i * 18, stroke: "#244051" });
  const pts = values.map((n, i) => [
    6 + (i * 348) / Math.max(1, values.length - 1),
    70 - (60 * n) / Math.max(high, 0.1),
  ]);
  svg(chart, "polyline", { points: pts.join(" "), stroke: "#54efd2", "stroke-width": 2, fill: "none" });
  pts.forEach(([cx, cy]) =>
    svg(chart, "circle", { cx, cy, r: values.length < 16 ? 3 : 2, fill: "#54efd2" }),
  );
  box.lastChild.textContent =
    "Min " +
    low.toFixed(1) +
    " · Max " +
    high.toFixed(1) +
    " · " +
    focus.samples.reduce((n, s) => n + s.lost, 0) +
    " missed";
}
async function load(refresh = false) {
  if (fetching) return;
  fetching = true;
  try {
    result = await app.request("station", "echo.map", { refresh });
    draw();
    $("p").textContent = "";
  } catch (e) {
    $("p").textContent = "Station unavailable. Check placement and sweep again.";
  } finally {
    fetching = false;
  }
}
$("#sweep").onclick = async (e) => {
  const b = e.currentTarget;
  b.disabled = true;
  b.textContent = "Sweeping…";
  await load(true);
  setTimeout(() => {
    load();
    b.disabled = false;
    b.textContent = "↻  Sweep";
  }, 1700);
};
let timer;
app?.subscribe("echo.changed", () => {
  clearTimeout(timer);
  timer = setTimeout(() => load(), 160);
});
setInterval(() => {
  if (!document.hidden) load();
}, 5000);
load();
