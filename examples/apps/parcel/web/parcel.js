const $ = (q) => document.querySelector(q),
  app = window.mmux?.app;
let items = [],
  active = "",
  loading = false;
const url = (id) => app.blobs.url(id);
function fit() {
  $("#hero").classList.remove("full");
  $("#zoom").textContent = "1:1";
}
function show(id) {
  const next = items.find((p) => p.id === id);
  if (!next) return;
  active = id;
  fit();
  $("#missing").hidden = true;
  $("#image").src = url(id);
  $("#image").alt = next.name;
  $("#name").textContent = next.name;
  $("#source").textContent = next.from;
  $("#size").textContent =
    next.size < 1048576 ? Math.ceil(next.size / 1024) + " KiB" : (next.size / 1048576).toFixed(1) + " MiB";
  $("time").textContent = new Date(next.at).toLocaleString([], {
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  });
  $("code").textContent = id;
  const buttons = [...document.querySelectorAll("#strip button")];
  buttons.forEach((b, i) => {
    const match = b.dataset.id === id;
    b.setAttribute("aria-pressed", match);
    if (match) $("#position").textContent = i + 1 + " / " + buttons.length;
  });
}
function render() {
  $("#count").textContent = items.length + " proofs";
  $("main").hidden = !items.length;
  $("#empty").hidden = !!items.length;
  const from = $("select").value;
  $("select").replaceChildren(
    new Option("All machines", ""),
    ...[...new Set(items.map((x) => x.from))].sort().map((n) => new Option(n, n)),
  );
  $("select").value = from;
  if (!$("select").value) $("select").value = "";
  const list = items.filter((p) => !$("select").value || p.from === $("select").value);
  const prev = document.activeElement.dataset?.id;
  $("#strip").replaceChildren();
  for (const p of list) {
    const b = document.createElement("button"),
      img = document.createElement("img"),
      d = document.createElement("div"),
      label = document.createElement("small");
    img.loading = "lazy";
    img.alt = "";
    img.src = url(p.id);
    b.dataset.id = p.id;
    d.textContent = p.name;
    label.textContent = p.from;
    d.append(label);
    b.append(img, d);
    b.onclick = () => show(p.id);
    $("#strip").append(b);
    if (prev === p.id) b.focus({ preventScroll: true });
  }
  if (list.length) show(list.find((x) => x.id === active)?.id || list[0].id);
}
async function load(force = false) {
  if (loading) return;
  loading = true;
  try {
    const { rows } = await app.request("index", "proof.list", {});
    $("#status").textContent = "";
    if (force || !items.length || JSON.stringify(rows) !== JSON.stringify(items)) {
      items = rows;
      render();
    }
  } catch {
    $("#status").textContent = "Inbox offline. Reconnect and refresh.";
  } finally {
    loading = false;
  }
}
$("#image").onerror = () => {
  $("#missing").hidden = false;
};
$("#refresh").onclick = () => load(true);
$("select").onchange = render;
$("#zoom").onclick = () => {
  $("#zoom").textContent = $("#hero").classList.toggle("full") ? "Fit" : "1:1";
};
app?.subscribe("proof.changed", () => load());
setInterval(() => {
  if (!document.hidden) load();
}, 15000);
load();
