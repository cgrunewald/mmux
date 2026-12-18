// Projects overview: what needs you (open questions, follow-ups and blockers across projects, and
// agents waiting for you) with one-click answers; every project at a glance (state, who's on it,
// the last thing that happened, progress, due); the machines and their slots. A project opens
// beside the list (wide) or in its place (narrow). Keys: j/k move, ↩ open, esc close, n new.
(function () {
  "use strict";
  var P = window.Projects, el = P.el;
  var $ = function (id) { return document.getElementById(id); };
  var selected = null, last = null, show = "open";
  P.theme();

  function fail(e) { var x = $("error"); x.hidden = false; x.textContent = P.why(e); if ($("summary").textContent === "Loading…") $("summary").textContent = ""; }
  function ok() { $("error").hidden = true; }

  // ---------------------------------------------------------------- needs you

  function drawInbox(r) {
    var box = $("inbox");
    if (P.editing(box)) return;
    box.textContent = "";
    var items = r.inbox || [];
    $("needs-n").textContent = items.length ? String(items.length) : "";
    if (!items.length) {
      box.appendChild(el("div", "allclear", r.projects.length ? "Nothing needs you. Agents' questions, follow-ups and blockers show up here." : "Nothing yet."));
      return;
    }
    // a waiting agent whose own ask is in the list: its card says only that it waits
    var asking = {};
    items.forEach(function (it) { if (it.type === "ask") asking[P.who(it.by).session] = true; });
    items.forEach(function (it) {
      if (it.type === "agent" && asking[it.session]) it = Object.assign({}, it, { text: "" });
      box.appendChild(P.askCard(it, { project: true, open: open, done: load, error: fail }));
    });
  }

  // ---------------------------------------------------------------- projects

  function lastLine(p) {
    var w = el("div", "plast");
    var a = p.agents.filter(function (x) { return x.state === "working"; })[0] || p.agents[0];
    if (a) w.appendChild(el("span", "dot " + P.agentState(a).cls));
    var l = p.last;
    if (!l) { w.appendChild(el("span", "txt muted", p.agents.length ? P.agentState(a).text + ": nothing journaled yet" : "Nothing journaled yet")); return w; }
    w.appendChild(P.kind(l.kind));
    var who = P.who(l.by);
    w.appendChild(el("span", null, who.you ? "you" : who.name + (who.node ? " on " + who.node : "")));
    w.appendChild(P.when(l.at));
    var text = P.replyTo(l) ? P.replyText(l) : l.text;
    w.appendChild(el("span", "txt", P.plain(text, 300)));
    return w;
  }

  function projectRow(p) {
    var done = p.status === "done" || p.status === "dropped";
    var r = el("div", "prow s-" + p.status + (p.id === selected ? " sel" : "") + (done ? " quiet" : ""));
    r.tabIndex = 0;
    r.setAttribute("role", "listitem");
    r.dataset.id = p.id;
    var m = r.appendChild(el("div", "pmain"));
    var t = m.appendChild(el("div", "ptop"));
    t.appendChild(el("span", "title", p.title));
    if (p.priority === "p0" || p.priority === "p1") t.appendChild(P.prioEl(p.priority));
    (p.tags || []).slice(0, 3).forEach(function (g) { t.appendChild(el("span", "tag", "#" + g)); });
    if (p.summary) m.appendChild(el("div", "psum", p.summary));
    m.appendChild(lastLine(p));
    var s = r.appendChild(el("div", "pside"));
    var top = s.appendChild(el("div", "row"));
    if (p.asks && p.asks.length) { var a = top.appendChild(el("span", "pill asks", p.asks.length + (p.asks.length === 1 ? " ask" : " asks"))); a.title = p.asks.length + " open (in Needs you)"; }
    top.appendChild(P.statusEl(p.status));
    if (p.machines.length) {
      var on = s.appendChild(el("div", "on"));
      p.machines.forEach(function (n) {
        var agents = p.agents.filter(function (x) { return x.node === n; });
        var c = on.appendChild(el("span", "pill"));
        c.appendChild(el("span", "dot " + (agents.length ? P.agentState(agents[0]).cls : "on")));
        c.appendChild(el("span", null, n));
        var d = (p.dirs || []).filter(function (x) { return x.node === n; })[0];
        c.title = (agents.length ? agents.length + " agent" + (agents.length === 1 ? "" : "s") + " · " : "") + (d && d.dir ? P.path(d.dir) : "on " + n);
      });
    }
    var total = p.todos.open + p.todos.done;
    if (total) {
      var pg = s.appendChild(el("div", "prog"));
      pg.title = p.todos.done + " of " + total + " todos done";
      pg.appendChild(el("div", "bar")).appendChild(el("i")).style.width = Math.round(100 * p.todos.done / total) + "%";
      pg.appendChild(el("span", "mono", p.todos.done + "/" + total));
    }
    var due = P.dueEl(p.due, p.status);
    if (due) s.appendChild(due);
    r.addEventListener("click", function () { open(p.id); });
    return r;
  }

  function drawProjects(r) {
    var rows = r.projects.filter(function (p) {
      return show === "all" || (show === "working" ? p.working : p.status !== "done" && p.status !== "dropped");
    });
    $("count").textContent = rows.length + (rows.length !== r.projects.length ? " of " + r.projects.length : "");
    var box = $("projects");
    var focus = document.activeElement && document.activeElement.dataset ? document.activeElement.dataset.id : null;
    box.textContent = "";
    rows.forEach(function (p) { box.appendChild(projectRow(p)); });
    if (focus) { var f = box.querySelector('[data-id="' + focus + '"]'); if (f) f.focus(); }
    if (!rows.length) box.appendChild(el("div", "empty", r.projects.length ? "Nothing to show with this filter." : "No projects yet. New project makes one: a title, and a brief agents read first."));
  }

  // ---------------------------------------------------------------- machines

  function drawMachines(r) {
    var box = $("machines");
    if (box.contains(document.activeElement) && document.activeElement.tagName === "SELECT") return;
    box.textContent = "";
    var en = r.machines.filter(function (m) { return m.enabled; }).length;
    $("mcount").textContent = r.machines.length ? en + " of " + r.machines.length + " on" : "";
    r.machines.slice().sort(function (a, b) { return (b.enabled - a.enabled) || a.node.localeCompare(b.node); }).forEach(function (m) {
      var c = box.appendChild(el("div", "mach " + (m.enabled ? "on" : "off")));
      var h = c.appendChild(el("div", "mhead"));
      var d = h.appendChild(el("span", "dot " + (m.online ? "on" : "away")));
      d.title = m.online ? "online" : "not heard from lately";
      h.appendChild(el("span", "mname", m.node));
      if (m.enabled) h.appendChild(P.slots(m));
      var sw = h.appendChild(el("button", "quiet switch"));
      sw.setAttribute("role", "switch");
      sw.setAttribute("aria-checked", String(m.enabled));
      sw.setAttribute("aria-label", "Use " + m.node + " for projects");
      sw.appendChild(document.createTextNode(m.enabled ? "On" : "Off"));
      sw.appendChild(el("i"));
      sw.title = m.enabled ? "Stop using " + m.node + " for projects (its projects come off it)" : "Use " + m.node + " for projects";
      sw.addEventListener("click", function () { set({ node: m.node, enabled: !m.enabled }); });
      if (!m.enabled) {
        c.appendChild(el("div", "hint", "Not working on projects."));
        return;
      }
      var chips = c.appendChild(el("div", "chips"));
      P.machineChips(chips, r, m, set);
      if (!m.projects.length && !m.free) chips.appendChild(el("span", "hint", "no free slot"));
      var f = c.appendChild(el("div", "mfoot"));
      var working = m.agents.filter(function (a) { return a.state === "working"; }).length;
      var waiting = m.agents.filter(function (a) { return a.state === "blocked" && a.mode !== "human"; }).length;
      f.appendChild(el("span", null, m.agents.length ? m.agents.length + " agent" + (m.agents.length === 1 ? "" : "s") + (working ? " · " + working + " working" : "") : "no agents"));
      if (waiting) f.appendChild(el("span", "warnish", "· " + waiting + " waiting"));
      f.appendChild(el("span", "faint", "· " + (m.capacity && m.capacity.worktrees ? "worktrees" : "one checkout")));
      if (m.hooks) {
        var missing = ["claude", "codex"].filter(function (x) { return !m.hooks[x]; });
        if (missing.length) {
          var hk = f.appendChild(el("span", "warnish", "· hooks: no " + missing.join(", ")));
          hk.title = "So agents you start by hand on " + m.node + " are told about the project, run there: " + missing.map(function (x) { return "mmux agents hooks install " + x; }).join(" ; ");
        }
      }
    });
    if (!r.machines.length) box.appendChild(el("div", "empty", "No machine has checked in yet (the desk role runs on every machine)."));
  }

  function set(d) { P.ask("projects.machine.set", d).then(load, function (e) { fail(e); load(); }); }

  // ---------------------------------------------------------------- the page

  function draw(r) {
    if (!r) return;
    var n = r.working.length, agents = 0, busy = 0;
    r.projects.forEach(function (p) { agents += p.agents.length; busy += p.agents.filter(function (a) { return a.state === "working"; }).length; });
    var s = $("summary");
    s.textContent = "";
    function part(b, rest, cls) { var w = s.appendChild(el("span", cls)); w.appendChild(el("b", null, String(b))); w.appendChild(document.createTextNode(rest)); }
    part(n, "/" + (r.slots || 0) + " slots in use");
    s.appendChild(document.createTextNode("  ·  "));
    part(agents, agents === 1 ? " agent" : " agents");
    if (busy) s.appendChild(document.createTextNode(" (" + busy + " working)"));
    s.appendChild(document.createTextNode("  ·  "));
    part(r.projects.length, " projects");
    if ((r.inbox || []).length) { s.appendChild(document.createTextNode("  ·  ")); s.appendChild(el("span", "need", r.inbox.length + " need" + (r.inbox.length === 1 ? "s" : "") + " you")); }
    drawInbox(r);
    drawProjects(r);
    drawMachines(r);
  }

  function open(id) {
    selected = id;
    document.body.classList.add("detail");
    $("detail").hidden = false;
    draw(last);
    loadDetail(true).then(function () { if (window.innerWidth < 1100) window.scrollTo(0, 0); });
  }
  function close() {
    var was = selected;
    selected = null;
    document.body.classList.remove("detail");
    $("detail").hidden = true;
    $("dbody").textContent = "";
    draw(last);
    var r = was && $("projects").querySelector('[data-id="' + was + '"]');
    if (r) r.focus();
  }
  $("back").addEventListener("click", close);

  function loadDetail(force) {
    var box = $("dbody");
    if (!selected) return Promise.resolve();
    if (!force && P.editing(box)) return Promise.resolve();
    return P.ask("projects.get", { id: selected }).then(function (p) {
      if (!force && P.editing(box)) return;
      P.drawProject(box, p, { node: p.machines[0], onChanged: function () { load(true); }, error: fail });
    }, function (e) { close(); fail(e); });
  }

  function load(force) {
    return P.ask("projects.list", {}).then(function (r) { ok(); P.clock(r.now); last = r; draw(r); return loadDetail(force === true); }, fail);
  }

  // ---------------------------------------------------------------- controls, keys

  Array.prototype.forEach.call($("show").children, function (b) {
    b.addEventListener("click", function () {
      show = b.dataset.v;
      Array.prototype.forEach.call($("show").children, function (x) { x.setAttribute("aria-pressed", String(x === b)); });
      draw(last);
    });
  });
  function newOpen() { $("new").hidden = false; $("new-title").focus(); }
  $("add").addEventListener("click", newOpen);
  $("new-cancel").addEventListener("click", function () { $("new").hidden = true; });
  $("new").addEventListener("submit", function (ev) {
    ev.preventDefault();
    P.ask("projects.create", { title: $("new-title").value, priority: $("new-prio").value, repo: $("new-repo").value, status: "planned", body: $("new-brief").value }).then(function (p) {
      $("new").reset();
      $("new").hidden = true;
      load().then(function () { open(p.id); });
    }, fail);
  });
  document.addEventListener("keydown", function (ev) {
    var t = ev.target;
    if (ev.metaKey || ev.ctrlKey || ev.altKey || /^(INPUT|TEXTAREA|SELECT)$/.test(t.tagName)) return;
    var rows = Array.prototype.slice.call($("projects").querySelectorAll(".prow"));
    var i = rows.indexOf(document.activeElement);
    if (ev.key === "j" || ev.key === "ArrowDown") { if (!rows.length) return; ev.preventDefault(); rows[Math.min(rows.length - 1, i + 1)].focus(); }
    else if (ev.key === "k" || ev.key === "ArrowUp") { if (!rows.length) return; ev.preventDefault(); rows[Math.max(0, i < 0 ? 0 : i - 1)].focus(); }
    else if ((ev.key === "Enter" || ev.key === "o") && i >= 0) { ev.preventDefault(); open(rows[i].dataset.id); }
    else if (ev.key === "Escape" && selected) { ev.preventDefault(); close(); }
    else if (ev.key === "n") { ev.preventDefault(); newOpen(); }
  });
  P.live(function () { return load(false); }, 15000);
})();
