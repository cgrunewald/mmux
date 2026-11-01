// Build a self-contained plugin dir: tsc -> dist/main.js, then vendor the SDK as
// dist/mmux-sdk.js so the installed plugin needs no node_modules.
import { execFileSync } from "node:child_process";
import { copyFileSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const sdk = join(root, "../../../sdk/ts");
execFileSync("npm", ["run", "build"], { cwd: sdk, stdio: "inherit" });
execFileSync(join(root, "node_modules/.bin/tsc"), ["-p", root], { stdio: "inherit" });
// .mjs so node treats them as ES modules even without a package.json (installed copy).
copyFileSync(join(sdk, "dist/index.js"), join(root, "dist/mmux-sdk.mjs"));
const js = join(root, "dist/main.js");
const main = join(root, "dist/main.mjs");
writeFileSync(main, readFileSync(js, "utf8").replaceAll('from "@mmux/plugin-sdk"', 'from "./mmux-sdk.mjs"'));
rmSync(js);
console.log("built dist/main.mjs + dist/mmux-sdk.mjs");
