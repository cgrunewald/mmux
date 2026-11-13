// Fresh private loopback test fleet for each take. Uses the production web
// files unchanged and forwards panel calls to the Mac daemon's AppUiRequest.
import { fleet, until } from "../../../../examples/tests/fleet.mjs";
import { createServer } from "node:http";
import { randomUUID, createHash } from "node:crypto";
import { readFile, writeFile, copyFile, appendFile } from "node:fs/promises";
import { join } from "node:path";
import { execFile } from "node:child_process";
import { promisify } from "node:util";
import { once } from "node:events";
import assert from "node:assert/strict";
import { setTimeout as sleep } from "node:timers/promises";
const exec = promisify(execFile);
const name = process.argv[2],
  take = process.argv[3] || "1";
assert(["pinboard", "sonar", "parcel"].includes(name));
const dir = process.env.VIDEO_WORK;
const key = "/" + randomUUID() + "/";
const session = "mmux-" + name + "-" + Date.now();
const raw = join(dir, "raw", name + "-" + take);
const f = await fleet();
const files = join("examples/apps", name, "web");
const media = new Map();
const server = createServer(async (req, res) => {
  try {
    const path = req.url.slice(key.length);
    if (!req.url.startsWith(key) || req.headers.host !== host) throw Error("Invalid route");
    if (path === "bus" && req.method === "POST" && req.headers.origin === "http://" + host) {
      let s = "";
      for await (const c of req) {
        s += c;
        if (s.length > 10000) throw Error("Limit");
      }
      const { topic, data } = JSON.parse(s);
      const reply = await f.call(name, topic, data);
      if (name === "parcel") for (const row of reply.rows) media.set(row.id, row);
      res.setHeader("Content-Type", "application/json");
      return res.end(JSON.stringify(reply));
    }
    if (media.has(path)) {
      res.setHeader("Content-Type", "image/png");
      return res.end(await f.blob(path, media.get(path).size));
    }
    if (path === "host.js") {
      res.setHeader("Content-Type", "application/javascript");
      return res.end(
        `window.mmux={app:{subscribe(){return ()=>{}},blobs:{url:id=>id},request:async(role,topic,data)=>{const r=await fetch('bus',{method:'POST',body:JSON.stringify({topic,data})});if(!r.ok)throw Error(await r.text());return r.json()}}}`,
      );
    }
    if (!/^[a-z]+\.(js|css|html)$/.test(path)) throw Error("File not found");
    let text = await readFile(join(files, path), "utf8");
    if (path === "index.html") text = text.replace("<script", '<script src="host.js"></script><script');
    res.setHeader(
      "content-type",
      { js: "text/javascript", css: "text/css", html: "text/html" }[path.split(".")[1]] + ";charset=utf-8",
    );
    res.end(text);
  } catch (e) {
    res.statusCode = 400;
    res.end(e.message);
  }
});
server.listen(0, "127.0.0.1");
await once(server, "listening");
const host = "127.0.0.1:" + server.address().port;
const ab = async (...args) =>
  (
    await exec("agent-browser", ["--session", session, ...args.map(String)], { timeout: 35000 })
  ).stdout.trim();
const inspect = async (expr) => JSON.parse(await ab("eval", expr));
async function center(selector) {
  return inspect(
    "(()=>{const r=document.querySelector(" +
      JSON.stringify(selector) +
      ").getBoundingClientRect();return [Math.round(r.left+r.width/2),Math.round(r.top+r.height/2)]})()",
  );
}
const move = (x, y, ms = 600) => ab("mouse", "move", x, y, "--human", "--duration", ms);
const aim = async (sel) => move(...(await center(sel)));
async function click(sel) {
  await aim(sel);
  await sleep(190);
  await ab("click", sel);
}
let t,
  recording = false;
const wait = async (secs) => sleep(Math.max(0, t + secs * 1000 - performance.now()));
const record = async (secs, check, ok) => {
  await appendFile(
    raw + ".jsonl",
    JSON.stringify({ beat: secs, at: (performance.now() - t) / 1000, check, ok }) + "\n",
  );
  assert(ok, check);
};
const drop = (node, title) =>
  copyFile(join(dir, "assets", title + ".png"), join(f.ready[node].outbox, title + ".png"));
async function seed() {
  if (name === "pinboard") {
    for (const [node, text, color, kind] of [
      ["atlas", "Ship the new desktop icon", "lemon", "task"],
      ["mac", "Launch window\nFriday, 10 AM", "lilac", "note"],
      ["omarchy", "Run the Linux checks", "mint", "task"],
      ["beads-hub", "Refresh the docs @leo", "sky", "task"],
    ])
      await f.agent(node, { op: "add", text, color, kind });
  } else if (name === "parcel") {
    for (const [node, title] of [
      ["devbox-7", "Helix"],
      ["mac", "Tidal"],
      ["atlas", "Swell"],
    ]) {
      await drop(node, title);
      await until(async () =>
        (await f.call("parcel", "proof.list")).rows.some((r) => r.name === title + ".png"),
      );
    }
  } else {
    await until(async () => (await f.call(name, "echo.map")).rows.length === 5);
    for (let i = 0; i < 12; i++) {
      await f.call(name, "echo.map", { refresh: true });
      await sleep(1630);
    }
  }
}
async function canvas() {
  await record(1, "four starting cards", await inspect('document.querySelectorAll("article").length===4'));
  await wait(0.5);
  await move(370, 285, 880);
  await wait(2.5);
  await move(815, 410, 750);
  await wait(5.3);
  const p = exec("node", ["examples/apps/pinboard/mcp.mjs"], {
    env: { ...process.env, PINBOARD_DIR: f.ready["devbox-7"].pen },
  });
  // execFile callback is wrapped by promisify, with a child property.
  p.child.stdin.end(
    JSON.stringify({
      id: 1,
      jsonrpc: "2.0",
      method: "tools/call",
      params: { name: "pin_add", arguments: { text: "Review the final renders @maya", color: "rose" } },
    }) + "\n",
  );
  const task = JSON.parse(JSON.parse((await p).stdout).result.content[0].text).card;
  await wait(8.8);
  await record(2, "the remote task arrived", await inspect('document.body.innerText.includes("@maya")'));
  await aim("article:last-child");
  await wait(11.1);
  await click("#search");
  for (const letter of "@maya") {
    await ab("keyboard", "inserttext", letter);
    await sleep(95);
  }
  await wait(14.2);
  await record(
    3,
    "mention isolates one card",
    await inspect('document.querySelectorAll("article").length===1'),
  );
  await wait(15.4);
  await click("article button");
  await wait(17.9);
  await record(4, "completion saved", await inspect('!!document.querySelector("article.done")'));
  await click("#search");
  await ab("fill", "#search", "");
  await record(4, "board restored", await inspect('document.querySelectorAll("article").length===5'));
  await wait(21.7);
  const [x, y] = await center("article:last-child");
  await move(x, y);
  await ab("mouse", "down", "left");
  await move(x + 316, y, 1000);
  await ab("mouse", "up", "left");
  await wait(25);
  await move(1204, 687);
  const read = (await f.agent("atlas", { op: "list" })).cards.find((c) => c.id === task.id);
  await record(5, "atlas read new position and completed state", read.done && read.x !== task.x);
}
async function radar() {
  await record(1, "five machines", await inspect('document.querySelectorAll("#list button").length===5'));
  await move(544, 280, 1300);
  await wait(5);
  await click('#nodes [data-node="atlas"]');
  await record(
    2,
    "atlas selected",
    await inspect('document.querySelector("#summary").innerText.includes("atlas")'),
  );
  await wait(10.7);
  await click('#list [data-node="devbox-7"]');
  await record(
    3,
    "devbox selected",
    await inspect('document.querySelector("#summary").innerText.includes("devbox-7")'),
  );
  const count = await inspect('document.querySelectorAll("#summary circle").length');
  await wait(16.3);
  await click("#sweep");
  await wait(19.7);
  await record(
    4,
    "sweep returned a measurement",
    (await inspect('document.querySelectorAll("#summary circle").length')) > count,
  );
  await move(922, 305, 1000);
  await wait(23);
  await click('#list [data-node="omarchy"]');
  await move(1190, 664);
  await record(5, "chart present", await inspect('document.querySelectorAll("#summary circle").length>=10'));
}
async function inbox() {
  await record(1, "three proofs", await inspect('document.querySelectorAll("#strip button").length===3'));
  await move(1055, 335, 950);
  await wait(1.7);
  await click("#strip button:nth-child(2)");
  await wait(5);
  await drop("devbox-7", "Solar");
  await until(async () => (await f.call(name, "proof.list")).rows[0].name === "Solar.png");
  await click("#refresh");
  await wait(10.6);
  await record(
    2,
    "new proof arrived",
    await inspect('document.querySelector("#strip").innerText.includes("Solar")'),
  );
  await click("#strip button");
  await wait(14.4);
  await record(
    3,
    "image loaded",
    await inspect(
      'document.querySelector("#name").innerText==="Solar.png"&&document.querySelector("#image").naturalWidth===1440',
    ),
  );
  await wait(16.1);
  await aim("select");
  await ab("select", "select", "devbox-7");
  await wait(18.4);
  await record(
    4,
    "only devbox proofs",
    await inspect('document.querySelectorAll("#strip button").length===2'),
  );
  await move(810, 616, 1100);
  await wait(21.8);
  await click("summary");
  const hash =
    "sha256-" +
    createHash("sha256")
      .update(await readFile(join(dir, "assets/Solar.png")))
      .digest("hex");
  await record(
    5,
    "content address matches file",
    await inspect('document.querySelector("code").textContent==="' + hash + '"'),
  );
  await move(839, 698, 1200);
}
try {
  await seed();
  await ab("set", "viewport", 1360, 816);
  await ab("open", "http://" + host + key + "index.html");
  await sleep(1400);
  await ab("screenshot", raw + ".png");
  console.log("Ready", name, await ab("get", "title"));
  await ab("record", "start", raw + ".mp4", "--cursor", "--fps", 30);
  t = performance.now();
  recording = true;
  await move(1032, 682, 390);
  await { pinboard: canvas, sonar: radar, parcel: inbox }[name]();
  await wait(28.6);
  console.log(await ab("record", "stop"));
  recording = false;
  console.log(name, "PASS");
} finally {
  if (recording) {
    await ab("screenshot", raw + "-fail.png").catch(() => {});
    await ab("record", "stop").catch(() => {});
  }
  await ab("close").catch(() => {});
  server.close();
  await f.close();
}
