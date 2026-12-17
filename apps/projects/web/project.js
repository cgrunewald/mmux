// The page of the project this workspace works on. Open it as a pane in a workspace
// (`open app:projects/project --split right`): it follows the machine of the workspace's focused
// terminal. That machine works on one project at a time; this page shows it, lets you point the
// machine at another one, and starts agents there (they get the project's tools).
(function () {
  "use strict";
  var P = window.Projects, el = P.el;
  var where = document.getElementById("where"), page = document.getElementById("page"), error = document.getElementById("error");
  var ctx = null;
  P.theme();

  function fail(e) { error.hidden = false; error.textContent = P.why(e); }
  function ok() { error.hidden = true; }

  /** The hub's machine row for the workspace's machine (the Mac's own panes are `local`). */
  function machineOf(list, node) {
    var m = list.machines.filter(function (x) { return x.node === node; })[0];
    if (!m && node === "local") m = list.machines.filter(function (x) { return x.node === "mac"; })[0];
    return m || null;
  }

  function set(d) { return P.ask("projects.machine.set", d).then(function () { load(true); }, fail); }

  function head(list, m, node) {
    where.textContent = "";
    if (ctx && ctx.workspace) where.appendChild(el("span", null, "Workspace " + (ctx.workspace.name || ctx.workspace.index || ctx.workspace.id)));
    where.appendChild(el("span", null, "·"));
    var b = where.appendChild(el("span"));
    b.appendChild(el("strong", null, m ? m.node : node));
    b.appendChild(document.createTextNode(m && m.enabled ? " works on" : ""));
    if (m && m.enabled) {
      var sel = where.appendChild(el("select"));
      sel.setAttribute("aria-label", "Point " + m.node + " at another project");
      var none = sel.appendChild(el("option", null, "— no project —"));
      none.value = "";
      list.projects.forEach(function (p) { var o = sel.appendChild(el("option", null, p.title)); o.value = p.id; });
      sel.value = m.project || "";
      sel.addEventListener("change", function () { set({ node: m.node, project: sel.value || null }); });
    }
  }

  function picker(list, m) {
    page.appendChild(el("h1", null, "What should " + m.node + " work on?"));
    page.appendChild(el("p", "muted", "A machine works on one project at a time. Its agents get the project's brief and write their updates, follow-ups and todos into it."));
    var box = page.appendChild(el("div", "pick"));
    list.projects.filter(function (p) { return p.status !== "done" && p.status !== "dropped"; }).forEach(function (p) {
      var b = box.appendChild(el("button"));
      b.appendChild(el("span", "grow", p.title));
      b.appendChild(el("span", "chip " + p.status, p.status));
      b.appendChild(el("span", "chip " + p.priority, p.priority));
      if (p.machines.length) b.appendChild(el("span", "small muted", "also on " + p.machines.join(", ")));
      b.addEventListener("click", function () { set({ node: m.node, project: p.id }); });
    });
    var f = page.appendChild(el("form", "row card"));
    var t = f.appendChild(el("input", "grow"));
    t.type = "text";
    t.placeholder = "Or a new project: its title";
    f.appendChild(el("button", "primary", "Create and work on it"));
    f.addEventListener("submit", function (ev) {
      ev.preventDefault();
      if (!t.value.trim()) return;
      P.ask("projects.create", { title: t.value, status: "active" }).then(function (p) { return set({ node: m.node, project: p.id }); }, fail);
    });
  }

  function load(force) {
    if (!force && P.editing(page)) return Promise.resolve();
    var node = ctx && ctx.pane ? ctx.pane.node : null;
    return P.ask("projects.list", {}).then(function (list) {
      ok();
      if (!force && P.editing(page)) return;
      page.textContent = "";
      if (!node) {
        where.textContent = "No terminal in this workspace";
        page.appendChild(el("p", "empty", "Focus a terminal in this workspace: this page shows the project of the machine it runs on."));
        return;
      }
      var m = machineOf(list, node);
      head(list, m, node);
      if (!m) {
        page.appendChild(el("p", "empty", node + " has no projects desk yet: the app's desk runs on every machine once it is installed there (mmux apps status projects)."));
        return;
      }
      if (!m.enabled) {
        var c = page.appendChild(el("div", "card"));
        c.appendChild(el("p", null, m.node + " isn't a project machine. Turn it on to point this workspace at a project: its agents then work on that project and write to it."));
        var b = c.appendChild(el("button", "primary", "Use " + m.node + " for projects"));
        b.addEventListener("click", function () { set({ node: m.node, enabled: true }); });
        return;
      }
      if (!m.project) return picker(list, m);
      return P.ask("projects.get", { id: m.project }).then(function (p) {
        if (!force && P.editing(page)) return;
        P.drawProject(page, p, { node: m.node, onChanged: function () { load(true); }, error: fail });
        document.title = p.title;
      });
    }, fail);
  }

  if (window.mmux && mmux.app && mmux.app.onContext) {
    mmux.app.onContext(function (c) { var before = ctx && ctx.pane && ctx.pane.node; ctx = c; load(before !== (c && c.pane && c.pane.node)); });
  } else if (window.mmux && mmux.app && mmux.app.context) {
    mmux.app.context().then(function (c) { ctx = c; load(true); }, fail);
  }
  P.live(function () { return load(false); }, 10000);
})();
