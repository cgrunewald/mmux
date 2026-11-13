import { chromium } from "playwright";
import { fleet, until } from "./fleet.mjs";
import { join, resolve } from "node:path";
import { mkdir, copyFile } from "node:fs/promises";
import { pathToFileURL } from "node:url";
import assert from "node:assert/strict";
const out = process.env.PROOF || "target/example-shots";
await mkdir(out, { recursive: true });
const browser = await chromium.launch({ channel: "chrome" });
const f = await fleet();
const problems = [];
try {
  const page = await browser.newPage({ viewport: { width: 1200, height: 760 }, deviceScaleFactor: 1 });
  page.setDefaultTimeout(8000);
  page.on("pageerror", (e) => problems.push(e.message));
  const media = {};
  await page.exposeFunction("backend", async (name, topic, data) => f.call(name, topic, data));
  await page.addInitScript(() => {
    const name = location.href.split("/").at(-3);
    window.mmux = {
      app: {
        request: (_, topic, data) => window.backend(name, topic, data),
        subscribe() {
          return () => {};
        },
        blobs: { url: (id) => window.images[id] },
      },
    };
  });
  const open = async (name) =>
    page.goto(pathToFileURL(resolve("examples/apps/" + name + "/web/index.html")).href);
  const snap = async (name) => {
    await page.waitForTimeout(180);
    const overflow = await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth);
    assert(overflow <= 1, name + " overflow " + overflow);
    await page.screenshot({ path: join(out, name + ".png") });
  };
  await open("pinboard");
  await page.waitForSelector("#start", { state: "visible" });
  await snap("empty");
  await page.click("#add");
  await page.fill("textarea", "Review the final build with @luna");
  await snap("editor");
  await page.click("#save");
  await page.waitForSelector("article");
  for (const [node, text, color] of [
    ["devbox-7", "Check the migration on Linux", "mint"],
    ["omarchy", "Ship the release notes @jamie", "sky"],
    ["atlas", "Render the launch frames", "lilac"],
    ["beads-hub", "Fix the traffic light spacing", "rose"],
    ["mac", "Sync at 14:30 UTC", "paper"],
  ]) {
    await f.agent(node, { op: "add", text, color, kind: node === "mac" ? "note" : "task" });
  }
  await page.reload();
  await page.waitForSelector("article:nth-of-type(6)");
  await snap("pins");
  await page.locator("article button").first().click();
  await page.waitForSelector("article.done");
  await page.fill("#search", "@luna");
  assert.equal(await page.locator("article").count(), 1);
  await snap("filtered");
  await page.fill("#search", "");
  const card = page.locator("article").first();
  const box = await card.boundingBox();
  await page.mouse.move(box.x + 70, box.y + 60);
  await page.mouse.down();
  await page.mouse.move(box.x + 110, box.y + 82, { steps: 12 });
  await page.mouse.up();
  await until(async () => (await f.agent("atlas", { op: "list" })).cards[0].rev === 3);
  await page.click("#fit");
  await page.click("#filter");
  await snap("open");
  await page.click("#filter");
  await card.focus();
  await page.keyboard.press("Enter");
  await page.keyboard.press("Escape");
  await page.click("#plus");
  await page.click("#minus");
  await copyFile("docs/screenshots/icon.png", f.ready.atlas.outbox + "/Design.png");
  await copyFile(
    "examples/skins/orbit/mods/orbit-rail/landscape.png",
    f.ready["devbox-7"].outbox + "/Sunrise.png",
  );
  const rows = await until(async () => {
    const { rows } = await f.call("parcel", "proof.list");
    return rows.length === 2 && rows;
  });
  for (const r of rows)
    media[r.id] = "data:image/png;base64," + (await f.blob(r.id, r.size)).toString("base64");
  await page.addInitScript((m) => (window.images = m), media);
  for (const name of ["pinboard", "sonar", "parcel"]) {
    await open(name);
    const target = { pinboard: "article", sonar: "#list button", parcel: "#strip button" }[name];
    await page.waitForSelector(target);
    if (name === "sonar") await page.waitForSelector("#list button:nth-child(5)", { timeout: 24000 });
    if (name === "sonar") {
      await page.click("#sweep");
      await page.locator(target).last().click();
    }
    if (name === "parcel") {
      await page.locator(target).last().click();
      await page.click("#zoom");
      await page.click("#zoom");
      await page.locator("select").selectOption("devbox-7");
    }
    for (const width of [1360, 768, 390, 320]) {
      await page.setViewportSize({ width, height: 816 });
      await page.emulateMedia({ reducedMotion: width < 400 ? "reduce" : "no-preference" });
      await snap(name + width);
      if (width === 320 && name === "pinboard") {
        await page.locator("article").first().click();
        await snap("phone-editor");
        await page.keyboard.press("Escape");
        await page.click("#mode");
        await snap("phone-map");
      }
    }
  }
  assert.deepEqual(problems, []);
  console.log("Panel flows passed");
} finally {
  await browser.close();
  await f.close();
}
