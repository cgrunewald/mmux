// shot-feed panel: `shots.new` signals (talk "cam -> mac") as they come, plus `shots.list` from a cam
// on open; each shot is an <img> whose src is a blob URL of this app (mmux-app://shot-feed/_blob/<id>):
// the Mac's mmuxd fetches the blob from the machine that holds it, checks its hash and caches it.
// No network, no external assets.
(function () {
  "use strict";
  var MAX = 60;
  var $ = function (id) { return document.getElementById(id); };
  var list = $("shots"), empty = $("empty"), error = $("error"), count = $("count");
  var shots = []; // newest first, unique by id

  function blobUrl(id) {
    if (window.mmux && mmux.app && mmux.app.blobs && typeof mmux.app.blobs.url === "function") return mmux.app.blobs.url(id);
    return "mmux-app://" + mmux.app.name + "/_blob/" + id;
  }

  function validId(id) { return typeof id === "string" && /^sha256-[0-9a-f]{64}$/.test(id); }

  function add(s) {
    if (!s || !validId(s.id)) return;
    shots = shots.filter(function (x) { return x.id !== s.id; });
    shots.push({ id: s.id, node: String(s.node || "?"), ts: Number(s.ts) || 0 });
    shots.sort(function (a, b) { return b.ts - a.ts; });
    shots = shots.slice(0, MAX);
  }

  function render() {
    var have = {};
    Array.prototype.forEach.call(list.children, function (li) { have[li.dataset.id] = li; });
    var frag = document.createDocumentFragment();
    shots.forEach(function (s) {
      var li = have[s.id];
      if (!li) {
        li = document.createElement("li");
        li.dataset.id = s.id;
        var img = document.createElement("img");
        img.alt = "Screenshot from " + s.node;
        img.loading = "lazy";
        img.src = blobUrl(s.id);
        var meta = document.createElement("div");
        meta.className = "meta";
        var node = document.createElement("span");
        node.className = "node";
        node.textContent = s.node;
        var t = document.createElement("time");
        var d = new Date(s.ts);
        t.dateTime = d.toISOString();
        t.textContent = d.toLocaleTimeString();
        meta.appendChild(node);
        meta.appendChild(t);
        li.appendChild(img);
        li.appendChild(meta);
      }
      frag.appendChild(li);
    });
    list.textContent = "";
    list.appendChild(frag);
    empty.hidden = shots.length > 0;
    count.textContent = shots.length ? shots.length + " shots" : "";
  }

  function applyTheme(t) {
    if (!t || typeof t !== "object") return;
    Object.keys(t).forEach(function (k) {
      var name = k.indexOf("--") === 0 ? k : "--mmux-" + k;
      if (typeof t[k] === "string") document.documentElement.style.setProperty(name, t[k]);
    });
  }

  window.addEventListener("mmux:theme", function (ev) { applyTheme((ev && ev.detail) || (window.mmux && mmux.app && mmux.app.theme)); });
  if (!(window.mmux && mmux.app)) {
    error.textContent = "This page runs inside an mmux panel.";
    error.hidden = false;
    return;
  }
  applyTheme(mmux.app.theme);
  mmux.app.subscribe("shots.new", function (msg) {
    add((msg && msg.data) || msg);
    render();
  });
  Promise.resolve(mmux.app.request("cam", "shots.list", {}))
    .then(function (r) {
      (Array.isArray(r) ? r : []).forEach(add);
      render();
    })
    .catch(function (e) {
      if (!shots.length) {
        error.textContent = "Could not list shots: " + ((e && e.message) || e);
        error.hidden = false;
      }
    });
  render();
})();
