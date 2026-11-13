"use strict";
const $ = (q) => document.querySelector(q),
  stage = $("#viewport"),
  layer = $("#cards"),
  editor = $("dialog"),
  app = window.mmux?.app;
const colors = ["lemon", "rose", "mint", "sky", "lilac", "paper"];
let camera = { x: 32, y: 135, z: 1 },
  drag,
  draft,
  tasks = false,
  state = { version: -1, cards: [] },
  loading = false,
  again = false;
function error(e) {
  $("#notice").textContent = (e?.message || "Open in mmux to connect") + " · Retry";
  $("#notice").hidden = false;
}
function transform() {
  const { x, y, z } = camera;
  layer.style.transform = "translate(" + x + "px," + y + "px) scale(" + z + ")";
  const tile = 22 * z * 2 ** Math.max(0, Math.ceil(Math.log2(0.7 / z)));
  stage.style.backgroundSize = tile + "px " + tile + "px";
  stage.style.backgroundPosition = x + "px " + y + "px";
  $("#scale").textContent = Math.round(z * 100) + "%";
}
function visible() {
  const q = $("#search").value.toLowerCase().trim();
  return state.cards.filter(
    (c) =>
      (!tasks || (c.kind === "task" && !c.done)) && (c.text + " " + c.author).toLowerCase().includes(q),
  );
}
function fit() {
  const list = visible();
  if (!list.length) return;
  const xs = list.map((c) => c.x),
    ys = list.map((c) => c.y);
  const x = Math.min(...xs),
    y = Math.min(...ys),
    w = Math.max(...xs) + 246 - x,
    h = Math.max(...ys) + 177 - y;
  const top = $("header").getBoundingClientRect().bottom + 20,
    height = Math.max(80, $("footer").getBoundingClientRect().top - 20 - top);
  const z = Math.min(1.28, (innerWidth - 46) / w, height / h);
  camera = { z, x: (innerWidth - w * z) / 2 - x * z, y: top + (height - h * z) / 2 - y * z };
  transform();
}
function zoom(f, x = innerWidth / 2, y = innerHeight / 2) {
  const c = camera,
    z = Math.min(3, Math.max(Math.min(0.025, c.z), c.z * f));
  camera = { x: x - ((x - c.x) * z) / c.z, y: y - ((y - c.y) * z) / c.z, z };
  transform();
}
function button(text, action) {
  const b = document.createElement("button");
  b.type = "button";
  b.textContent = text;
  b.onclick = action;
  return b;
}
function render() {
  const list = visible();
  $("#count").textContent =
    state.cards.filter((c) => c.kind === "task" && !c.done).length +
    " open · " +
    state.cards.length +
    " cards";
  $("#empty").hidden = !!list.length;
  $("#empty h1").textContent = state.cards.length ? "No matching cards" : "A little room to think.";
  $("#start").textContent = state.cards.length ? "Show everything" : "Create the first card";
  const focused = document.activeElement.closest("article")?.dataset.id;
  layer.replaceChildren();
  for (const c of list) {
    const card = document.createElement("article");
    card.tabIndex = 0;
    card.dataset.id = c.id;
    card.setAttribute(
      "aria-label",
      c.kind + " by " + c.author + ". " + c.text + ". Enter to edit. Arrow keys to move.",
    );
    card.style.setProperty("--sheet", "var(--" + c.color + ")");
    card.style.left = c.x + "px";
    card.style.top = c.y + "px";
    card.classList.toggle("done", c.done);
    const top = document.createElement("div");
    top.className = "row";
    const label = document.createElement("b");
    label.textContent = c.done ? "Completed" : c.kind;
    top.append(label);
    if (c.kind === "task") {
      const b = button(c.done ? "✓" : "", () =>
        commit({ op: "check", id: c.id, rev: c.rev, done: !c.done }).catch(error),
      );
      b.setAttribute("aria-label", c.done ? "Reopen task" : "Complete task");
      top.append(b);
    }
    const text = document.createElement("p");
    for (const s of c.text.split(/(@[\w.-]+)/g)) {
      if (s.startsWith("@")) {
        const m = document.createElement("mark");
        m.textContent = s;
        text.append(m);
      } else text.append(s);
    }
    const signature = document.createElement("small");
    signature.textContent = "↳ " + c.author + (c.author !== c.by ? "  ·  " + c.by : "");
    card.append(top, text, signature);
    card.onclick = (e) => {
      if (document.body.classList.contains("list") && !e.target.closest("button")) edit(c);
    };
    card.onkeydown = (e) => {
      if (e.target !== card) return;
      const d = { ArrowRight: [24, 0], ArrowLeft: [-24, 0], ArrowUp: [0, -24], ArrowDown: [0, 24] }[e.key];
      if (d && !document.body.classList.contains("list")) {
        e.preventDefault();
        commit({ op: "move", id: c.id, rev: c.rev, x: c.x + d[0], y: c.y + d[1] }).catch(error);
      }
      if (e.key === "Enter") edit(c);
    };
    layer.append(card);
    if (focused === c.id) card.focus({ preventScroll: true });
  }
}
async function refresh() {
  if (!app) return error();
  if (loading || drag) {
    again = true;
    return;
  }
  loading = true;
  try {
    const next = await app.request("board", "pins.list", {});
    $("#notice").hidden = true;
    if (drag) {
      again = true;
      return;
    }
    if (next.version !== state.version) {
      const first = state.version < 0 || !state.cards.length;
      state = next;
      render();
      if (first) fit();
    }
  } catch (e) {
    error(e);
  } finally {
    loading = false;
    if (again && !drag) {
      again = false;
      refresh();
    }
  }
}
async function commit(data) {
  await app.request("board", "pins.edit", data);
  await refresh();
}
function edit(c, pos) {
  if (editor.open) return;
  draft = c ? { ...c } : { ...pos, color: colors[state.cards.length % colors.length], kind: "task" };
  $("#kind").value = draft.kind;
  $("textarea").value = c?.text || "";
  $("#remove").hidden = !c;
  $("#remove").textContent = "Delete";
  $("#hint").textContent = "Tag with @name   ·   ⌘ Enter to save";
  const palette = $("#colors");
  function choose(color) {
    draft.color = color;
    editor.style.setProperty("--sheet", "var(--" + color + ")");
    for (const b of palette.children) b.setAttribute("aria-pressed", b.title === color);
  }
  palette.replaceChildren(
    ...colors.map((color) => {
      const b = button("", () => choose(color));
      b.title = color;
      b.setAttribute("aria-label", color);
      b.style.background = "var(--" + color + ")";
      return b;
    }),
  );
  choose(draft.color);
  editor.showModal();
  $("textarea").focus();
}
function create(x = innerWidth / 2, y = innerHeight / 2) {
  const { x: a, y: b, z } = camera;
  edit(null, { x: (x - a) / z - 123, y: (y - b) / z - 89 });
}
function add() {
  edit(null);
}
async function save(remove = false) {
  const data = {
    op: remove ? "delete" : draft.id ? "edit" : "add",
    id: draft.id,
    rev: draft.rev,
    color: draft.color,
    text: $("textarea").value,
    kind: $("#kind").value,
    x: draft.x,
    y: draft.y,
  };
  $("#save").disabled = $("#remove").disabled = true;
  try {
    await commit(data);
    editor.close();
    if (data.op === "add") {
      reset();
      fit();
    }
  } catch (e) {
    $("#hint").textContent = e.message || "Could not save. Check the connection.";
  } finally {
    $("#save").disabled = $("#remove").disabled = false;
  }
}
$("#editor").onsubmit = (e) => {
  e.preventDefault();
  save();
};
editor.onkeydown = (e) => {
  if ((e.metaKey || e.ctrlKey) && e.key === "Enter") $("#editor").requestSubmit();
};
$("#close").onclick = () => editor.close();
$("#remove").onclick = () => {
  if ($("#remove").textContent === "Confirm delete") save(true);
  else $("#remove").textContent = "Confirm delete";
};
stage.onwheel = (e) => {
  if (drag) return;
  if (document.body.classList.contains("list")) return;
  e.preventDefault();
  zoom(Math.exp(-e.deltaY * 0.002), e.clientX, e.clientY);
};
stage.ondblclick = (e) => {
  if (!e.target.closest("article")) create(e.clientX, e.clientY);
};
stage.onpointerdown = (e) => {
  if (document.body.classList.contains("list") || e.button || e.target.closest("button") || drag) return;
  const el = e.target.closest("article"),
    c = state.cards.find((c) => c.id === el?.dataset.id);
  drag = { pointer: e.pointerId, x: e.clientX, y: e.clientY, c, el, cam: { ...camera } };
  stage.setPointerCapture(e.pointerId);
};
stage.onpointermove = (e) => {
  const d = drag;
  if (!d || e.pointerId !== d.pointer) return;
  const dx = e.clientX - d.x,
    dy = e.clientY - d.y;
  if (!d.moved && Math.hypot(dx, dy) < 4) return;
  d.moved = true;
  if (!d.c) {
    camera.x = d.cam.x + dx;
    camera.y = d.cam.y + dy;
    transform();
    return;
  }
  d.to = { x: d.c.x + dx / d.cam.z, y: d.c.y + dy / d.cam.z };
  d.el.style.transform = "translate(" + dx / d.cam.z + "px," + dy / d.cam.z + "px)";
  d.el.style.zIndex = 2;
};
stage.onpointercancel = stage.onpointerup = (e) => {
  const d = drag;
  if (!d || e.pointerId !== d.pointer) return;
  drag = null;
  if (e.type === "pointercancel") render();
  else if (d.c && d.moved)
    commit({ op: "move", id: d.c.id, rev: d.c.rev, ...d.to }).catch((err) => {
      render();
      error(err);
    });
  else if (d.c) edit(d.c);
  if (again) {
    again = false;
    refresh();
  }
};
function reset() {
  tasks = false;
  $("#filter").setAttribute("aria-pressed", "false");
  $("#search").value = "";
  render();
  fit();
}
$("#fit").onclick = fit;
$("#plus").onclick = () => zoom(1.22);
$("#minus").onclick = () => zoom(1 / 1.22);
$("#filter").onclick = (e) => {
  tasks = !tasks;
  e.currentTarget.setAttribute("aria-pressed", tasks);
  render();
  fit();
};
$("#search").oninput = () => {
  render();
  fit();
};
$("#start").onclick = () => (state.cards.length ? reset() : add());
$("#add").onclick = add;
$("#notice").onclick = refresh;
let manual = false;
function mode(list) {
  document.body.classList.toggle("list", list);
  $("#mode").textContent = list ? "Canvas" : "List";
  if (!list) {
    stage.scrollTo(0, 0);
    fit();
  }
}
$("#mode").onclick = () => {
  manual = true;
  mode(!document.body.classList.contains("list"));
};
mode(innerWidth < 550);
window.onresize = () => {
  if (!manual) mode(innerWidth < 550);
  fit();
};
window.onkeydown = (e) => {
  if (editor.open || e.metaKey || e.ctrlKey || e.target.matches("input,textarea")) return;
  if (e.key === "n") {
    e.preventDefault();
    add();
  }
  if (e.key === "f") fit();
  if (e.key === "/") {
    e.preventDefault();
    $("#search").focus();
  }
};
app?.subscribe("pins.changed", refresh);
setInterval(() => {
  if (!document.hidden) refresh();
}, 8000);
refresh();
