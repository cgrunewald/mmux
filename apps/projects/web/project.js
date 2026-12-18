// The page of the project this workspace works on. Open it as a pane in a workspace
// (`open app:projects/project --split right`): it follows the workspace's focused terminal. Its
// machine (`ctx.pane.node`) works on as many projects as it has slots, each in its own dir (a git
// worktree, or the repo with one slot); the page shows the project whose dir the terminal is in
// (`ctx.worktree.path`), else the machine's only project, else the machine's projects to pick
// from ("cd there to work on it"). It also adds and removes the machine's projects and starts
// agents there (they get the project's tools).
(function () {
  "use strict";
  var P = window.Projects, el = P.el;
  var where = document.getElementById("where"), page = document.getElementById("page"), error = document.getElementById("error");
  var ctx = null, chosen = null; // chosen: a project picked from the list (the terminal is in none of them)
  P.theme();

  function fail(e) { error.hidden = false; error.textContent = P.why(e); }
  function ok() { error.hidden = true; }

  /** The hub's machine row for the workspace's machine (the Mac's own panes are `local`). */
  function machineOf(list, node) {
    var m = list.machines.filter(function (x) { return x.node === node; })[0];
    if (!m && node === "local") m = list.machines.filter(function (x) { return x.node === "mac"; })[0];
    return m || null;
  }

  /** The machine's project whose dir holds the focused terminal's worktree, else its only one. */
  function projectHere(m) {
    var wt = ctx && ctx.worktree;
    var path = wt && wt.path && (!wt.node || wt.node === m.node || (wt.node === "local" && m.node === "mac")) ? wt.path : null;
    var best = null, len = -1;
    if (path) {
      m.projects.forEach(function (id) {
        var d = m.dirs[id] && m.dirs[id].dir;
        if (d && P.under(path, d) && d.length > len) { best = id; len = d.length; }
      });
    }
    if (best) return { id: best, how: "dir" };
    if (m.projects.length === 1) return { id: m.projects[0], how: "only" };
    if (chosen && m.projects.indexOf(chosen) >= 0) return { id: chosen, how: "chosen" };
    return null;
  }

  function set(d) { return P.ask("projects.machine.set", d).then(function () { load(true); }, function (e) { fail(e); load(true); }); }

  function head(list, m, node, here) {
    where.textContent = "";
    if (ctx && ctx.workspace) where.appendChild(el("span", null, "Workspace " + (ctx.workspace.name || ctx.workspace.index || ctx.workspace.id)));
    where.appendChild(el("span", "sep", "/"));
    var b = where.appendChild(el("span", "mach"));
    b.appendChild(el("span", "dot " + (m && m.online ? "on" : "away")));
    b.appendChild(document.createTextNode(m ? m.node : node));
    if (!m || !m.enabled) return;
    where.appendChild(P.slots(m));
    // the machine's projects: the one shown, the others (click: show it), × takes one off, + adds
    var mine = where.appendChild(el("span", "mine"));
    P.machineChips(mine, list, m, set);
    Array.prototype.forEach.call(mine.querySelectorAll(".pill.pj"), function (c, i) {
      var id = m.projects[i];
      var t = c.firstChild;
      var cur = !!here && here.id === id;
      c.setAttribute("aria-current", String(cur));
      if (cur) return;
      t.style.cursor = "pointer";
      t.title = "Show its page";
      t.addEventListener("click", function () { chosen = id; load(true); });
    });
  }

  /** The machine's projects to choose from (the terminal is in none of their dirs), plus "add". */
  function choose(list, m) {
    var free = m.free > 0;
    var intro = page.appendChild(el("div", "intro"));
    intro.appendChild(el("h1", null, m.projects.length ? m.node + " works on " + m.projects.length + " projects" : "What should " + m.node + " work on?"));
    intro.appendChild(el("p", null, m.projects.length
      ? "Each has its own dir on " + m.node + ". This terminal is in none of them: cd into one to work on it (agents started there get its brief and tools), or pick one to see its page."
      : "Point this machine at a project. Agents working here get the project's brief and tools, and write their updates, follow-ups and todos back into it."));
    var box = page.appendChild(el("div", "pick"));
    m.projects.forEach(function (id) {
      var p = list.projects.filter(function (x) { return x.id === id; })[0];
      var d = m.dirs[id] || {};
      var b = box.appendChild(el("button"));
      b.appendChild(el("span", "t", p ? p.title : id));
      b.appendChild(el("span", "s mono", d.dir ? "cd " + P.path(d.dir) : d.error ? "no dir: " + d.error : "no dir yet"));
      var r = b.appendChild(el("span", "r"));
      if (p) r.appendChild(P.statusEl(p.status));
      b.addEventListener("click", function () { chosen = id; load(true); });
    });
    if (!free) {
      if (m.projects.length) page.appendChild(el("p", "hint", "All " + m.slots + " of " + m.node + "'s slots are taken. " + P.capacityHint(m)));
      return;
    }
    page.appendChild(el("h2", "sec", m.projects.length ? "Add a project (" + m.free + " slot" + (m.free === 1 ? "" : "s") + " free)" : "Pick a project"));
    var add = page.appendChild(el("div", "pick"));
    list.projects.filter(function (p) { return m.projects.indexOf(p.id) < 0 && p.status !== "done" && p.status !== "dropped"; }).forEach(function (p) {
      var b = add.appendChild(el("button"));
      b.appendChild(el("span", "t", p.title));
      b.appendChild(el("span", "s", p.summary || (p.machines.length ? "also on " + p.machines.join(", ") : "not on a machine")));
      var r = b.appendChild(el("span", "r"));
      if (p.priority === "p0" || p.priority === "p1") r.appendChild(P.prioEl(p.priority));
      r.appendChild(P.statusEl(p.status));
      b.addEventListener("click", function () { set({ node: m.node, add: p.id }); });
    });
    var f = page.appendChild(el("form", "newone"));
    var t = f.appendChild(el("input"));
    t.type = "text";
    t.placeholder = "Or a new project: its title";
    t.setAttribute("aria-label", "New project title");
    f.appendChild(el("button", "primary", "Create and work on it"));
    f.addEventListener("submit", function (ev) {
      ev.preventDefault();
      if (!t.value.trim()) return;
      P.ask("projects.create", { title: t.value, status: "active" }).then(function (p) { return set({ node: m.node, add: p.id }); }, fail);
    });
  }

  function load(force) {
    if (!force && P.editing(page)) return Promise.resolve();
    var node = ctx && ctx.pane ? ctx.pane.node : null;
    return P.ask("projects.list", {}).then(function (list) {
      ok();
      P.clock(list.now);
      if (!force && P.editing(page)) return;
      page.textContent = "";
      if (!node) {
        where.textContent = "No terminal in this workspace";
        page.appendChild(el("p", "empty", "Focus a terminal in this workspace: this page shows the project it works on."));
        return;
      }
      var m = machineOf(list, node);
      var here = m && m.enabled ? projectHere(m) : null;
      head(list, m, node, here);
      if (!m) {
        page.appendChild(el("p", "empty", node + " has no projects desk yet: the app's desk runs on every machine once it is installed there (mmux apps status projects)."));
        return;
      }
      if (!m.enabled) {
        var c = page.appendChild(el("div", "intro"));
        c.appendChild(el("h1", null, m.node + " isn't working on projects"));
        c.appendChild(el("p", null, "Turn it on to point this workspace at a project. Agents on " + m.node + " then get the project's brief and tools, and write their updates, follow-ups and todos into it; you answer them here."));
        var b = c.appendChild(el("button", "primary", "Use " + m.node + " for projects"));
        b.addEventListener("click", function () { set({ node: m.node, enabled: true }); });
        return;
      }
      if (!here) return choose(list, m);
      return P.ask("projects.get", { id: here.id }).then(function (p) {
        if (!force && P.editing(page)) return;
        var box = page.appendChild(el("div"));
        P.drawProject(box, p, { node: m.node, onChanged: function () { load(true); }, error: fail });
        document.title = p.title;
      });
    }, fail);
  }

  if (window.mmux && mmux.app && mmux.app.onContext) {
    mmux.app.onContext(function (c) {
      var key = function (x) { return x ? [x.pane && x.pane.node, x.worktree && x.worktree.path].join("\n") : ""; };
      var moved = key(ctx) !== key(c);
      ctx = c;
      if (moved) chosen = null;
      load(moved);
    });
  } else if (window.mmux && mmux.app && mmux.app.context) {
    mmux.app.context().then(function (c) { ctx = c; load(true); }, fail);
  }
  P.live(function () { return load(false); }, 10000);
})();
