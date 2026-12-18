import { chromium } from "../../examples/tests/node_modules/playwright/index.mjs";
import { mkdir } from "node:fs/promises";
import assert from "node:assert/strict";
import { resolve } from "node:path";
const root = process.env.SITE_URL || "http://127.0.0.1:48511";
const dest = resolve("target/site-checks");
await mkdir(dest, { recursive: true });
const browser = await chromium.launch({ channel: "chrome" });
const errors = [];
const sizes = [
  [320, 720],
  [390, 844],
  [768, 980],
  [1440, 960],
  [1920, 1080],
];
try {
  for (const [width, height] of sizes) {
    const page = await browser.newPage({
      viewport: { width, height },
      colorScheme: width % 3 ? "light" : "dark",
      reducedMotion: "reduce",
      permissions: ["clipboard-read", "clipboard-write"],
    });
    page.on("pageerror", (e) => errors.push(e.message));
    page.setDefaultTimeout(7000);
    await page.goto(root);
    await page.evaluate(() => document.fonts.ready);
    const shot = async (name) => {
      await page.waitForTimeout(160);
      const bad = await page.evaluate(() =>
        [
          ...document.querySelectorAll(
            "html,body,main,section,header,nav,footer,dialog[open],.code,button,summary",
          ),
        ]
          .filter((e) => e.clientWidth > 0 && e.scrollWidth > e.clientWidth + 2)
          .map((x) => x.outerHTML.slice(0, 60)),
      );
      assert.deepEqual(bad, [], name + width + JSON.stringify(bad));
      await page.screenshot({ path: dest + "/" + width + "-" + name + ".png" });
    };
    await shot("hero");
    if (width <= 800) {
      await page.click(".menu");
      await shot("menu");
      await page.click('nav a[href="#skins"]');
      assert.equal(await page.getAttribute(".menu", "aria-expanded"), "false");
    }
    for (const skin of ["atlas", "proof", "orbit"]) {
      await page.click('[data-skin="' + skin + '"]');
      await page.evaluate(() => document.querySelector("#enlarge img").decode());
      assert.equal(await page.getAttribute("#enlarge img", "src"), "media/" + skin + ".png");
      await shot(skin);
    }
    await page.click("#enlarge");
    await shot("fullscreen");
    await page.keyboard.press("Escape");
    await page.click("#skin-guide");
    await shot("skin-install");
    await page.click("#guide .code button");
    assert.match(await page.evaluate(() => navigator.clipboard.readText()), /herdr use orbit/);
    await page.keyboard.press("Escape");
    await page.click("#simulate");
    await shot("offline");
    await page.click("#simulate");
    assert.match(await page.innerText("#network-note"), /resumed/);
    for (const name of ["sonar", "parcel", "projects", "pinboard"]) {
      await page.click('[data-app="' + name + '"]');
      await page.evaluate(() => document.querySelector("#app-film img").decode());
      assert.equal(await page.getAttribute("#app-film", "data-film"), name);
      await shot("app-" + name);
    }
    await page.click("#app-guide");
    await shot("app-install");
    await page.click("#guide .close");
    await page.click("details:nth-child(2) summary");
    await shot("details");
    await page.click(".hero .light");
    await shot("download");
    assert.match(await page.getAttribute("#download .button", "href"), /0\.6\.1\.dmg$/);
    // films play inline, in place of the still
    await page.click("#app-film");
    await page.waitForFunction(() => document.querySelector(".app-preview video")?.currentTime > 0.1);
    await shot("playback");
    await page.click('[data-app="sonar"]');
    await page.locator(".app-preview video").waitFor({ state: "detached" });
    assert.equal(await page.locator("video").count(), 0);
    console.log(width, "PASS");
    await page.close();
  }
  // one at a time: a simple local server stalls four parallel video streams
  for (const name of ["skins", "pinboard", "sonar", "parcel", "projects"]) {
    {
      const page = await browser.newPage();
      await page.goto(root);
      await page.click('.films [data-film="' + name + '"]');
      await page.waitForFunction(() => document.querySelector("video")?.ended, null, { timeout: 65000 });
      const info = await page.evaluate(() => {
        const v = document.querySelector("video");
        return [v.videoWidth, v.videoHeight, Math.round(v.duration)];
      });
      assert.deepEqual(info, [1920, 1080, { skins: 34, pinboard: 35, sonar: 40, parcel: 30, projects: 51 }[name]]);
      console.log(name, "played to end");
      await page.close();
    }
  }
  assert.deepEqual(errors, []);
} finally {
  await browser.close();
}
