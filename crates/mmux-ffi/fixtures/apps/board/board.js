// Fixture web panel (harness/apps/CONTRACTS.md §12.2): beads-fleet's board, drawn from the
// fixture reply to `server board.list` through the bridge (`mmux.app.request`).
(function () {
  "use strict";
  var board = document.getElementById("board");
  var error = document.getElementById("error");

  function el(tag, cls, text) {
    var e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text !== undefined) e.textContent = text;
    return e;
  }

  function draw(data) {
    board.textContent = "";
    (data.columns || []).forEach(function (col) {
      var c = el("section", "col");
      c.id = "col-" + col.name;
      var h = el("h2", null, col.name + " ");
      h.appendChild(el("span", null, String((col.items || []).length)));
      c.appendChild(h);
      (col.items || []).forEach(function (it) {
        var card = el("div", "card");
        card.appendChild(el("div", "id", it.id));
        card.appendChild(el("div", "title", it.title));
        if (it.by) card.appendChild(el("div", "by", it.by));
        c.appendChild(card);
      });
      board.appendChild(c);
    });
  }

  function load() {
    if (!window.mmux || !mmux.app) {
      error.hidden = false;
      error.textContent = "mmux bridge missing";
      return;
    }
    mmux.app.request("server", "board.list", {}, { timeout: 5000 }).then(draw, function (e) {
      error.hidden = false;
      error.textContent = (e && e.code ? e.code + ": " : "") + (e && e.message ? e.message : String(e));
    });
  }

  if (window.mmux && mmux.app && mmux.app.subscribe) {
    try { mmux.app.subscribe("beads.*", load); } catch (_) { /* no signals in a fixture */ }
  }
  load();
})();
