import { App } from "./vendor/mmux-app-sdk.mjs";
import { mkdir, open, readdir, rename, lstat } from "node:fs/promises";
import { constants } from "node:fs";
import { join } from "node:path";
const app = new App();
await app.ready();
const dir = join(process.env.MMUX_APP_STATE, "outbox");
await mkdir(dir, { recursive: true, mode: 0o700 });
console.log("Publish finished proofs from " + dir);
async function post(name) {
  const file = join(dir, name);
  const st = await lstat(file);
  if (!st.isFile() || st.size > 8388608 || Date.now() - st.mtimeMs < 1200) return;
  const handle = await open(file, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
  let bytes;
  try {
    const info = await handle.stat();
    if (!info.isFile() || info.size !== st.size || info.ino !== st.ino) return;
    bytes = Buffer.alloc(info.size);
    if ((await handle.read(bytes)).bytesRead !== info.size) return;
  } finally {
    await handle.close();
  }
  const magic = bytes.subarray(0, 8).toString("hex");
  const type =
    magic === "89504e470d0a1a0a" ? "image/png" : magic.startsWith("ffd8ff") ? "image/jpeg" : null;
  if (!type) return;
  const { id } = await app.blobs.put(bytes, { type, name });
  await app.request(
    { role: "index" },
    "proof.add",
    { id, name, size: bytes.length },
    { durable: true, timeout: "15s" },
  );
  const latest = await lstat(file);
  if (latest.ino === st.ino && latest.mtimeMs === st.mtimeMs)
    await rename(file, file + "." + id.slice(7, 15) + ".sent");
}
await app.loop(async () => {
  for (const name of await readdir(dir)) {
    if (!/^[^.].*\.(jpg|jpeg|png)$/i.test(name)) continue;
    try {
      await post(name);
    } catch (e) {
      console.warn(e.message);
    }
  }
  await app.sleep(3000);
});
