// beads-fleet board panel (CONTRACTS §12.2): columns ready / claimed / done from `beads.list`
// on role server, redrawn on every `beads.changed` signal (the server sends one after each
// claim, done, release, note and add) and every 15 s as a fallback. Each card lists the bead's
// agent sessions (found by their `beads-fleet/bead` tag on every worker machine): harness, node,
// state, and "human" while a person has the session. Only the bridge: no network, no assets.
(function () {
  "use strict";
  var COLS = [["ready", "Ready"], ["claimed", "Claimed"], ["done", "Done"]];
  var board = document.getElementById("board");
  var summary = document.getElementById("summary");
  var error = document.getElementById("error");
  var inflight = false;
  var again = false;

  function el(tag, cls, text) {
    var e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text !== undefined) e.textContent = text;
    return e;
  }

  function card(b) {
    var c = el("div", "card");
    c.appendChild(el("div", "id", b.id + (b.attempt > 1 ? " · attempt " + b.attempt : "")));
    c.appendChild(el("div", "title", b.title || b.prompt || ""));
    if (b.node) c.appendChild(el("div", "by", b.node));
    if (b.summary) c.appendChild(el("div", "sum", b.summary));
    var notes = b.notes || [];
    if (notes.length) c.appendChild(el("div", "note", notes[notes.length - 1] + (notes.length > 1 ? " (+" + (notes.length - 1) + ")" : "")));
    (b.sessions || []).forEach(function (s) {
      var human = s.mode === "human" && !s.exited;
      var line = el("div", "ses" + (human ? " human" : "") + (s.exited ? " ended" : ""), s.harness + " · " + s.node + " · " + (s.exited ? "ended" : human ? "human has it" : s.state));
      line.title = s.id;
      c.appendChild(line);
    });
    return c;
  }

  function draw(r) {
    error.hidden = true;
    var rows = (r && r.beads) || [];
    var s = (r && r.stats) || {};
    summary.textContent = (s.ready || 0) + " ready · " + (s.leased || 0) + " claimed · " + (s.done || 0) + " done" + (s.dead ? " · " + s.dead + " dead" : "");
    board.textContent = "";
    COLS.forEach(function (col) {
      var items = rows.filter(function (b) { return col[0] === "done" ? b.state === "done" || b.state === "dead" : b.state === col[0]; });
      var sec = el("section", "col");
      sec.id = "col-" + col[0];
      var h = el("h2", null, col[1] + " ");
      h.appendChild(el("span", null, String(items.length)));
      sec.appendChild(h);
      if (!items.length) sec.appendChild(el("div", "empty", "none"));
      items.slice(0, 200).forEach(function (b) { sec.appendChild(card(b)); });
      board.appendChild(sec);
    });
  }

  function fail(e) {
    error.hidden = false;
    error.textContent = (e && e.code ? e.code + ": " : "") + (e && e.message ? e.message : String(e));
  }

  function load() {
    if (!window.mmux || !mmux.app) return fail({ message: "mmux bridge missing" });
    if (inflight) { again = true; return; }
    inflight = true;
    mmux.app.request("server", "beads.list", {}, { timeout: 5000 }).then(draw, fail).then(function () {
      inflight = false;
      if (again) { again = false; load(); }
    });
  }

  if (window.mmux && mmux.app && mmux.app.subscribe) {
    try { mmux.app.subscribe("beads.changed", load); } catch (e) { fail(e); }
  }
  setInterval(load, 15000);
  load();
})();
