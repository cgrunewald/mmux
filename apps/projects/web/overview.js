// Projects overview: every project (status, which machines work on it and in which dir, latest
// journal line, todos) and every machine (is it a project machine, its slots, its projects, its
// agents). Click a project for its page; the machine table enables machines and adds / removes
// their projects (as many as their slots: per machine settings).
(function () {
  "use strict";
  var P = window.Projects, el = P.el;
  var $ = function (id) { return document.getElementById(id); };
  var selected = null, last = null;
  P.theme();

  function fail(e) { var x = $("error"); x.hidden = false; x.textContent = P.why(e); if ($("summary").textContent === "Loading…") $("summary").textContent = ""; }
  function ok() { $("error").hidden = true; }

  function machineCell(p) {
    if (!p.machines.length) return el("span", "muted", "—");
    var w = el("div");
    (p.dirs && p.dirs.length ? p.dirs : p.machines.map(function (n) { return { node: n }; })).forEach(function (d) {
      var r = w.appendChild(el("div", "row"));
      r.appendChild(el("span", "chip " + (d.error ? "blocked" : "working"), d.node));
      var t = r.appendChild(el("span", "small muted mono dir", d.dir ? d.dir.replace(/^\/(?:Users|home)\/[^/]+/, "~") : d.error ? "no dir" : ""));
      t.title = d.dir || d.error || "";
    });
    if (p.agents.length) w.appendChild(el("span", "small muted", p.agents.length + (p.agents.length === 1 ? " agent" : " agents")));
    return w;
  }

  function drawProjects(r) {
    var show = $("show").value;
    var rows = r.projects.filter(function (p) {
      return show === "all" || (show === "working" ? p.working : p.status !== "done" && p.status !== "dropped");
    });
    $("count").textContent = rows.length + (rows.length !== r.projects.length ? " of " + r.projects.length : "");
    var tb = $("projects");
    tb.textContent = "";
    rows.forEach(function (p) {
      var tr = tb.appendChild(el("tr", "p" + (p.id === selected ? " sel" : "")));
      tr.tabIndex = 0;
      var t = tr.appendChild(el("td", "t"));
      var tl = t.appendChild(el("div", "row"));
      tl.appendChild(el("strong", null, p.title));
      tl.appendChild(el("span", "chip " + p.priority, p.priority));
      (p.tags || []).forEach(function (g) { tl.appendChild(el("span", "small muted", "#" + g)); });
      if (p.summary) t.appendChild(el("div", "small", p.summary));
      if (p.last) {
        var l = t.appendChild(el("div", "last"));
        l.textContent = p.last.kind + " · " + p.last.by + " · " + P.ago(p.last.at) + ": " + p.last.text;
      }
      tr.appendChild(el("td", "nw")).appendChild(el("span", "chip " + p.status, p.status));
      tr.appendChild(el("td", "nw wide muted", p.due || ""));
      tr.appendChild(el("td")).appendChild(machineCell(p));
      tr.appendChild(el("td", "nw wide muted", p.todos.open + " open"));
      function pick() { selected = selected === p.id ? null : p.id; draw(last); loadDetail(); }
      tr.addEventListener("click", pick);
      tr.addEventListener("keydown", function (ev) { if (ev.key === "Enter") pick(); });
    });
    if (!rows.length) {
      var td = tb.appendChild(el("tr")).appendChild(el("td", "empty", r.projects.length ? "Nothing to show with this filter." : "No projects yet. Create one with New project."));
      td.colSpan = 5;
    }
  }

  function drawMachines(r) {
    var tb = $("machines");
    tb.textContent = "";
    r.machines.forEach(function (m) {
      var tr = tb.appendChild(el("tr"));
      var d = tr.appendChild(el("td")).appendChild(el("span", "dot " + (m.online ? "on" : "away")));
      d.title = m.online ? "online" : "not heard from";
      tr.appendChild(el("td", "nw")).appendChild(el("strong", null, m.node));
      var en = el("input");
      en.type = "checkbox";
      en.checked = m.enabled;
      en.setAttribute("aria-label", "Use " + m.node + " for projects");
      en.addEventListener("change", function () { set({ node: m.node, enabled: en.checked }); });
      var lab = tr.appendChild(el("td", "nw")).appendChild(el("label", "row small"));
      lab.appendChild(en);
      lab.appendChild(document.createTextNode(m.enabled ? "on" : "off"));
      // capacity: its own settings (per machine), how to change them on hover
      var cap = tr.appendChild(el("td", "nw small"));
      cap.appendChild(el("div", null, m.enabled ? P.capacityLine(m) : m.slots + " slot" + (m.slots === 1 ? "" : "s") + (m.capacity && m.capacity.worktrees ? " · worktrees" : "")));
      var how = cap.appendChild(el("div", "muted hint", m.capacity && m.capacity.worktrees ? "worktrees in " + (m.capacity.root || "~/.mmux/worktrees").replace(/^\/(?:Users|home)\/[^/]+/, "~") : "no worktrees"));
      cap.title = P.capacityHint(m);
      how.title = cap.title;
      var on = tr.appendChild(el("td")).appendChild(el("div", "row chips"));
      if (!m.enabled) on.appendChild(el("span", "muted small", "enable it first"));
      else {
        P.machineChips(on, r, m, set);
        if (!m.projects.length && !m.free) on.appendChild(el("span", "muted small", "no slot"));
      }
      var ag = tr.appendChild(el("td", "wide small"));
      if (!m.agents.length) ag.appendChild(el("span", "muted", m.enabled ? "none" : ""));
      m.agents.forEach(function (a) {
        var c = ag.appendChild(el("span", "chip " + (a.mode === "human" ? "human" : a.state === "working" ? "working" : a.state === "blocked" ? "blocked" : ""), (a.harness || "agent") + " " + (a.mode === "human" ? "· you" : a.state)));
        c.style.marginRight = "4px";
      });
      // agents you start by hand learn about the project from the SessionStart hooks
      if (m.enabled && m.hooks) {
        var missing = ["claude", "codex"].filter(function (h) { return !m.hooks[h]; });
        var hl = ag.appendChild(el("div", "small muted"));
        hl.textContent = missing.length ? "hooks missing: " + missing.join(", ") : "hooks: claude, codex";
        hl.title = missing.length ? "So agents you start by hand on " + m.node + " are told about the project, run there: " + missing.map(function (h) { return "mmux agents hooks install " + h; }).join(" ; ") : "Agents you start on " + m.node + " are told about the project when they start";
      }
    });
    if (!r.machines.length) {
      var td = tb.appendChild(el("tr")).appendChild(el("td", "empty", "No machine has checked in yet (the desk role runs on every machine)."));
      td.colSpan = 6;
    }
  }

  function set(d) { P.ask("projects.machine.set", d).then(load, function (e) { fail(e); load(); }); }

  function draw(r) {
    if (!r) return;
    var n = r.working.length, en = r.machines.filter(function (m) { return m.enabled; }).length;
    $("summary").textContent = n + " of " + (r.slots || 0) + " slots worked on · " + r.projects.length + " projects · " + en + " of " + r.machines.length + " machines on projects";
    drawProjects(r);
    drawMachines(r);
  }

  function loadDetail(force) {
    var box = $("detail");
    if (!selected) { box.hidden = true; box.textContent = ""; return Promise.resolve(); }
    if (!force && P.editing(box)) return Promise.resolve();
    return P.ask("projects.get", { id: selected }).then(function (p) {
      box.hidden = false;
      P.drawProject(box, p, { node: p.machines[0], onChanged: load, error: fail });
    }, function (e) { selected = null; box.hidden = true; fail(e); });
  }

  function load(force) {
    return P.ask("projects.list", {}).then(function (r) { ok(); last = r; draw(r); return loadDetail(force === true); }, fail);
  }

  $("show").addEventListener("change", function () { draw(last); });
  $("add").addEventListener("click", function () { $("new").classList.add("open"); $("new-title").focus(); });
  $("new-cancel").addEventListener("click", function () { $("new").classList.remove("open"); });
  $("new").addEventListener("submit", function (ev) {
    ev.preventDefault();
    P.ask("projects.create", { title: $("new-title").value, priority: $("new-prio").value, repo: $("new-repo").value, status: "planned" }).then(function (p) {
      $("new").reset();
      $("new").classList.remove("open");
      selected = p.id;
      load();
    }, fail);
  });
  P.live(function () { return load(false); }, 15000);
})();
