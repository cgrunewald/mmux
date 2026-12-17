// projects panels: shared helpers (bridge calls, theme, a small safe markdown renderer, the
// project page). Only the bridge: no network, no other assets.
(function () {
  "use strict";
  var P = (window.Projects = {});

  P.el = function (tag, cls, text) {
    var e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text !== undefined && text !== null) e.textContent = text;
    return e;
  };
  var el = P.el;

  P.ask = function (topic, data) {
    if (!(window.mmux && mmux.app)) return Promise.reject({ message: "mmux bridge missing" });
    return mmux.app.request("hub", topic, data || {}, { timeout: 20000 });
  };

  P.run = function (cmd) {
    if (!(window.mmux && mmux.app && mmux.app.commands)) return Promise.reject({ message: "commands unavailable" });
    return mmux.app.commands.run(cmd);
  };

  P.why = function (e) {
    var code = e && e.code ? e.code : "";
    if (code === "not_found" && e.origin !== "service") return "The projects hub isn't running on any machine yet.";
    if (code === "timeout") return "The projects hub didn't answer.";
    if (code === "unreachable") return "The projects hub's machine can't be reached right now.";
    return (e && e.message) || "Something went wrong.";
  };

  P.theme = function () {
    function apply(t) {
      if (!t || typeof t !== "object") return;
      Object.keys(t).forEach(function (k) {
        if (typeof t[k] === "string") document.documentElement.style.setProperty(k.indexOf("--") === 0 ? k : "--mmux-" + k, t[k]);
      });
    }
    window.addEventListener("mmux:theme", function (ev) { apply((ev && ev.detail) || (window.mmux && mmux.app && mmux.app.theme)); });
    if (window.mmux && mmux.app) apply(mmux.app.theme);
  };

  /** Redraw on the hub's `projects.changed` (coalesced) and every `every` ms. */
  P.live = function (load, every) {
    var busy = false, again = false;
    function go() {
      if (busy) { again = true; return; }
      busy = true;
      Promise.resolve(load()).catch(function () {}).then(function () {
        busy = false;
        if (again) { again = false; go(); }
      });
    }
    if (window.mmux && mmux.app && mmux.app.subscribe) { try { mmux.app.subscribe("projects.changed", go); } catch (e) { /* polling still works */ } }
    setInterval(go, every || 15000);
    go();
    return go;
  };

  P.ago = function (ms) {
    if (!ms) return "";
    var s = Math.max(0, Math.round((Date.now() - ms) / 1000));
    if (s < 60) return "just now";
    if (s < 3600) return Math.round(s / 60) + " min ago";
    if (s < 86400) return Math.round(s / 3600) + " h ago";
    return new Date(ms).toLocaleDateString(undefined, { month: "short", day: "numeric" });
  };

  // ---------------------------------------------------------------- machines: slots, dirs

  // the same dir under two names on macOS (/tmp is /private/tmp): the desk reports real paths, a
  // terminal's worktree may be either
  function norm(p) { return String(p || "").replace(/\/+$/, "").replace(/^\/private(?=\/(?:tmp|var|etc)(?:\/|$))/, ""); }
  /** `dir` is `path` or one of its parents. */
  P.under = function (path, dir) {
    var a = norm(path), d = norm(dir);
    return !!a && !!d && (a === d || a.indexOf(d + "/") === 0);
  };

  /** "2 of 3 slots · worktrees": the machine's projects and room. */
  P.capacityLine = function (m) {
    return m.projects.length + " of " + m.slots + " slot" + (m.slots === 1 ? "" : "s") + (m.capacity && m.capacity.worktrees ? " · worktrees" : "");
  };

  /** How to change a machine's slots (per machine settings). */
  P.capacityHint = function (m) {
    var how = "the Apps tab → projects → Settings (scope " + m.node + "), or: mmux apps config projects slots=" + Math.max(2, m.slots + 1) + " worktrees=true --on " + m.node;
    if (!(m.capacity && m.capacity.worktrees)) return "Without worktrees a machine works on one project (one checkout). For more, give each project its own git worktree: " + how;
    return "Worktrees in " + (m.capacity.root || "~/.mmux/worktrees") + ". More or fewer slots: " + how;
  };

  /**
   * The machine's projects as chips (× takes one off the machine) and, while a slot is free, an
   * "add" select. `set(data)` sends projects.machine.set.
   */
  P.machineChips = function (box, list, m, set) {
    var title = function (id) { var p = list.projects.filter(function (x) { return x.id === id; })[0]; return p ? p.title : id; };
    m.projects.forEach(function (id) {
      var d = m.dirs && m.dirs[id];
      var c = box.appendChild(el("span", "chip working pj"));
      c.appendChild(el("span", null, title(id)));
      c.title = d && d.dir ? d.dir : d && d.error ? "no working dir: " + d.error : "";
      if (d && d.error) c.className = "chip blocked pj";
      var x = c.appendChild(el("button", "x", "×"));
      x.setAttribute("aria-label", "Take " + title(id) + " off " + m.node);
      x.title = "Take it off " + m.node + " (its worktree stays)";
      x.addEventListener("click", function (ev) { ev.stopPropagation(); set({ node: m.node, remove: id }); });
    });
    if (!m.enabled || m.free <= 0) return;
    var sel = box.appendChild(el("select"));
    sel.setAttribute("aria-label", "Add a project to " + m.node);
    var none = sel.appendChild(el("option", null, m.projects.length ? "+ add (" + m.free + " free)" : "— pick a project —"));
    none.value = "";
    list.projects.filter(function (p) { return m.projects.indexOf(p.id) < 0 && p.status !== "done" && p.status !== "dropped"; }).forEach(function (p) {
      var o = sel.appendChild(el("option", null, p.title));
      o.value = p.id;
    });
    sel.addEventListener("change", function () { if (sel.value) set({ node: m.node, add: sel.value }); });
  };

  // ---------------------------------------------------------------- markdown (escaped; no HTML, no links followed)

  function inline(text, parent) {
    var re = /(`[^`]+`)|(\*\*[^*]+\*\*)|(\*[^*\s][^*]*\*|_[^_\s][^_]*_)|(\[[^\]]+\]\([^)\s]+\))/g;
    var last = 0, m;
    while ((m = re.exec(text))) {
      if (m.index > last) parent.appendChild(document.createTextNode(text.slice(last, m.index)));
      var t = m[0];
      if (m[1]) parent.appendChild(el("code", null, t.slice(1, -1)));
      else if (m[2]) inline(t.slice(2, -2), parent.appendChild(el("strong")));
      else if (m[3]) inline(t.slice(1, -1), parent.appendChild(el("em")));
      else {
        var a = /\[([^\]]+)\]\(([^)\s]+)\)/.exec(t);
        var u = el("u", null, a[1]);
        u.title = a[2];
        parent.appendChild(u);
      }
      last = re.lastIndex;
    }
    if (last < text.length) parent.appendChild(document.createTextNode(text.slice(last)));
  }

  P.md = function (src, into) {
    var root = into || el("div", "md");
    var lines = String(src || "").replace(/\r\n/g, "\n").split("\n");
    var i = 0, para = [], list = null;
    function flush() {
      if (para.length) { inline(para.join(" "), root.appendChild(el("p"))); para = []; }
    }
    while (i < lines.length) {
      var l = lines[i];
      var fence = /^```/.test(l);
      if (fence) {
        flush(); list = null;
        var code = [];
        i++;
        while (i < lines.length && !/^```/.test(lines[i])) code.push(lines[i++]);
        i++;
        root.appendChild(el("pre")).appendChild(el("code", null, code.join("\n")));
        continue;
      }
      var h = /^(#{1,6})\s+(.*)$/.exec(l);
      var li = /^\s*(?:[-*+]|\d+[.)])\s+(.*)$/.exec(l);
      var q = /^>\s?(.*)$/.exec(l);
      if (h) { flush(); list = null; inline(h[2], root.appendChild(el("h" + Math.min(6, h[1].length + 2)))); }
      else if (li) {
        flush();
        if (!list) list = root.appendChild(el(/^\s*\d/.test(l) ? "ol" : "ul"));
        var item = list.appendChild(el("li"));
        var task = /^\[( |x|X)\]\s+(.*)$/.exec(li[1]);
        if (task) { item.className = "task"; item.appendChild(document.createTextNode(task[1] === " " ? "☐ " : "☑ ")); inline(task[2], item); }
        else inline(li[1], item);
      }
      else if (q) { flush(); list = null; inline(q[1], root.appendChild(el("blockquote"))); }
      else if (!l.trim()) { flush(); list = null; }
      else { list = null; para.push(l.trim()); }
      i++;
    }
    flush();
    return root;
  };

  /** Someone is typing in `root` (an open notes editor, or a text field with text in it): don't redraw under them. */
  P.editing = function (root) {
    if (root.querySelector("textarea")) return true;
    var a = document.activeElement;
    return !!(a && root.contains(a) && a.tagName === "INPUT" && (a.type === "text" || a.type === "date") && a.value);
  };

  // ---------------------------------------------------------------- the project page

  var STATUSES = ["idea", "planned", "active", "paused", "blocked", "done", "dropped"];
  var PRIORITIES = ["p0", "p1", "p2", "p3"];
  P.STATUSES = STATUSES;

  function select(options, value, onChange, label) {
    var s = el("select");
    s.setAttribute("aria-label", label);
    options.forEach(function (o) { var op = el("option", null, o); op.value = o; s.appendChild(op); });
    s.value = value;
    s.addEventListener("change", function () { onChange(s.value); });
    return s;
  }

  function field(label, input) {
    var w = el("label", "row small muted");
    w.appendChild(document.createTextNode(label));
    w.appendChild(input);
    return w;
  }

  /** Click (or Enter) on `node` swaps it for a text field; Enter saves, Esc / blur cancels. */
  function inlineEdit(node, value, onSave, label) {
    node.tabIndex = 0;
    node.title = "Click to edit";
    node.style.cursor = "text";
    function open() {
      var i = el("input", node.className);
      i.type = "text";
      i.value = value || "";
      i.setAttribute("aria-label", label);
      i.style.width = "100%";
      var done = false;
      function close(save) {
        if (done) return;
        done = true;
        if (save && i.value.trim() !== (value || "")) onSave(i.value.trim());
        else i.replaceWith(node);
      }
      i.addEventListener("keydown", function (ev) {
        if (ev.key === "Enter") close(true);
        if (ev.key === "Escape") close(false);
      });
      i.addEventListener("blur", function () { close(false); });
      node.replaceWith(i);
      i.focus();
      i.select();
    }
    node.addEventListener("click", open);
    node.addEventListener("keydown", function (ev) { if (ev.key === "Enter") open(); });
  }

  function agentLine(a, canShow, fail) {
    var r = el("div", "row");
    var human = a.mode === "human";
    r.appendChild(el("span", "chip " + (human ? "human" : a.state === "working" ? "working" : a.state === "blocked" ? "blocked" : ""), human ? "you have it" : a.state || "?"));
    r.appendChild(el("span", null, (a.harness || "agent") + " on " + a.node));
    r.appendChild(el("span", "muted small", a.started_by === "app" ? "started here" : "started by hand"));
    if (canShow && a.pane) {
      var b = el("button", "link", "Show");
      b.title = "Open this agent's pane in this workspace";
      b.addEventListener("click", function () { P.run("agents attach " + a.id).catch(fail); });
      r.appendChild(b);
    }
    return r;
  }

  /**
   * Draw project `p` (projects.get) into `root`. `opts`: {node: the machine this page belongs to
   * (agents start there), onChanged()}.
   */
  P.drawProject = function (root, p, opts) {
    opts = opts || {};
    var changed = opts.onChanged || function () {};
    var err = opts.error || function () {};
    function save(patch) { return P.ask("projects.update", Object.assign({ id: p.id }, patch)).then(function () { changed(true); }, err); }
    root.textContent = "";

    // title + metadata
    var head = root.appendChild(el("header"));
    var title = head.appendChild(el("h1", "grow", p.title));
    inlineEdit(title, p.title, function (t) { if (t) save({ title: t }); }, "Project title");
    head.appendChild(el("span", "chip " + (p.working ? "working" : ""), p.working ? "being worked on · " + p.machines.join(", ") : "not being worked on"));
    // where: each machine's working dir for it (its worktree, or the repo)
    (p.dirs || []).forEach(function (d) {
      var w = root.appendChild(el("div", "small muted where"));
      w.appendChild(el("strong", null, d.node + " "));
      w.appendChild(el("span", d.dir ? "mono" : "", d.dir ? d.dir : d.error ? "no working dir: " + d.error : "in any dir (one project on this machine)"));
    });
    var meta = root.appendChild(el("div", "row"));
    meta.style.marginTop = "8px";
    meta.appendChild(field("Status", select(STATUSES, p.status, function (v) { save({ status: v }); }, "Status")));
    meta.appendChild(field("Priority", select(PRIORITIES, p.priority, function (v) { save({ priority: v }); }, "Priority")));
    ["start", "due"].forEach(function (k) {
      var d = el("input");
      d.type = "date";
      d.value = p[k] || "";
      d.addEventListener("change", function () { var o = {}; o[k] = d.value; save(o); });
      meta.appendChild(field(k === "start" ? "Start" : "Due", d));
    });
    var repo = el("input");
    repo.type = "text";
    repo.value = p.repo || "";
    repo.placeholder = "~/src/thing";
    repo.style.width = "12em";
    repo.addEventListener("change", function () { save({ repo: repo.value }); });
    meta.appendChild(field("Repo", repo));
    var tags = el("input");
    tags.type = "text";
    tags.value = (p.tags || []).join(", ");
    tags.placeholder = "tags";
    tags.addEventListener("change", function () { save({ tags: tags.value }); });
    meta.appendChild(field("Tags", tags));

    // status line
    var sum = root.appendChild(el("div", "card"));
    var sl = sum.appendChild(el("div", "row"));
    sl.appendChild(el("strong", null, "Now:"));
    var s = sl.appendChild(el("span", "grow" + (p.summary ? "" : " muted"), p.summary || "no status yet: click to set one"));
    inlineEdit(s, p.summary, function (t) { save({ summary: t }); }, "Current status");

    // agents
    var ah = root.appendChild(el("h2", null, "Agents "));
    ah.appendChild(el("span", "n", String((p.agents || []).length)));
    (p.agents || []).forEach(function (a) { root.appendChild(agentLine(a, true, err)); });
    var dirsText = (p.dirs || []).filter(function (d) { return d.dir; }).map(function (d) { return d.dir + " on " + d.node; }).join(", ");
    if (!(p.agents || []).length) root.appendChild(el("div", "empty", p.working ? "No agent running. Start one, or run claude " + (dirsText ? "in " + dirsText : "in a terminal of " + p.machines.join(", ")) + ": it gets the project's tools." : "Put this project on a machine to work on it."));
    if (opts.node && p.machines.indexOf(opts.node) >= 0) {
      var start = root.appendChild(el("div", "row"));
      start.style.marginTop = "6px";
      var ask = el("input", "grow");
      ask.type = "text";
      ask.placeholder = "What should it do? (optional: else it picks the next todo)";
      start.appendChild(ask);
      var go = start.appendChild(el("button", "primary", "Start agent on " + opts.node));
      go.addEventListener("click", function () {
        go.disabled = true;
        go.textContent = "Starting…";
        P.ask("projects.agent.start", { node: opts.node, project: p.id, prompt: ask.value }).then(function (r) {
          var tries = 0;
          (function poll() {
            P.ask("projects.agent.result", { request: r.request }).then(function (x) {
              if (x.pending && tries++ < 60) return setTimeout(poll, 500);
              go.disabled = false;
              go.textContent = "Start agent on " + opts.node;
              if (x.error) return err({ message: x.error });
              ask.value = "";
              if (x.session) P.run("agents attach " + x.session).catch(function () { /* the agents list shows it */ });
              changed(true);
            }, err);
          })();
        }, function (e) { go.disabled = false; go.textContent = "Start agent on " + opts.node; err(e); });
      });
    }

    // todos
    var open = (p.todos || []).filter(function (t) { return !t.done; }).length;
    var th = root.appendChild(el("h2", null, "Todos "));
    th.appendChild(el("span", "n", open + " open"));
    var tl = root.appendChild(el("div"));
    (p.todos || []).slice().sort(function (a, b) { return a.done - b.done; }).forEach(function (t) {
      var r = tl.appendChild(el("label", "todo" + (t.done ? " done" : "")));
      var c = r.appendChild(el("input"));
      c.type = "checkbox";
      c.checked = t.done;
      c.addEventListener("change", function () { P.ask("projects.todo", c.checked ? { id: p.id, done: t.id } : { id: p.id, reopen: t.id }).then(function () { changed(true); }, err); });
      r.appendChild(el("span", "text", t.text));
      if (t.by) r.appendChild(el("span", "by", t.by));
    });
    var add = root.appendChild(el("form", "row"));
    var ti = add.appendChild(el("input", "grow"));
    ti.type = "text";
    ti.placeholder = "Add a todo";
    add.appendChild(el("button", null, "Add"));
    add.addEventListener("submit", function (ev) {
      ev.preventDefault();
      if (!ti.value.trim()) return;
      P.ask("projects.todo", { id: p.id, add: ti.value }).then(function () { ti.value = ""; changed(true); }, err);
    });

    // notes (the markdown body)
    var nh = root.appendChild(el("h2", null, "Notes "));
    var ne = nh.appendChild(el("button", "link", "Edit"));
    var notes = root.appendChild(el("div"));
    P.md(p.body || "_No notes yet._", notes.appendChild(el("div", "md")));
    ne.addEventListener("click", function () {
      notes.textContent = "";
      var ta = notes.appendChild(el("textarea"));
      ta.rows = Math.max(8, (p.body || "").split("\n").length + 2);
      ta.value = p.body || "";
      var bar = notes.appendChild(el("div", "row"));
      var sv = bar.appendChild(el("button", "primary", "Save"));
      var cn = bar.appendChild(el("button", null, "Cancel"));
      sv.addEventListener("click", function () { save({ body: ta.value }); });
      cn.addEventListener("click", function () { changed(true); });
      ta.focus();
    });

    // journal
    var jh = root.appendChild(el("h2", null, "Journal "));
    jh.appendChild(el("span", "n", String((p.journal || []).length)));
    var jf = root.appendChild(el("form", "row"));
    var kind = jf.appendChild(select(["note", "update", "followup", "decision", "question", "blocker"], "note", function () {}, "Kind"));
    var jt = jf.appendChild(el("input", "grow"));
    jt.type = "text";
    jt.placeholder = "Write to the journal (markdown)";
    jf.appendChild(el("button", null, "Post"));
    jf.addEventListener("submit", function (ev) {
      ev.preventDefault();
      if (!jt.value.trim()) return;
      P.ask("projects.journal", { id: p.id, kind: kind.value, text: jt.value }).then(function () { jt.value = ""; changed(true); }, err);
    });
    var jl = root.appendChild(el("div"));
    (p.journal || []).forEach(function (e) {
      var d = jl.appendChild(el("div", "entry k-" + e.kind));
      var m = d.appendChild(el("div", "meta"));
      m.appendChild(el("span", "kind", e.kind));
      m.appendChild(el("span", null, e.by));
      var when = m.appendChild(el("span", null, "· " + P.ago(e.at)));
      when.title = new Date(e.at).toLocaleString();
      d.appendChild(P.md(e.text));
    });
    if (!(p.journal || []).length) jl.appendChild(el("div", "empty", "Nothing yet. Agents working on this project write here; so can you."));
  };
})();
