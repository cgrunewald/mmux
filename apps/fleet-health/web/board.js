// fleet-health panel: the board's rows as a table, through the panel bridge
// (harness/apps/CONTRACTS.md §12.2): mmux.app.request('board', 'health.get') every 5 s, on
// "mmux:theme", and on Refresh (which also asks every reporter for a report now).
// No network, no external assets: everything is in this bundle.
(function () {
  "use strict";
  var EVERY_MS = 5000;
  var $ = function (id) { return document.getElementById(id); };
  var table = $("table"), rows = $("rows"), summary = $("summary"), empty = $("empty"), error = $("error"), refresh = $("refresh");
  var timer = null;
  var inflight = false;

  function el(tag, cls, text) {
    var e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text !== undefined) e.textContent = text;
    return e;
  }

  function bytes(n) {
    if (typeof n !== "number") return "–";
    var u = ["B", "KB", "MB", "GB", "TB", "PB"], i = 0;
    while (n >= 1000 && i < u.length - 1) { n /= 1000; i++; }
    return (n >= 100 || i === 0 ? Math.round(n) : n.toFixed(1)) + " " + u[i];
  }

  function ago(ms) {
    var s = Math.round(ms / 1000);
    if (s < 60) return s + " s ago";
    if (s < 3600) return Math.round(s / 60) + " min ago";
    return Math.round(s / 3600) + " h ago";
  }

  function duration(s) {
    if (typeof s !== "number") return "–";
    if (s < 3600) return Math.round(s / 60) + " min";
    if (s < 86400) return Math.round(s / 3600) + " h";
    return Math.round(s / 86400) + " d";
  }

  /** A number cell with a small bar (`frac` 0..1); warn ≥ 0.8, full ≥ 0.95. */
  function barCell(text, frac, sub) {
    var td = el("td", "n", text);
    if (sub) td.appendChild(el("span", "sub", " " + sub));
    if (typeof frac === "number" && isFinite(frac)) {
      var bar = el("span", "bar");
      var f = Math.max(0, Math.min(1, frac));
      var i = el("i", f >= 0.95 ? "full" : f >= 0.8 ? "hi" : "");
      if (f >= 0.8) td.className = "n " + (f >= 0.95 ? "full" : "hi"); // f43: the number carries the warning when the bar is hidden (narrow panel)
      i.style.width = Math.round(f * 100) + "%";
      bar.appendChild(i);
      td.appendChild(bar);
    }
    return td;
  }

  function draw(g) {
    var list = (g && g.rows) || [];
    summary.textContent = (g && g.summary) || "";
    summary.className = list.some(function (r) { return r.stale; }) ? "stale" : "";
    error.hidden = true;
    empty.hidden = list.length > 0;
    table.hidden = list.length === 0;
    rows.textContent = "";
    list.forEach(function (r) {
      var tr = el("tr", r.stale ? "stale" : "");
      tr.id = "node-" + r.node;
      tr.tabIndex = 0;
      tr.appendChild(el("td", "node", r.node));
      var st = el("td");
      var s = el("span", "state");
      s.appendChild(el("span", "dot"));
      s.appendChild(el("span", null, r.stale ? "Stale" : "Up"));
      st.appendChild(s);
      tr.appendChild(st);
      var load = r.load && typeof r.load[0] === "number" ? r.load[0] : null;
      tr.appendChild(barCell(load === null ? "–" : load.toFixed(2), load !== null && r.cpus ? load / r.cpus : null, r.cpus ? "/ " + r.cpus : ""));
      var used = typeof r.mem_total === "number" && typeof r.mem_free === "number" ? r.mem_total - r.mem_free : null;
      tr.appendChild(barCell(used === null ? "–" : Math.round((used / r.mem_total) * 100) + "%", used === null ? null : used / r.mem_total, used === null ? "" : "of " + bytes(r.mem_total)));
      var full = typeof r.disk_total === "number" && typeof r.disk_free === "number" && r.disk_total > 0 ? 1 - r.disk_free / r.disk_total : null;
      tr.appendChild(barCell(bytes(r.disk_free), full, ""));
      tr.appendChild(el("td", "n wide", duration(r.uptime_s)));
      tr.appendChild(el("td", "n age", ago(r.age_ms || 0)));
      // f43: each cell names its column, for the narrow (card) layout where the header row is hidden
      var heads = table.querySelectorAll("thead th");
      Array.prototype.forEach.call(tr.children, function (td, i) { if (heads[i]) td.setAttribute("data-label", heads[i].textContent); });
      rows.appendChild(tr);
    });
  }

  function fail(e) {
    var code = e && e.code ? e.code : "";
    var why = code === "not_found" ? "The board isn't running on any machine yet." :
      code === "relay_down" ? "The board's machine can't be reached right now." :
      code === "timeout" ? "The board didn't answer in time." :
      (e && e.message) || String(e);
    error.textContent = why + " Retrying every " + EVERY_MS / 1000 + " s.";
    error.hidden = false;
    if (!rows.firstChild) summary.textContent = "";
  }

  function load(opts) {
    if (!window.mmux || !mmux.app) { fail({ message: "The mmux panel bridge is missing." }); return; }
    if (inflight) return;
    inflight = true;
    var data = opts && opts.refresh ? { refresh: true } : {};
    return mmux.app.request("board", "health.get", data, { timeout: 4000 }).then(draw, fail).then(function () { inflight = false; });
  }

  /** The Mac's theme: a map of CSS variables (`--mmux-bg` or `bg` → --mmux-bg). */
  function applyTheme(t) {
    if (!t || typeof t !== "object") return;
    Object.keys(t).forEach(function (k) {
      var name = k.indexOf("--") === 0 ? k : "--mmux-" + k;
      if (typeof t[k] === "string") document.documentElement.style.setProperty(name, t[k]);
    });
  }

  function schedule() {
    if (timer) clearInterval(timer);
    timer = setInterval(load, EVERY_MS);
  }

  refresh.addEventListener("click", function () {
    refresh.setAttribute("aria-busy", "true");
    // reporters answer the tick within a moment; read again shortly after
    Promise.resolve(load({ refresh: true })).then(function () {
      setTimeout(function () { load(); refresh.removeAttribute("aria-busy"); }, 800);
    });
    schedule();
  });

  window.addEventListener("mmux:theme", function (ev) {
    applyTheme((ev && ev.detail) || (window.mmux && mmux.app && mmux.app.theme));
    load();
  });

  if (window.mmux && mmux.app) applyTheme(mmux.app.theme);
  load();
  schedule();
})();
