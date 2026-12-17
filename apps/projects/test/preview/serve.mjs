// Look at the panels in a browser without mmux: node apps/projects/test/preview/serve.mjs [port]
// then open http://127.0.0.1:<port>/overview.html or /project.html?node=omarchy&ws=payments
// (node=anvil: a machine that is not a project machine; node=atlas: two projects in worktrees,
// &path=/home/you/.mmux/worktrees/search: the terminal is in search's worktree).
// The pages are web/*.html with mock.js (the bridge over the real hub logic and sample data) first.
import { readFile } from "node:fs/promises";
import { createServer } from "node:http";
import { extname, join, normalize } from "node:path";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("../../", import.meta.url));
const port = Number(process.argv[2] ?? 8765);
const stub = "/test/preview/stub.mjs";
const IMPORTS = JSON.stringify({ imports: Object.fromEntries(["node:fs/promises", "node:os", "node:path", "node:net", "node:fs", "node:crypto", "node:readline"].map((m) => [m, stub])) });
const types = { ".html": "text/html", ".js": "text/javascript", ".mjs": "text/javascript", ".css": "text/css" };

createServer(async (req, res) => {
  const path = normalize(decodeURIComponent(new URL(req.url, "http://x").pathname)).replace(/^\/+/, "");
  try {
    let file;
    let body;
    if (/^[a-z]+\.html$/.test(path)) {
      file = join(root, "web", path);
      body = (await readFile(file, "utf8"))
        .replace('<script src="common.js"></script>', `<script type="importmap">${IMPORTS}</script>\n<script type="module" src="/test/preview/mock.js"></script>\n<script defer src="/web/common.js"></script>`)
        .replace(/<script src="([a-z]+\.js)"><\/script>/g, '<script defer src="/web/$1"></script>')
        .replace('href="common.css"', 'href="/web/common.css"');
    } else {
      file = join(root, path);
      if (!file.startsWith(root)) throw new Error("outside");
      body = await readFile(file);
    }
    res.writeHead(200, { "content-type": types[extname(file)] ?? "application/octet-stream" });
    res.end(body);
  } catch {
    res.writeHead(404);
    res.end("not found");
  }
}).listen(port, "127.0.0.1", () => console.log(`http://127.0.0.1:${port}/overview.html  ·  /project.html?node=omarchy`));
