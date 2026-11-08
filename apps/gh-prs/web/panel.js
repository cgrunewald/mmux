// gh-prs panel: the prs role's pull requests, grouped by repo, through the panel bridge
// (harness/apps/CONTRACTS.md §12.2): mmux.app.request('prs', 'prs.list') every 60 s, on a filter
// change, on "mmux:theme", and on Refresh (which skips the role's cache). The role caches per
// repo, so polling here does not reach GitHub more often than cache_s.
// f63: a row (click, Enter) opens its PR: mmux.app.commands.run("open-url <url>") (grant
// ui.commands:open-url; https URLs only, checked again by the Mac).
// No network, no external assets: everything is in this bundle.
(function () {
  "use strict";
  var EVERY_MS = 60000;
  var TIMEOUT_MS = 45000;
  var $ = function (id) { return document.getElementById(id); };
  var table = $("table"), rows = $("rows"), summary = $("summary"), empty = $("empty"), error = $("error");
  var refresh = $("refresh"), state = $("state"), author = $("author"), drafts = $("drafts");
  var timer = null;
  var seq = 0;
  var last = null;

  var CHECK_TEXT = { pass: "Checks pass", fail: "Checks failing", pending: "Checks running", none: "No checks" };
  var REVIEW = { APPROVED: ["approved", "Approved"], CHANGES_REQUESTED: ["changes", "Changes requested"], REVIEW_REQUIRED: ["", "Review required"] };

  function el(tag, cls, text) {
    var e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text !== undefined) e.textContent = text;
    return e;
  }

  /** "2026-12-08T16:00:00Z" → "5 min ago" (from the role's clock, so the Mac's skew doesn't matter). */
  function ago(iso, now) {
    var t = Date.parse(iso);
    if (!isFinite(t)) return "–";
    var s = Math.max(0, Math.round(((now || Date.now()) - t) / 1000));
    if (s < 60) return "just now";
    if (s < 3600) return Math.round(s / 60) + " min ago";
    if (s < 86400) return Math.round(s / 3600) + " h ago";
    if (s < 86400 * 60) return Math.round(s / 86400) + " d ago";
    return new Date(t).toISOString().slice(0, 10);
  }

  /** What to do about an error row (the role's message already names the machine). */
  function hint(e) {
    if (e.code === "rate_limited" && e.reset_ms) return e.message;
    return e.message || e.code;
  }

  function draw(r) {
    last = r;
    var hideDrafts = drafts.checked;
    var list = (r.rows || []).filter(function (x) { return !(hideDrafts && x.isDraft); });
    var errors = r.errors || [];
    var repos = r.repos || [];
    error.hidden = true;
    rows.textContent = "";
    var failing = list.filter(function (x) { return x.checks === "fail"; }).length;
    var word = r.state === "all" ? "PRs" : r.state;
    summary.textContent = repos.length ? list.length + " " + word + (failing ? " · " + failing + " failing" : "") + (errors.length ? " · " + errors.length + " repo " + (errors.length === 1 ? "error" : "errors") : "") + (r.node ? " · from " + r.node : "") : "";
    if (!repos.length) {
      table.hidden = true;
      empty.textContent = "No repos to list. Set [config] repos in gh-prs's app.toml (owner/name, comma separated) and install it again.";
      empty.hidden = false;
      return;
    }
    repos.forEach(function (repo) {
      var mine = list.filter(function (x) { return x.repo === repo; });
      var err = errors.filter(function (e) { return e.repo === repo; })[0];
      var head = el("tr", "repo");
      var th = el("th", null, repo);
      th.colSpan = 5;
      th.scope = "colgroup";
      th.appendChild(el("span", "n", err ? "" : String(mine.length)));
      head.appendChild(th);
      rows.appendChild(head);
      if (err) {
        var tr = el("tr", "err");
        tr.id = "err-" + repo;
        var td = el("td", null, hint(err));
        td.colSpan = 5;
        tr.appendChild(td);
        rows.appendChild(tr);
        return;
      }
      if (!mine.length) {
        var none = el("tr");
        var n = el("td", "age", "No " + (r.state === "all" ? "" : r.state + " ") + "pull requests" + (author.value.trim() ? " by " + author.value.trim() : "") + ".");
        n.colSpan = 5;
        n.style.textAlign = "left";
        none.appendChild(n);
        rows.appendChild(none);
      }
      mine.forEach(function (x) {
        var tr = el("tr");
        tr.id = "pr-" + x.repo + "#" + x.number;
        tr.tabIndex = 0;
        if (x.url) {
          tr.title = x.url;
          tr.className = "link"; // f63
          tr.addEventListener("click", function () { openPr(x); }); // f63
          tr.addEventListener("keydown", function (ev) { if (ev.key === "Enter") openPr(x); }); // f63
        }
        var c = el("td");
        var dot = el("span", "dot " + (x.checks || "none"));
        dot.setAttribute("role", "img");
        dot.setAttribute("aria-label", CHECK_TEXT[x.checks] || CHECK_TEXT.none);
        dot.title = CHECK_TEXT[x.checks] || CHECK_TEXT.none;
        c.appendChild(dot);
        tr.appendChild(c);
        tr.appendChild(el("td", "num", "#" + x.number));
        var t = el("td", "title", x.title);
        if (x.isDraft) t.appendChild(el("span", "draft", "Draft"));
        var rv = REVIEW[x.reviewDecision];
        if (rv) t.appendChild(el("span", "review " + rv[0], rv[1]));
        tr.appendChild(t);
        tr.appendChild(el("td", "who wide", x.author || ""));
        tr.appendChild(el("td", "age", ago(x.updatedAt, r.now)));
        rows.appendChild(tr);
      });
    });
    table.hidden = false;
    empty.hidden = true;
  }

  /** The row's PR in the Mac's browser (f63). Only a plain https URL is sent. */
  function openPr(x) {
    if (typeof x.url !== "string" || !/^https:\/\/[^\s'"\\;]+$/.test(x.url)) return Promise.resolve(false);
    if (!(window.mmux && mmux.app && mmux.app.commands)) return Promise.resolve(false);
    return mmux.app.commands.run("open-url " + x.url).then(
      function (r) { return !!(r && r.ok); },
      function (e) {
        var code = e && e.code ? e.code : "";
        error.textContent = code === "denied" ? "Opening pull requests needs gh-prs's ui.commands grant (open-url) on this Mac: install it again and allow it." : "Couldn't open " + x.url + ": " + ((e && e.message) || code);
        error.hidden = false;
        return false;
      }
    );
  }

  function fail(e) {
    var code = e && e.code ? e.code : "";
    var why = code === "not_found" ? "The prs role isn't running on any machine yet. Install gh-prs and label the machine whose gh is logged in: mmux fleet label <machine> gh." :
      code === "relay_down" ? "The prs machine can't be reached right now." :
      code === "timeout" ? "The prs role didn't answer in time (gh may be slow)." :
      code === "denied" ? "This panel may not ask the prs role (check [talk] \"mac -> prs\")." :
      code === "invalid" ? (e.message || "The filter was refused.") :
      (e && e.message) || String(e);
    error.textContent = why + (code === "invalid" ? "" : " Retrying every " + EVERY_MS / 1000 + " s.");
    error.hidden = false;
    if (!last) { summary.textContent = ""; table.hidden = true; }
  }

  function query(opts) {
    var q = { state: state.value };
    var a = author.value.trim();
    if (a) q.author = a;
    if (opts && opts.refresh) q.refresh = true;
    return q;
  }

  function load(opts) {
    if (!window.mmux || !mmux.app) { fail({ message: "The mmux panel bridge is missing." }); return Promise.resolve(); }
    var my = ++seq;
    return mmux.app.request("prs", "prs.list", query(opts), { timeout: TIMEOUT_MS }).then(
      function (r) { if (my === seq) draw(r || {}); },
      function (e) { if (my === seq) fail(e); }
    );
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
    load({ refresh: true }).then(function () { refresh.removeAttribute("aria-busy"); });
    schedule();
  });
  state.addEventListener("change", function () { load(); schedule(); });
  author.addEventListener("change", function () { load(); schedule(); });
  drafts.addEventListener("change", function () { if (last) draw(last); });

  window.addEventListener("mmux:theme", function (ev) {
    applyTheme((ev && ev.detail) || (window.mmux && mmux.app && mmux.app.theme));
  });

  if (window.mmux && mmux.app) applyTheme(mmux.app.theme);
  load();
  schedule();
})();
