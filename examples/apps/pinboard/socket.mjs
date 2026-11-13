import { createServer, createConnection } from "node:net";
import { chmod, unlink, lstat } from "node:fs/promises";
import { join } from "node:path";
import { homedir } from "node:os";
import { once } from "node:events";
export const defaultDir = join(
  process.env.XDG_STATE_HOME || join(homedir(), ".local/state"),
  "mmux/apps/pinboard/data",
);
const path = (dir) => join(dir, "pen.sock");
export async function listen(dir, dispatch) {
  const file = path(dir);
  const old = await lstat(file).catch((e) => {
    if (e.code !== "ENOENT") throw e;
  });
  if (old) {
    if (!old.isSocket() || old.uid !== process.getuid()) throw Error("Refusing to replace foreign path");
    await unlink(file);
  }
  const server = createServer((socket) => {
    let buffer = "",
      sent = false;
    socket
      .setEncoding("utf8")
      .setTimeout(16000, () => socket.destroy())
      .on("error", () => {});
    socket.on("data", async (chunk) => {
      if (sent) return;
      buffer += chunk;
      if (buffer.length > 8192) return socket.destroy();
      if (!buffer.includes("\n")) return;
      sent = true;
      try {
        const data = await dispatch(JSON.parse(buffer));
        socket.end(JSON.stringify({ data }) + "\n");
      } catch (e) {
        socket.end(JSON.stringify({ error: e.message }) + "\n");
      }
    });
  });
  server.listen(file);
  await once(server, "listening");
  await chmod(file, 0o600);
  return server;
}
export async function send(message, dir = process.env.PINBOARD_DIR || defaultDir) {
  const s = createConnection(path(dir));
  s.setTimeout(18000, () => s.destroy(Error("Board timeout")));
  s.write(JSON.stringify(message) + "\n");
  let data = "";
  for await (const b of s.setEncoding("utf8")) data += b;
  const reply = JSON.parse(data);
  if (reply.error) throw Error(reply.error);
  return reply.data;
}
