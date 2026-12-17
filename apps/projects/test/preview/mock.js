// A stand-in for the mmux panel bridge (mmux.app) over the real hub logic and the sample projects
// (test/sample.mjs), so the panels can be looked at in a plain browser: test/preview/serve.mjs.
import { sampleHub } from "../sample.mjs";

const ready = sampleHub();

const ctx = { workspace: { id: "2", index: 2, name: new URLSearchParams(location.search).get("ws") ?? "payments" }, pane: { node: new URLSearchParams(location.search).get("node") ?? "omarchy", pane: "p1" }, worktree: null, panel: { app: "projects", panel: "project" } };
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
