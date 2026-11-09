// fs/promises writes, like herdr-app: only under appHome(). Escapes must reject; the test checks the disk too.
import { View, div } from "gpui-kit";
import { appHome } from "herdr";
import * as fs from "fs/promises";

async function rejects(what, p) {
  try {
    await p;
  } catch (e) {
    return String(e && e.message || e);
  }
  throw new Error(`${what}: resolved, want a rejection`);
}

export default class Fs extends View {
  init(_props, cx) {
    this.state = "running";
    cx.spawn(async (cx) => {
      const home = appHome();
      const dir = `${home}/cache/c-fs/deep`;
      await fs.mkdir(dir, { recursive: true });
      await fs.mkdir(dir, { recursive: true }); // recursive accepts an existing folder
      await fs.writeFile(`${dir}/note.txt`, "hello");
      await fs.writeFile(`${dir}/bytes.bin`, new Uint8Array([0, 1, 254, 255]));
      if ((await fs.readFile(`${dir}/note.txt`, "utf8")) !== "hello") throw new Error("text round trip");
      const bytes = await fs.readFile(`${dir}/bytes.bin`);
      if (Array.from(bytes).join(",") !== "0,1,254,255") throw new Error(`bytes round trip: ${Array.from(bytes)}`);
      await fs.writeFile("cache/c-fs/relative.txt", "rel"); // relative to the home
      if (!(await fs.exists(`${home}/cache/c-fs/relative.txt`))) throw new Error("relative write");
      await fs.unlink(`${dir}/note.txt`);
      if (await fs.exists(`${dir}/note.txt`)) throw new Error("unlink left the file");
      await fs.unlink(`${dir}/bytes.bin`);
      await fs.rmdir(dir);
      if (await fs.exists(dir)) throw new Error("rmdir left the folder");
      const out = [];
      out.push(await rejects("write via ..", fs.writeFile(`${home}/../c-fs-escape.txt`, "x")));
      out.push(await rejects("write absolute outside", fs.writeFile("/tmp/c-fs-escape.txt", "x")));
      out.push(await rejects("mkdir outside", fs.mkdir(`${home}/../c-fs-escape-dir`, { recursive: true })));
      out.push(await rejects("write through a symlinked folder", fs.writeFile(`${home}/link-out/escape.txt`, "x")));
      out.push(await rejects("mkdir through a symlinked folder", fs.mkdir(`${home}/link-out/sub`, { recursive: true })));
      out.push(await rejects("write to a dangling symlink", fs.writeFile(`${home}/dangling`, "x")));
      out.push(await rejects("unlink outside", fs.unlink(`${home}/../c-fs-keep.txt`)));
      out.push(await rejects("rmdir the home", fs.rmdir(home)));
      out.push(await rejects("unlink a folder", fs.unlink(`${home}/cache`)));
      for (const m of out.slice(0, 8))
        if (!/^EACCES/.test(m)) throw new Error(`want EACCES, got ${m}`);
      this.state = "fs ok";
      cx.notify();
    });
  }
  render() {
    return div().child(this.state);
  }
}
