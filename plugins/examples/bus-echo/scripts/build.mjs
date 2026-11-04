// Build a self-contained plugin dir: tsc -> dist/main.mjs (src is .mts: ESM
// without a package.json), then vendor the SDK as
// dist/mmux-sdk.mjs so the installed plugin needs no node_modules. Uses the
// SDK's own TypeScript (run `npm ci` in sdk/ts first).
import { execFileSync } from "node:child_process";
import { copyFileSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const sdk = join(root, "../../../sdk/ts");
execFileSync("npm", ["run", "build"], { cwd: sdk, stdio: "inherit" });
execFileSync(process.execPath, [join(sdk, "node_modules/typescript/bin/tsc"), "-p", root], { stdio: "inherit" });
copyFileSync(join(sdk, "dist/index.js"), join(root, "dist/mmux-sdk.mjs"));
const main = join(root, "dist/main.mjs");
writeFileSync(main, readFileSync(main, "utf8").replaceAll('from "@mmux/plugin-sdk"', 'from "./mmux-sdk.mjs"'));
console.log("built dist/main.mjs + dist/mmux-sdk.mjs");
