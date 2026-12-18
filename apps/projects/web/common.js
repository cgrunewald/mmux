// projects panels: shared helpers (bridge calls, theme, a small safe markdown renderer, people and
// places in plain words) and the parts both pages draw: the "needs you" cards, agent cards and the
// project page. Only the bridge: no network, no other assets.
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

  // ---------------------------------------------------------------- words for things

  // the hub's clock (its replies carry `now`): ages and due dates read the same in every viewer
  var skew = 0;
  P.clock = function (hubNow) { if (Number.isFinite(hubNow)) skew = hubNow - Date.now(); };
  P.now = function () { return Date.now() + skew; };

  P.ago = function (ms) {
    if (!ms) return "";
    var s = Math.max(0, Math.round((P.now() - ms) / 1000));
    if (s < 45) return "now";
    if (s < 3600) return Math.max(1, Math.round(s / 60)) + "m";
    if (s < 86400) return Math.round(s / 3600) + "h";
    if (s < 7 * 86400) return Math.round(s / 86400) + "d";
    return new Date(ms).toLocaleDateString(undefined, { month: "short", day: "numeric" });
  };
  P.when = function (ms) { var t = el("time", "ago", P.ago(ms)); if (ms) t.title = new Date(ms).toLocaleString(); return t; };

  /** `by` ("atlas · claude · as-01…", "you") → {name, node, session, you}. */
  P.who = function (by) {
    var s = String(by || "").split(" · ");
    if (s.length === 1) return { name: s[0] || "someone", node: "", session: "", you: s[0] === "you" };
    return { node: s[0], name: s[1] || "agent", session: s[2] || "", you: false };
  };
  /** "claude on atlas" (the session id in the tooltip). */
  P.whoEl = function (by) {
    var w = P.who(by);
    var e = el("span", "who", w.you ? "You" : w.name);
    if (w.node) e.appendChild(el("span", "on", " on " + w.node));
    if (w.session) e.title = w.session;
    return e;
  };

  // the same dir under two names on macOS (/tmp is /private/tmp): the desk reports real paths, a
  // terminal's worktree may be either
  function norm(p) { return String(p || "").replace(/\/+$/, "").replace(/^\/private(?=\/(?:tmp|var|etc)(?:\/|$))/, ""); }
  /** `dir` is `path` or one of its parents. */
  P.under = function (path, dir) {
    var a = norm(path), d = norm(dir);
    return !!a && !!d && (a === d || a.indexOf(d + "/") === 0);
  };
  /** A path as a person reads it: ~ for a home, no /private. */
  P.path = function (p) { return norm(p).replace(/^\/(?:Users|home)\/[^/]+(?=\/|$)/, "~") || ""; };

  /** Due date → {text, rel, cls: "" | "soon" (≤ 7 days) | "late"}. */
  P.due = function (due, status) {
    if (!due) return null;
    var d = new Date(due + "T00:00:00");
    if (isNaN(d)) return null;
    var today = new Date(P.now()); today.setHours(0, 0, 0, 0);
    var days = Math.round((d - today) / 86400000);
    var fin = status === "done" || status === "dropped";
    var rel = days === 0 ? "today" : days === 1 ? "tomorrow" : days > 0 ? (days < 14 ? "in " + days + "d" : "in " + Math.round(days / 7) + "w") : -days + "d late";
    return { text: d.toLocaleDateString(undefined, { month: "short", day: "numeric" }), rel: rel, cls: fin ? "" : days < 0 ? "late" : days <= 7 ? "soon" : "" };
  };
  P.dueEl = function (due, status) {
    var d = P.due(due, status);
    if (!d) return null;
    var e = el("span", "due " + d.cls, d.text + " · " + d.rel);
    e.title = "Due " + due;
    return e;
  };

  var KINDS = { update: "Update", followup: "Follow-up", question: "Question", blocker: "Blocker", decision: "Decision", finding: "Finding", note: "Note", status: "Status", answer: "Answer", resolved: "Resolved", waiting: "Waiting for you", trust: "Trust folder?" };
  P.kind = function (k) { return el("span", "kind k-" + k, KINDS[k] || k); };
  P.ASKS = ["question", "followup", "blocker"];
  P.STATUSES = ["idea", "planned", "active", "paused", "blocked", "done", "dropped"];
  P.PRIORITIES = ["p0", "p1", "p2", "p3"];
  P.statusEl = function (s) { return el("span", "status s-" + s, s); };
  P.prioEl = function (p) { var e = el("span", "prio " + p, p.toUpperCase()); e.title = "priority " + p; return e; };

  var RE = /^re: (\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2} UTC)\s*(?:\n|$)/;
  P.replyTo = function (e) { return (e && typeof e.text === "string" && (RE.exec(e.text) || [])[1]) || null; };
  P.replyText = function (e) { return String((e && e.text) || "").replace(RE, "").replace(/^\s+/, ""); };
  /** The hub's stamp for `ms` ("2026-12-17 10:00:02 UTC"). */
  P.stamp = function (ms) { return new Date(ms).toISOString().slice(0, 19).replace("T", " ") + " UTC"; };

  // ---------------------------------------------------------------- machines: slots, dirs

  /** "2 of 3 slots · worktrees": the machine's projects and room. */
  P.capacityLine = function (m) {
    return m.projects.length + " of " + m.slots + " slot" + (m.slots === 1 ? "" : "s") + (m.capacity && m.capacity.worktrees ? " · worktrees" : "");
  };

  /** How to change a machine's slots (per machine settings). */
  P.capacityHint = function (m) {
    var how = "the Apps tab → projects → Settings (scope " + m.node + "), or: mmux apps config projects slots=" + Math.max(2, m.slots + 1) + " worktrees=true --on " + m.node;
    if (!(m.capacity && m.capacity.worktrees)) return "Without worktrees a machine works on one project (one checkout). For more, give each project its own git worktree: " + how;
    return "Worktrees in " + P.path(m.capacity.root || "~/.mmux/worktrees") + ". More or fewer slots: " + how;
  };

  /** Slot boxes: ■ per project, □ per free slot. */
  P.slots = function (m) {
    var w = el("span", "slots");
    w.setAttribute("aria-label", P.capacityLine(m));
    for (var i = 0; i < m.slots; i++) w.appendChild(el("i", i < m.projects.length ? "full" : ""));
    w.title = P.capacityLine(m) + ". " + P.capacityHint(m);
    return w;
  };

  /**
   * The machine's projects as chips (× takes one off the machine) and, while a slot is free, an
   * "add" menu. `set(data)` sends projects.machine.set.
   */
  P.machineChips = function (box, list, m, set) {
    var title = function (id) { var p = list.projects.filter(function (x) { return x.id === id; })[0]; return p ? p.title : id; };
    m.projects.forEach(function (id) {
      var d = m.dirs && m.dirs[id];
      var c = box.appendChild(el("span", "pill pj" + (d && d.error ? " bad" : "")));
      c.appendChild(el("span", null, title(id)));
      c.title = d && d.dir ? P.path(d.dir) + " on " + m.node : d && d.error ? "no working dir: " + d.error : "";
      var x = c.appendChild(el("button", "x", "×"));
      x.setAttribute("aria-label", "Take " + title(id) + " off " + m.node);
      x.title = "Take it off " + m.node + " (its worktree stays)";
      x.addEventListener("click", function (ev) { ev.stopPropagation(); set({ node: m.node, remove: id }); });
    });
    if (!m.enabled || m.free <= 0) return;
    var choices = list.projects.filter(function (p) { return m.projects.indexOf(p.id) < 0 && p.status !== "done" && p.status !== "dropped"; });
    if (!choices.length) return;
    var sel = box.appendChild(el("select", "add"));
    sel.setAttribute("aria-label", "Add a project to " + m.node);
    var none = sel.appendChild(el("option", null, m.projects.length ? "+ Add" : "+ Pick a project"));
    none.value = "";
    choices.forEach(function (p) {
      var o = sel.appendChild(el("option", null, p.title));
      o.value = p.id;
    });
    sel.addEventListener("change", function () { if (sel.value) set({ node: m.node, add: sel.value }); });
  };

  // ---------------------------------------------------------------- markdown (escaped; no HTML, no links followed)

  function inline(text, parent) {
    var re = /(`[^`]+`)|(\*\*[^*]+\*\*)|(\*[^*\s][^*]*\*|_[^_\s][^_]*_)|(\[[^\]]+\]\([^)\s]+\))|(https?:\/\/[^\s)]+)/g;
    var last = 0, m;
    while ((m = re.exec(text))) {
      if (m.index > last) parent.appendChild(document.createTextNode(text.slice(last, m.index)));
      var t = m[0];
      if (m[1]) parent.appendChild(el("code", null, t.slice(1, -1)));
      else if (m[2]) inline(t.slice(2, -2), parent.appendChild(el("strong")));
      else if (m[3]) inline(t.slice(1, -1), parent.appendChild(el("em")));
      else if (m[4]) {
        var a = /\[([^\]]+)\]\(([^)\s]+)\)/.exec(t);
        var u = el("u", null, a[1]);
        u.title = a[2];
        parent.appendChild(u);
      } else {
        var v = el("u", null, t.replace(/^https?:\/\//, ""));
        v.title = t;
        parent.appendChild(v);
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
      if (/^```/.test(l)) {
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
        var ordered = /^\s*\d/.test(l);
        if (!list || (list.tagName === "OL") !== ordered) list = root.appendChild(el(ordered ? "ol" : "ul"));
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

  /** Markdown as one plain line (snippets): no markers, code fences, links' targets. */
  P.plain = function (src, max) {
    var t = String(src || "").replace(/```[\s\S]*?(```|$)/g, " ").split("\n").map(function (l) {
      return l.replace(/^\s*(?:#{1,6}\s+|[-*+]\s+|\d+[.)]\s+|>\s?)/, "");
    }).filter(function (l) { return l.trim(); }).join(" · ");
    t = t.replace(/\*\*([^*]+)\*\*/g, "$1").replace(/(^|\W)[*_]([^*_]+)[*_](?=\W|$)/g, "$1$2").replace(/`([^`]+)`/g, "$1").replace(/\[([^\]]+)\]\([^)]+\)/g, "$1").replace(/\s+/g, " ").trim();
    return max && t.length > max ? t.slice(0, max - 1) + "…" : t;
  };

  /** Markdown that shows `lines` lines, then a "Show more" toggle when it is longer. */
  P.clamped = function (src, lines) {
    var w = el("div");
    var box = w.appendChild(el("div", "clamp"));
    box.style.setProperty("--clamp", (lines || 6) * 1.55 + "em");
    P.md(src, box.appendChild(el("div", "md")));
    var more = w.appendChild(el("button", "link more", "Show more"));
    more.hidden = true;
    more.addEventListener("click", function () {
      var open = box.classList.toggle("open");
      more.textContent = open ? "Show less" : "Show more";
    });
    requestAnimationFrame(function () {
      if (box.scrollHeight > box.clientHeight + 4) { box.classList.add("long"); more.hidden = false; }
    });
    return w;
  };

  /** Someone is typing in `root` (an open editor, or a field with text in it): don't redraw under them. */
  P.editing = function (root) {
    var a = document.activeElement;
    if (root.querySelector("textarea.dirty, .editing")) return true;
    return !!(a && root.contains(a) && (a.tagName === "TEXTAREA" || (a.tagName === "INPUT" && (a.type === "text" || a.type === "date"))) && a.value);
  };

  /** ⌘↩ / Ctrl-↩ in `ta` runs `go`; the field grows with its text and marks itself dirty. */
  P.submitOn = function (ta, go) {
    function fit() { ta.style.height = "auto"; ta.style.height = Math.min(320, ta.scrollHeight) + "px"; ta.classList.toggle("dirty", !!ta.value.trim()); }
    ta.addEventListener("input", fit);
    ta.addEventListener("keydown", function (ev) { if (ev.key === "Enter" && (ev.metaKey || ev.ctrlKey)) { ev.preventDefault(); go(); } });
    setTimeout(fit, 0);
    return fit;
  };

  // ---------------------------------------------------------------- "needs you": an ask or a waiting agent

  /** Show agent `id`'s pane beside this page (the same tab). */
  P.showAgent = function (id) { return P.run("agents attach " + id + " --split right"); };

  /**
   * A card for one thing that needs a person. `it`: an inbox item (projects.list `inbox`: {type:
   * "ask"|"agent", project, title, kind, by, at, ref, text, session}). `opts`: {project: show the
   * project's title (the overview), open(id): go to the project, done(), error(e)}.
   */
  P.askCard = function (it, opts) {
    opts = opts || {};
    var done = opts.done || function () {};
    var c = el("article", "ask k-" + it.kind);
    // a failed answer says so on the card that was clicked (the page's banner may be scrolled away)
    var err = function (e) {
      var m = c.querySelector(".card-err") || c.appendChild(el("div", "card-err"));
      m.setAttribute("role", "alert");
      m.textContent = "Didn't go through: " + P.why(e);
      if (opts.error) opts.error(e);
    };
    c.tabIndex = -1;
    var h = c.appendChild(el("div", "head"));
    h.appendChild(P.kind(it.kind));
    if (opts.project) {
      var t = h.appendChild(el("button", "link ptitle", it.title));
      t.title = "Open " + it.title;
      t.addEventListener("click", function () { if (opts.open) opts.open(it.project); });
    }
    h.appendChild(P.whoEl(it.by));
    h.appendChild(P.when(it.at));
    if (it.type === "agent" && it.kind === "trust") {
      // Claude Code's first run in a folder: nothing starts until a person decides (never answered for you)
      var tw = P.who(it.by);
      var tb = c.appendChild(el("div"));
      tb.appendChild(document.createTextNode((tw.name === "claude" ? "Claude Code" : tw.name) + " on " + tw.node + " asks to trust "));
      tb.appendChild(el("span", "mono", P.path(it.cwd) || "its folder"));
      tb.appendChild(document.createTextNode(" before it starts."));
      c.appendChild(el("div", "hint", "Trusted, it can read, edit and run files there. Its task waits until you decide."));
      var ta = c.appendChild(el("div", "acts"));
      var yes = ta.appendChild(el("button", "primary", "Trust folder"));
      var see = ta.appendChild(el("button", "quiet", "Show agent"));
      var no = ta.appendChild(el("button", "quiet", "Don't trust"));
      no.title = "The agent exits";
      var decide = function (allow) {
        [yes, no].forEach(function (b) { b.disabled = true; });
        yes.textContent = allow ? "Trusting…" : yes.textContent;
        P.ask("projects.agent.answer", { node: it.node || tw.node, session: it.session, answer: "trust", allow: allow }).then(function () {
          c.classList.add("gone");
          done();
        }, function (e) { [yes, no].forEach(function (b) { b.disabled = false; }); yes.textContent = "Trust folder"; err(e); });
      };
      yes.addEventListener("click", function () { decide(true); });
      no.addEventListener("click", function () { decide(false); });
      see.addEventListener("click", function () { P.showAgent(it.session).catch(err); });
      return c;
    }
    if (it.type === "agent") {
      var w = P.who(it.by);
      c.appendChild(el("div", null, w.name + " on " + w.node + " is waiting for you: a permission prompt or a question in its pane."));
      if (it.text) c.appendChild(el("div", "hint", "Last wrote: " + P.plain(it.text, 200)));
      var a = c.appendChild(el("div", "acts"));
      var s = a.appendChild(el("button", "primary", "Show agent"));
      s.addEventListener("click", function () { P.showAgent(it.session).catch(err); });
      if (opts.project && opts.open) a.appendChild(el("button", "quiet", "Open project")).addEventListener("click", function () { opts.open(it.project); });
      return c;
    }
    c.appendChild(P.clamped(it.text, 5));
    var acts = c.appendChild(el("div", "acts"));
    var reply = acts.appendChild(el("button", null, it.kind === "question" ? "Answer" : "Reply"));
    var resolve = acts.appendChild(el("button", "quiet", "Resolve"));
    var todo = acts.appendChild(el("button", "quiet", "Make a todo"));
    resolve.title = "Close it without a reply (the agents see it resolved)";
    todo.title = "Add it to the project's todos and close it";
    function send(d) {
      [reply, resolve, todo].forEach(function (b) { b.disabled = true; });
      return P.ask("projects.answer", Object.assign({ id: it.project, ref: it.ref }, d)).then(function () {
        var f = c.querySelector(".reply");
        if (f) f.remove(); // not "editing" any more: the redraw may drop this card
        c.classList.add("gone");
        done();
      }, function (e) { [reply, resolve, todo].forEach(function (b) { b.disabled = false; }); err(e); });
    }
    resolve.addEventListener("click", function () { send({ resolve: true }); });
    todo.addEventListener("click", function () { send({ todo: true }); });
    reply.addEventListener("click", function () {
      if (c.querySelector(".reply")) return c.querySelector(".reply textarea").focus();
      var f = c.appendChild(el("form", "reply"));
      var ta = f.appendChild(el("textarea"));
      ta.rows = 2;
      ta.placeholder = "Your answer: the agents read it in the project's journal";
      var r = f.appendChild(el("div", "row"));
      r.appendChild(el("span", "kbd", "⌘↩"));
      var cancel = r.appendChild(el("button", "quiet", "Cancel"));
      cancel.type = "button";
      var go = r.appendChild(el("button", "primary", "Send"));
      function submit() { if (ta.value.trim()) send({ text: ta.value }); }
      P.submitOn(ta, submit);
      f.addEventListener("submit", function (ev) { ev.preventDefault(); submit(); });
      cancel.addEventListener("click", function () { f.remove(); });
      go.type = "submit";
      ta.focus();
    });
    return c;
  };

  // ---------------------------------------------------------------- agents

  var GLYPH = { claude: "Cl", codex: "Cx", gemini: "Ge", aider: "Ai" };
  /** {cls, text}: what an agent session is doing, in words. */
  P.agentState = function (a) {
    // a question that blocks its start shows whoever holds the session (showing its pane takes it)
    if (a.state === "blocked" && a.detail === "trust folder") return { cls: "waiting", text: "Asks to trust this folder" };
    if (a.mode === "human") return { cls: "human", text: "You have it" };
    if (a.state === "working") return { cls: "working", text: "Working" };
    if (a.state === "blocked") return { cls: "waiting", text: "Waiting for you" };
    if (a.state === "idle" || a.state === "done") return { cls: "idle", text: "Idle" };
    return { cls: "", text: a.state || "—" };
  };

  P.agentCard = function (a, err) {
    var st = P.agentState(a);
    var c = el("div", "agent" + (st.cls === "waiting" ? " waiting" : ""));
    var g = c.appendChild(el("span", "glyph", GLYPH[a.harness] || (a.harness || "?").slice(0, 2)));
    g.appendChild(el("span", "dot " + st.cls));
    var line = c.appendChild(el("div", "line row"));
    line.appendChild(el("span", "who", a.harness || "agent")).appendChild(el("span", "on", " on " + a.node));
    line.appendChild(el("span", "pill", st.text));
    if (a.started_by !== "app") line.appendChild(el("span", "hint", "started by hand"));
    var show = c.appendChild(el("button", st.cls === "waiting" ? "primary" : "quiet", "Show"));
    show.title = "Show its pane beside this page";
    show.addEventListener("click", function () { P.showAgent(a.id).catch(err || function () {}); });
    if (a.last) {
      var l = c.appendChild(el("div", "last"));
      l.appendChild(P.kind(a.last.kind));
      l.appendChild(document.createTextNode("  " + P.plain(P.replyTo(a.last) ? P.replyText(a.last) : a.last.text, 240)));
    } else c.appendChild(el("div", "last", st.cls === "working" ? "Working; nothing journaled yet." : "Nothing journaled yet."));
    return c;
  };

  // ---------------------------------------------------------------- the project page

  /** Click (or Enter) on `node` swaps it for `make(close)` (a field); Enter saves, Esc / blur cancels. */
  function editable(node, make, label) {
    node.tabIndex = 0;
    node.classList.add("edit");
    node.title = node.title || "Click to edit";
    node.setAttribute("aria-label", label + " (Enter to edit)");
    function open() {
      if (node.classList.contains("editing")) return;
      var keep = Array.prototype.slice.call(node.childNodes);
      node.classList.add("editing");
      node.textContent = "";
      var closed = false;
      function close() {
        if (closed) return;
        closed = true;
        node.classList.remove("editing");
        node.textContent = "";
        keep.forEach(function (k) { node.appendChild(k); });
      }
      var f = make(close);
      node.appendChild(f);
      f.addEventListener("keydown", function (ev) { if (ev.key === "Escape") { ev.stopPropagation(); close(); node.focus(); } });
      f.focus();
      if (f.select) f.select();
    }
    node.addEventListener("click", function (ev) { if (ev.target === node || node.contains(ev.target) && !node.classList.contains("editing")) open(); });
    node.addEventListener("keydown", function (ev) { if (ev.key === "Enter" && !node.classList.contains("editing")) { ev.preventDefault(); open(); } });
  }

  function textField(value, save, opts) {
    return function (close) {
      var i = el("input");
      i.type = (opts && opts.type) || "text";
      i.value = value || "";
      if (opts && opts.placeholder) i.placeholder = opts.placeholder;
      i.style.width = "100%";
      var done = false;
      function finish(ok) {
        if (done) return;
        done = true;
        if (ok && i.value.trim() !== (value || "")) save(i.value.trim());
        else close();
      }
      i.addEventListener("keydown", function (ev) { if (ev.key === "Enter") finish(true); });
      i.addEventListener("blur", function () { finish(i.type === "date"); });
      if (i.type === "date") i.addEventListener("change", function () { finish(true); });
      return i;
    };
  }

  function choiceField(options, value, save) {
    return function (close) {
      var s = el("select");
      options.forEach(function (o) { var op = el("option", null, o); op.value = o; s.appendChild(op); });
      s.value = value;
      s.addEventListener("change", function () { save(s.value); });
      s.addEventListener("blur", close);
      return s;
    };
  }

  /** Entries → [{e, replies: [...]}] (answers grouped under what they answer), newest first. */
  function threads(journal) {
    var byRef = {}, out = [], orphans = [];
    journal.forEach(function (e) { if (!P.replyTo(e)) byRef[P.stamp(e.at)] = byRef[P.stamp(e.at)] || { e: e, replies: [] }; });
    journal.forEach(function (e) {
      var r = P.replyTo(e);
      if (r && byRef[r]) byRef[r].replies.unshift(e);
      else if (r) orphans.push(e);
    });
    journal.forEach(function (e) {
      if (!P.replyTo(e)) out.push(byRef[P.stamp(e.at)]);
      else if (orphans.indexOf(e) >= 0) out.push({ e: e, replies: [] });
    });
    return out;
  }

  /**
   * Draw project `p` (projects.get) into `root`. `opts`: {node: the machine this page belongs to
   * (agents start there), onChanged(), error(e)}.
   */
  P.drawProject = function (root, p, opts) {
    opts = opts || {};
    var changed = opts.onChanged || function () {};
    var err = opts.error || function () {};
    function save(patch) { return P.ask("projects.update", Object.assign({ id: p.id }, patch)).then(function () { changed(true); }, function (e) { err(e); changed(true); }); }
    root.textContent = "";
    root.classList.add("project");

    // ---- head: status line, title, where
    var head = root.appendChild(el("header", "ph"));
    var facts = head.appendChild(el("div", "row facts"));
    var st = facts.appendChild(el("button", "quiet stat"));
    st.appendChild(P.statusEl(p.status));
    st.title = "Change the status";
    st.addEventListener("click", function () {
      var s = el("select");
      P.STATUSES.forEach(function (o) { var op = el("option", null, o); op.value = o; s.appendChild(op); });
      s.value = p.status;
      s.setAttribute("aria-label", "Status");
      s.addEventListener("change", function () { save({ status: s.value }); });
      s.addEventListener("blur", function () { s.replaceWith(st); });
      st.replaceWith(s);
      s.focus();
    });
    facts.appendChild(P.prioEl(p.priority));
    var due = P.dueEl(p.due, p.status);
    if (due) facts.appendChild(due);
    (p.tags || []).forEach(function (g) { facts.appendChild(el("span", "tag", "#" + g)); });
    var h1 = head.appendChild(el("h1", "ptitle", p.title));
    editable(h1, textField(p.title, function (t) { if (t) save({ title: t }); }), "Project title");
    var now = head.appendChild(el("p", "now" + (p.summary ? "" : " unset"), p.summary || "No status yet. Agents set one with project_status; so can you."));
    editable(now, textField(p.summary, function (t) { save({ summary: t }); }, { placeholder: "Where it stands, in one line" }), "Current status");
    var where = head.appendChild(el("div", "row whereat"));
    if (p.working) {
      (p.dirs && p.dirs.length ? p.dirs : p.machines.map(function (n) { return { node: n }; })).forEach(function (d) {
        var w = where.appendChild(el("span", "pill"));
        w.appendChild(el("span", "dot on"));
        w.appendChild(el("span", null, d.node));
        // a long path gives way first, from its start: the folder's own name stays in view
        if (d.dir || d.error) w.appendChild(el("span", "mono muted tailpath")).appendChild(el("span", null, d.dir ? P.path(d.dir) : "no dir: " + d.error)).dir = "ltr";
        w.title = d.dir ? d.dir : d.error || "";
      });
    } else where.appendChild(el("span", "hint", "Not on any machine. Point a machine at it (Projects → Machines) to work on it."));

    var cols = root.appendChild(el("div", "cols"));
    var main = cols.appendChild(el("div", "main"));
    var side = cols.appendChild(el("div", "side"));

    // ---- needs you (this project's open asks, waiting agents)
    var asks = (p.journal || []).filter(function (e) { return P.ASKS.indexOf(e.kind) >= 0; });
    var closed = {};
    (p.journal || []).forEach(function (e) { var r = P.replyTo(e); if (r) closed[r] = true; });
    // open asks waiting on you (your own stay open for the agents, in the journal; not here: hub inboxOf)
    var open = asks.filter(function (e) { return !closed[P.stamp(e.at)] && e.by !== "you"; });
    var waiting = (p.agents || []).filter(function (a) { return a.state === "blocked" && (a.mode !== "human" || a.detail === "trust folder"); });
    if (open.length || waiting.length) {
      var nh = main.appendChild(el("h2", "sec", "Needs you "));
      nh.appendChild(el("span", "n", String(open.length + waiting.length)));
      var ib = main.appendChild(el("div", "inbox"));
      waiting.forEach(function (a) { ib.appendChild(P.askCard({ type: "agent", project: p.id, title: p.title, kind: a.detail === "trust folder" ? "trust" : "waiting", detail: a.detail, cwd: a.cwd, node: a.node, by: [a.node, a.harness, a.id].join(" · "), session: a.id, at: a.updated_ms, text: a.last ? a.last.text : "" }, { done: function () { changed(true); }, error: err })); });
      open.forEach(function (e) { ib.appendChild(P.askCard({ type: "ask", project: p.id, title: p.title, kind: e.kind, by: e.by, at: e.at, ref: P.stamp(e.at), text: e.text }, { done: function () { changed(true); }, error: err })); });
    }

    // ---- agents
    var ah = main.appendChild(el("h2", "sec", "Agents "));
    ah.appendChild(el("span", "n", String((p.agents || []).length)));
    var ag = main.appendChild(el("div", "agents"));
    (p.agents || []).forEach(function (a) { ag.appendChild(P.agentCard(a, err)); });
    if (opts.node && p.machines.indexOf(opts.node) >= 0) {
      var sf = ag.appendChild(el("form", "start"));
      var ta = sf.appendChild(el("textarea"));
      ta.rows = 1;
      ta.placeholder = "Ask an agent on " + opts.node + " to… (empty: it reads the brief and takes the next open todo)";
      ta.setAttribute("aria-label", "What the agent should do");
      var sr = sf.appendChild(el("div", "row"));
      sr.appendChild(el("span", "hint grow", "It gets the project's brief and tools, and journals here."));
      var go = sr.appendChild(el("button", "primary", "Start agent"));
      go.type = "submit";
      var startIt = function () {
        go.disabled = true;
        go.textContent = "Starting…";
        P.ask("projects.agent.start", { node: opts.node, project: p.id, prompt: ta.value }).then(function (r) {
          var tries = 0;
          (function poll() {
            P.ask("projects.agent.result", { request: r.request }).then(function (x) {
              if (x.pending && tries++ < 60) return setTimeout(poll, 500);
              go.disabled = false;
              go.textContent = "Start agent";
              if (x.error) return err({ message: x.error });
              ta.value = "";
              ta.classList.remove("dirty");
              if (x.session) P.showAgent(x.session).catch(function () { /* the card has Show */ });
              changed(true);
            }, err);
          })();
        }, function (e) { go.disabled = false; go.textContent = "Start agent"; err(e); });
      };
      P.submitOn(ta, startIt);
      sf.addEventListener("submit", function (ev) { ev.preventDefault(); startIt(); });
    } else if (!(p.agents || []).length) {
      ag.appendChild(el("div", "empty", p.working ? "No agent on it. Start one from this project's page in a workspace on " + p.machines.join(" or ") + ", or run claude in its dir there." : "No agent: the project isn't on a machine."));
    }

    // ---- timeline
    var jh = main.appendChild(el("h2", "sec", "Journal "));
    jh.appendChild(el("span", "n", String((p.journal || []).length)));
    var cf = main.appendChild(el("form", "compose"));
    var jt = cf.appendChild(el("textarea"));
    jt.rows = 1;
    jt.placeholder = "Write to the journal (markdown). Agents read it in the brief.";
    jt.setAttribute("aria-label", "Journal entry");
    var cr = cf.appendChild(el("div", "row"));
    var kinds = cr.appendChild(el("div", "seg"));
    kinds.setAttribute("role", "group");
    kinds.setAttribute("aria-label", "Kind");
    var kind = "note";
    ["note", "update", "decision", "question"].forEach(function (k) {
      var b = kinds.appendChild(el("button", null, k === "note" ? "Note" : k[0].toUpperCase() + k.slice(1)));
      b.type = "button";
      b.setAttribute("aria-pressed", String(k === kind));
      b.addEventListener("click", function () { kind = k; Array.prototype.forEach.call(kinds.children, function (x) { x.setAttribute("aria-pressed", String(x === b)); }); });
    });
    var pr = cr.appendChild(el("span", "row"));
    pr.appendChild(el("span", "kbd", "⌘↩"));
    var post = pr.appendChild(el("button", "primary", "Post"));
    post.type = "submit";
    function postIt() {
      if (!jt.value.trim()) return;
      post.disabled = true;
      P.ask("projects.journal", { id: p.id, kind: kind, text: jt.value }).then(function () { jt.value = ""; jt.classList.remove("dirty"); changed(true); }, err).then(function () { post.disabled = false; });
    }
    P.submitOn(jt, postIt);
    cf.addEventListener("submit", function (ev) { ev.preventDefault(); postIt(); });
    var tl = main.appendChild(el("div", "timeline"));
    threads(p.journal || []).forEach(function (t) {
      var e = t.e;
      var isOpen = P.ASKS.indexOf(e.kind) >= 0 && !closed[P.stamp(e.at)];
      var d = tl.appendChild(el("article", "entry k-" + e.kind + (isOpen ? " open" : "") + (e.by === "you" ? " mine" : "")));
      var m = d.appendChild(el("div", "meta"));
      m.appendChild(P.kind(e.kind));
      m.appendChild(P.whoEl(e.by));
      m.appendChild(P.when(e.at));
      d.appendChild(P.clamped(P.replyTo(e) ? P.replyText(e) || "_resolved_" : e.text, 10));
      t.replies.forEach(function (r) {
        var th = d.appendChild(el("div", "thread k-" + r.kind));
        var rm = th.appendChild(el("div", "meta"));
        rm.appendChild(P.kind(r.kind));
        rm.appendChild(P.whoEl(r.by));
        rm.appendChild(P.when(r.at));
        var body = P.replyText(r);
        if (body) th.appendChild(P.md(body));
      });
    });
    if (!(p.journal || []).length) tl.appendChild(el("div", "empty", "Nothing yet. Agents working on this project write their updates, follow-ups and decisions here; so can you."));

    // ---- side: todos
    var todos = p.todos || [];
    var nOpen = todos.filter(function (t) { return !t.done; }).length;
    var th2 = side.appendChild(el("h2", "sec", "Todos "));
    th2.appendChild(el("span", "n", todos.length ? todos.length - nOpen + "/" + todos.length : "0"));
    if (todos.length) {
      var pg = side.appendChild(el("div", "progress"));
      pg.appendChild(el("div", "bar")).appendChild(el("i")).style.width = Math.round(100 * (todos.length - nOpen) / todos.length) + "%";
      pg.appendChild(el("span", "mono", nOpen ? nOpen + " open" : "all done"));
    }
    var list = side.appendChild(el("div", "todos"));
    todos.slice().sort(function (a, b) { return a.done - b.done; }).forEach(function (t) {
      var r = list.appendChild(el("label", "todo" + (t.done ? " done" : "")));
      var c = r.appendChild(el("input"));
      c.type = "checkbox";
      c.checked = t.done;
      c.addEventListener("change", function () { P.ask("projects.todo", c.checked ? { id: p.id, done: t.id } : { id: p.id, reopen: t.id }).then(function () { changed(true); }, err); });
      r.appendChild(el("span", "text", t.text));
      var x = r.appendChild(el("button", "quiet x", "×"));
      x.type = "button";
      x.title = "Remove this todo";
      x.setAttribute("aria-label", "Remove " + t.text);
      x.addEventListener("click", function (ev) { ev.preventDefault(); P.ask("projects.todo", { id: p.id, remove: t.id }).then(function () { changed(true); }, err); });
      if (t.by && t.by !== "you") { var by = r.appendChild(el("span", "by")); by.appendChild(document.createTextNode(t.done ? "done by " : "added by ")); by.appendChild(document.createTextNode(P.who(t.by).name + (P.who(t.by).node ? " on " + P.who(t.by).node : ""))); }
    });
    var addT = side.appendChild(el("button", "ghost", "+ Add a todo"));
    addT.addEventListener("click", function () {
      var f = el("form", "row");
      var i = f.appendChild(el("input", "grow"));
      i.type = "text";
      i.placeholder = "What needs doing";
      f.addEventListener("submit", function (ev) {
        ev.preventDefault();
        if (!i.value.trim()) return;
        P.ask("projects.todo", { id: p.id, add: i.value }).then(function () { changed(true); }, err);
      });
      i.addEventListener("keydown", function (ev) { if (ev.key === "Escape") f.replaceWith(addT); });
      addT.replaceWith(f);
      i.focus();
    });

    // ---- side: brief (the markdown notes)
    var bh = side.appendChild(el("h2", "sec", "Brief "));
    var be = bh.appendChild(el("button", "link act", "Edit"));
    var notes = side.appendChild(el("div", "brief"));
    if (p.body) notes.appendChild(P.clamped(p.body, 14));
    else notes.appendChild(el("div", "empty", "No brief yet: why the project exists, the plan, what done looks like. Agents read it first."));
    be.addEventListener("click", function () {
      notes.textContent = "";
      var ta = notes.appendChild(el("textarea", "code dirty"));
      ta.rows = Math.max(8, (p.body || "").split("\n").length + 2);
      ta.value = p.body || "";
      var bar = notes.appendChild(el("div", "row"));
      bar.style.marginTop = "6px";
      bar.style.justifyContent = "flex-end";
      var cn = bar.appendChild(el("button", "quiet", "Cancel"));
      var sv = bar.appendChild(el("button", "primary", "Save"));
      sv.addEventListener("click", function () { save({ body: ta.value }); });
      cn.addEventListener("click", function () { changed(true); });
      ta.addEventListener("keydown", function (ev) { if (ev.key === "Enter" && (ev.metaKey || ev.ctrlKey)) save({ body: ta.value }); });
      ta.focus();
    });

    // ---- side: details
    side.appendChild(el("h2", "sec", "Details"));
    var dl = side.appendChild(el("dl", "details"));
    function row(label, valueEl, make) {
      dl.appendChild(el("dt", null, label));
      var dd = dl.appendChild(el("dd"));
      dd.appendChild(valueEl);
      if (make) editable(dd, make, label);
    }
    var unset = function (t) { return el("span", "unset", t || "—"); };
    row("Status", P.statusEl(p.status), choiceField(P.STATUSES, p.status, function (v) { save({ status: v }); }));
    row("Priority", P.prioEl(p.priority), choiceField(P.PRIORITIES, p.priority, function (v) { save({ priority: v }); }));
    row("Start", p.start ? el("span", "mono", p.start) : unset(), textField(p.start, function (v) { save({ start: v }); }, { type: "date" }));
    row("Due", p.due ? P.dueEl(p.due, p.status) : unset(), textField(p.due, function (v) { save({ due: v }); }, { type: "date" }));
    row("Owner", p.owner ? el("span", null, p.owner) : unset(), textField(p.owner, function (v) { save({ owner: v }); }));
    row("Repo", p.repo ? el("span", "mono", P.path(p.repo)) : unset("not set: agents work in any dir"), textField(p.repo, function (v) { save({ repo: v }); }, { placeholder: "~/src/thing" }));
    row("Tags", (p.tags || []).length ? el("span", "tag", (p.tags || []).map(function (g) { return "#" + g; }).join(" ")) : unset(), textField((p.tags || []).join(", "), function (v) { save({ tags: v }); }, { placeholder: "comma separated" }));
    var file = el("span", "mono muted", p.id + ".md");
    file.title = "The project is this markdown file on the hub: edit it by hand any time";
    row("File", file);
  };
})();
