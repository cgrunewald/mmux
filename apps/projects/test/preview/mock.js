// A stand-in for the mmux panel bridge (mmux.app) over the real hub logic and the sample projects
// (test/sample.mjs), so the panels can be looked at in a plain browser: test/preview/serve.mjs.
import { sampleHub } from "../sample.mjs";

const ready = sampleHub();

// ?node=atlas (the machine with two projects), &path=/home/you/.mmux/worktrees/search (the
// focused terminal's worktree: that project's page)
const q = new URLSearchParams(location.search);
// ?theme=graphite|paper: the variables the Mac app passes (WebPanel.vars), else system colors
const THEMES = {
  graphite: { bg: "#1c1f29", fg: "#dfe2ea", muted: "#9399a9", faint: "#5c6274", surface: "rgba(255,255,255,.07)", border: "rgba(255,255,255,.1)", input: "rgba(255,255,255,.36)", accent: "#8fb8ff", ok: "#9fe0c4", warn: "#f5d06a", error: "#f3a0a8" },
  paper: { bg: "#f5f5f3", fg: "#24262d", muted: "#5d6370", faint: "#9ea2ad", surface: "rgba(0,0,0,.06)", border: "rgba(0,0,0,.12)", input: "rgba(0,0,0,.43)", accent: "#345fbb", ok: "#1a7051", warn: "#6c6400", error: "#b0334c" },
};
const node = q.get("node") ?? "omarchy";
const ctx = { workspace: { id: "2", index: 2, name: q.get("ws") ?? "payments" }, pane: { node, pane: "p1" }, worktree: q.get("path") ? { node, path: q.get("path"), branch: "main" } : null, panel: { app: "projects", panel: "project" } };
window.mmux = {
  app: {
    name: "projects",
    theme: THEMES[q.get("theme") ?? ""] ?? {},
    async request(role, topic, data) {
      try { const call = await ready; return structuredClone(await call(topic, data)); } catch (e) { throw { code: e.code ?? e.kind ?? "internal", message: e.message, origin: "service" }; }
    },
    subscribe() {},
    commands: { run: async (c) => ({ ok: true, results: [{ ok: true, command: c }] }) },
    onContext(cb) { setTimeout(() => cb(ctx), 0); return () => {}; },
    context: async () => ctx,
  },
};
