// A stand-in for the mmux panel bridge (mmux.app) over the real hub logic and the sample projects
// (test/sample.mjs), so the panels can be looked at in a plain browser: test/preview/serve.mjs.
import { sampleHub } from "../sample.mjs";

const ready = sampleHub();

// ?node=atlas (the machine with two projects), &path=/home/you/.mmux/worktrees/search (the
// focused terminal's worktree: that project's page)
const q = new URLSearchParams(location.search);
const node = q.get("node") ?? "omarchy";
const ctx = { workspace: { id: "2", index: 2, name: q.get("ws") ?? "payments" }, pane: { node, pane: "p1" }, worktree: q.get("path") ? { node, path: q.get("path"), branch: "main" } : null, panel: { app: "projects", panel: "project" } };
window.mmux = {
  app: {
    name: "projects",
    theme: {},
    async request(role, topic, data) {
      try { const call = await ready; return structuredClone(await call(topic, data)); } catch (e) { throw { code: e.code ?? e.kind ?? "internal", message: e.message, origin: "service" }; }
    },
    subscribe() {},
    commands: { run: async (c) => ({ ok: true, results: [{ ok: true, command: c }] }) },
    onContext(cb) { setTimeout(() => cb(ctx), 0); return () => {}; },
    context: async () => ctx,
  },
};
