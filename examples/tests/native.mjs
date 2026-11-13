// Package real daemon replies for the Mac offscreen fixture runner. The VM
// renders native WebKit panels without needing a live external network.
import { fleet, until } from "./fleet.mjs";
import { mkdir, copyFile, writeFile, cp } from "node:fs/promises";
import { join, resolve } from "node:path";
const out = resolve(process.argv[2] || "target/example-fixture");
await mkdir(join(out, "blobs"), { recursive: true });
const f = await fleet();
try {
  const names = ["atlas", "devbox-7", "omarchy", "mac", "beads-hub"];
  for (const [idx, name] of names.entries()) {
    await f.agent(name, {
      op: "add",
      kind: idx === 1 ? "note" : "task",
      text: [
        "Share the final proof with @mina",
        "New builds go to the staging mesh",
        "Verify both Linux targets",
        "Sign the Mac build @leo",
        "Confirm the upgrade path",
      ][idx],
    });
  }
  await copyFile(
    "examples/skins/orbit/mods/orbit-rail/landscape.png",
    join(f.ready.atlas.outbox, "Skyline.png"),
  );
  const { rows } = await until(async () => {
    const list = await f.call("parcel", "proof.list");
    return list.rows.length && list;
  });
  for (const r of rows) await writeFile(join(out, "blobs", r.name), await f.blob(r.id, r.size));
  await until(async () => (await f.call("sonar", "echo.map")).rows.length === 5);
  const apps = [];
  for (const [name, role, id, topic] of [
    ["pinboard", "board", "canvas", "pins.list"],
    ["sonar", "station", "map", "echo.map"],
    ["parcel", "index", "inbox", "proof.list"],
  ]) {
    const title = name[0].toUpperCase() + name.slice(1);
    await cp("examples/apps/" + name + "/web", join(out, name, "web"), { recursive: true });
    apps.push({
      name,
      version: "1.0.0",
      tree8: "42a16eb7",
      installed_ms: 1767225600000,
      panels: [{ name: id, title, entry: "web/index.html" }],
      files: name,
      blobs: "blobs",
      instances: [{ role, node: "atlas", state: "running", since_ms: 1767225600000 }],
      replies: { [role + " " + topic]: await f.call(name, topic) },
    });
  }
  await copyFile("crates/mmux-ffi/fixtures/three-hosts.json", join(out, "base.json"));
  await writeFile(join(out, "gallery.json"), JSON.stringify({ base: "base.json", apps }));
} finally {
  await f.close();
}
