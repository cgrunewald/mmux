import { App } from "./vendor/mmux-app-sdk.mjs";
const app = new App();
await app.ready();
const kv = app.fleetKv;
let proofs = (await kv.get("proofs"))?.value || [];
const fresh = (p) => p.at > Date.now() - 7 * 86400000;
let tail = Promise.resolve();
async function add(m) {
  const { id, name, size } = m.data || {};
  if (
    !/^sha256-[0-9a-f]{64}$/.test(id) ||
    typeof name !== "string" ||
    !Number.isSafeInteger(size) ||
    size < 1 ||
    size > 8388608
  )
    throw Error("Invalid proof");
  const proof = { id, name: name.slice(0, 96), size, from: m.from, at: Date.now() };
  const next = [proof, ...proofs.filter((p) => p.id !== id && fresh(p))].slice(0, 60);
  await kv.put("proofs", next);
  proofs = next;
  app.signal("mac", "proof.changed", { id }).catch(() => {});
  return proof;
}
await app.serve("proof.add", (m) => {
  const task = tail.then(() => add(m));
  tail = task.catch(() => {});
  return task;
});
await app.serve("proof.list", () => ({ rows: proofs.filter(fresh) }));
await app.run();
