// {{name}} panel stub: asks the {{role}} role through the panel bridge (no network here) and shows
// each target's result or error. Replace the rendering with a table for your tool's output.
(function () {
  "use strict";
  var $ = function (id) { return document.getElementById(id); };
  var out = $("out"), summary = $("summary"), empty = $("empty");

  function el(tag, cls, text) {
    var e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text !== undefined) e.textContent = text;
    return e;
  }

  function draw(r) {
    out.textContent = "";
    var n = (r.items || []).length, bad = (r.errors || []).length;
    summary.textContent = n + " ok" + (bad ? " · " + bad + " failed" : "") + (r.node ? " · from " + r.node : "");
    empty.hidden = (r.targets || []).length > 0;
    (r.items || []).forEach(function (it) {
      var s = el("section");
      s.appendChild(el("h2", null, it.target));
      s.appendChild(el("pre", null, typeof it.value === "string" ? it.value : JSON.stringify(it.value, null, 2)));
      out.appendChild(s);
    });
    (r.errors || []).forEach(function (e) {
      var s = el("section");
      s.appendChild(el("h2", null, e.target));
      s.appendChild(el("p", "err", e.message));
      out.appendChild(s);
    });
  }

  function fail(e) {
    summary.textContent = "";
    out.textContent = "";
    out.appendChild(el("p", "err", e && e.code === "not_found" ? "The {{role}} role isn't running yet: install the app and label a machine {{name}}." : (e && e.message) || String(e)));
  }

  function load(refresh) {
    if (!window.mmux || !mmux.app) return fail({ message: "The mmux panel bridge is missing." });
    mmux.app.request("{{role}}", "{{name}}.list", refresh ? { refresh: true } : {}, { timeout: 45000 }).then(draw, fail);
  }

  function theme(t) {
    if (!t || typeof t !== "object") return;
    Object.keys(t).forEach(function (k) {
      if (typeof t[k] === "string") document.documentElement.style.setProperty(k.indexOf("--") === 0 ? k : "--mmux-" + k, t[k]);
    });
  }

  $("refresh").addEventListener("click", function () { load(true); });
  window.addEventListener("mmux:theme", function (ev) { theme((ev && ev.detail) || (window.mmux && mmux.app && mmux.app.theme)); });
  if (window.mmux && mmux.app) theme(mmux.app.theme);
  load(false);
  setInterval(load, 60000);
})();
