import { spawnSync } from "node:child_process";
import { fleet, until } from "./fleet.mjs";
import assert from "node:assert/strict";
import { copyFile, readFile } from "node:fs/promises";
const f = await fleet();
try {
  const nodes = Object.keys(f.ready);
  console.log("Installed on", nodes);
  await until(async () => (await f.call("sonar", "echo.map")).rows.length === nodes.length);
  const map = await f.call("sonar", "echo.map", { refresh: true });
  assert.deepEqual(map.rows.map((x) => x.name).sort(), nodes.sort());
  console.log(
    "Round trips",
    map.rows.map((r) => [r.name, r.samples.at(-1).ms]),
  );
  const { card } = await f.agent("devbox-7", { op: "add", text: "Review @Ada", x: -1800, y: 42 });
  assert.deepEqual(card.tags, ["ada"]);
  for (const n of nodes) {
    const s = await f.agent(n, { op: "list" });
    assert.equal(s.cards[0].id, card.id);
    await f.agent(n, { op: "add", text: "Note from " + n });
  }
  const moved = await f.agent("atlas", { op: "move", id: card.id, rev: card.rev, x: 90, y: -84 });
  assert.equal(moved.card.rev, 2);
  await assert.rejects(f.call("pinboard", "pins.edit", { op: "delete", id: card.id, rev: 1 }));
  const done = await f.call("pinboard", "pins.edit", { op: "check", id: card.id, rev: 2, done: true });
  assert.equal(done.card.done, true);
  assert.equal((await f.agent("omarchy", { op: "list" })).cards.length, 6);
  const mcp = spawnSync(process.execPath, ["examples/apps/pinboard/mcp.mjs"], {
    env: { ...process.env, PINBOARD_DIR: f.ready.atlas.pen },
    input:
      [
        { id: 0, method: "initialize" },
        { id: 1, method: "tools/list" },
        {
          id: 2,
          method: "tools/call",
          params: { name: "pin_add", arguments: { text: "Audit with @maya" } },
        },
      ]
        .map((x) => JSON.stringify({ jsonrpc: "2.0", ...x }))
        .join("\n") + "\n",
    encoding: "utf8",
    timeout: 25000,
  });
  assert.equal(mcp.status, 0, mcp.stderr);
  const replies = mcp.stdout
    .trim()
    .split("\n")
    .map((line) => JSON.parse(line));
  assert.equal(replies[1].result.tools.length, 6);
  assert.deepEqual(JSON.parse(replies[2].result.content[0].text).card.tags, ["maya"]);
  const cli = spawnSync(process.execPath, ["examples/apps/pinboard/pin.mjs", "list", "@maya"], {
    env: { ...process.env, PINBOARD_DIR: f.ready["devbox-7"].pen },
    encoding: "utf8",
    timeout: 25000,
  });
  assert.equal(cli.status, 0, cli.stderr);
  assert.equal(JSON.parse(cli.stdout).cards[0].author, "atlas");
  console.log("MCP → CLI cross-node handoff passed");
  console.log("Board edit, remote read/write, mention, stale conflict, completion passed");
  const source = "docs/screenshots/icon.png";
  await copyFile(source, f.ready["devbox-7"].outbox + "/Icon.png");
  const proof = await until(async () => (await f.call("parcel", "proof.list")).rows[0]);
  assert.equal(proof.from, "devbox-7");
  assert.deepEqual(await f.blob(proof.id, proof.size), await readFile(source));
  console.log("Verified image delivery", proof.id);
} finally {
  await f.close();
}
