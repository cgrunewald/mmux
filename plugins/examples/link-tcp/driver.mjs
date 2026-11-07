#!/usr/bin/env node
// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Calvin Grunewald
//
// Permission is hereby granted, free of charge, to any person obtaining a copy of this software
// and associated documentation files (the "Software"), to deal in the Software without
// restriction, including without limitation the rights to use, copy, modify, merge, publish,
// distribute, sublicense, and/or sell copies of the Software, and to permit persons to whom the
// Software is furnished to do so, subject to the following conditions: The above copyright
// notice and this permission notice shall be included in all copies or substantial portions of
// the Software. THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND.
//
// link-tcp: an mmux link driver (newline JSON on stdio) that carries frames over plain TCP as a
// 4-byte big-endian length + payload. Node >= 22, no npm dependencies.
//
//   bus <-> stdin/stdout JSON lines <-> driver.mjs <-> tcp [len u32 BE | bytes]... <-> peer
//
// Dial:   {"op":"dial","conn":1,"url":"tcp://host:port"} -> {"op":"open","conn":1} | closed
//         Through an HTTP CONNECT proxy when the dial says proxy:"http://host:port" or "env",
//         or when $HTTPS_PROXY is set (empty = off).
// Listen: start with --listen tcp://127.0.0.1:0; ready reports the bound URL; inbound conns are
//         announced (accept, ids from 2^32) once the bus sends {"op":"listen"}.

import net from "node:net";
import readline from "node:readline";

const MAX_FRAME = 1 << 20;
const args = process.argv.slice(2);
const flag = (name) => {
  const i = args.indexOf(name);
  return i >= 0 ? args[i + 1] : undefined;
};
const name = flag("--name") ?? "link-tcp";
const listenUrl = flag("--listen");

const send = (m) => process.stdout.write(JSON.stringify(m) + "\n");
const log = (level, msg) => send({ op: "log", level, msg });

/** conn id -> socket */
const conns = new Map();

function hostPort(url) {
  const u = new URL(url);
  if (u.protocol !== "tcp:" || !u.port) throw new Error(`${url}: want tcp://host:port`);
  return { host: u.hostname.replace(/^\[|\]$/g, ""), port: Number(u.port) };
}

function proxyFor(dialProxy) {
  const p = dialProxy && dialProxy !== "env" ? dialProxy : process.env.HTTPS_PROXY || process.env.https_proxy;
  if (!p) return null;
  const u = new URL(p.includes("://") ? p : `http://${p}`);
  return { host: u.hostname.replace(/^\[|\]$/g, ""), port: Number(u.port || 80) };
}

/** Wire a connected socket to conn `id`; `pending` = bytes already read past a CONNECT reply. */
function attach(id, sock, pending = Buffer.alloc(0)) {
  conns.set(id, sock);
  let buf = pending;
  let reason = "eof";
  const drain = () => {
    while (buf.length >= 4) {
      const len = buf.readUInt32BE(0);
      if (len > MAX_FRAME) {
        reason = "frame too large";
        sock.destroy();
        return;
      }
      if (buf.length < 4 + len) return;
      send({ op: "frame", conn: id, b64: buf.subarray(4, 4 + len).toString("base64") });
      buf = buf.subarray(4 + len);
    }
  };
  sock.on("data", (d) => {
    buf = buf.length ? Buffer.concat([buf, d]) : d;
    drain();
  });
  sock.on("error", (e) => (reason = e.message));
  sock.on("close", () => {
    if (conns.get(id) === sock) {
      conns.delete(id);
      send({ op: "closed", conn: id, reason });
    }
  });
  drain();
}

/** Connect directly, or CONNECT through a proxy; resolves [socket, bytes after the reply]. */
function connect(target, proxy) {
  return new Promise((resolve, reject) => {
    const sock = net.connect(proxy ?? target);
    sock.once("error", reject);
    sock.once("connect", () => {
      if (!proxy) {
        sock.off("error", reject);
        return resolve([sock, Buffer.alloc(0)]);
      }
      const hp = `${target.host.includes(":") ? `[${target.host}]` : target.host}:${target.port}`;
      sock.write(`CONNECT ${hp} HTTP/1.1\r\nHost: ${hp}\r\n\r\n`);
      let head = Buffer.alloc(0);
      const onData = (d) => {
        head = Buffer.concat([head, d]);
        const end = head.indexOf("\r\n\r\n");
        if (end < 0) {
          if (head.length > 8192) sock.destroy(new Error("proxy: reply too long"));
          return;
        }
        sock.off("data", onData);
        sock.off("error", reject);
        const status = head.subarray(0, end).toString("latin1").split("\r\n")[0];
        if (status.split(" ")[1] !== "200") {
          sock.destroy();
          return reject(new Error(`proxy: ${status}`));
        }
        resolve([sock, head.subarray(end + 4)]);
      };
      sock.on("data", onData);
    });
  });
}

let server = null;
let boundUrl = null;
const listening = listenUrl
  ? new Promise((resolve, reject) => {
      const { host, port } = hostPort(listenUrl);
      server = net.createServer({ pauseOnConnect: true });
      server.once("error", reject);
      server.listen(port, host, () => {
        const a = server.address();
        boundUrl = `tcp://${a.family === "IPv6" ? `[${a.address}]` : a.address}:${a.port}`;
        resolve();
      });
    })
  : Promise.resolve();

let nextAccept = 2 ** 32;
let accepting = false;

async function handle(m) {
  switch (m.op) {
    case "hello": {
      await listening;
      const ready = { op: "ready", name, caps: server ? ["dial", "listen"] : ["dial"] };
      if (boundUrl) ready.listen = boundUrl;
      return send(ready);
    }
    case "listen":
      if (!server) return log("warn", "listen without --listen");
      if (accepting) return;
      accepting = true;
      server.on("connection", (sock) => {
        const id = nextAccept++;
        send({ op: "accept", conn: id, remote: `${sock.remoteAddress}:${sock.remotePort}` });
        attach(id, sock);
        sock.resume();
      });
      return;
    case "dial":
      try {
        const [sock, rest] = await connect(hostPort(m.url), proxyFor(m.proxy));
        send({ op: "open", conn: m.conn });
        attach(m.conn, sock, rest);
      } catch (e) {
        send({ op: "closed", conn: m.conn, reason: String(e.message ?? e) });
      }
      return;
    case "frame": {
      const sock = conns.get(m.conn);
      if (!sock) return;
      const b = Buffer.from(m.b64 ?? "", "base64");
      const len = Buffer.alloc(4);
      len.writeUInt32BE(b.length);
      sock.write(Buffer.concat([len, b]));
      return;
    }
    case "close": {
      const sock = conns.get(m.conn);
      conns.delete(m.conn);
      sock?.end();
      return;
    }
    default:
      return log("debug", `unknown op ${m.op}`);
  }
}

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on("line", (line) => {
  let m;
  try {
    m = JSON.parse(line);
  } catch {
    return log("warn", "unparsable line from bus");
  }
  handle(m).catch((e) => log("error", String(e?.message ?? e)));
});
rl.on("close", () => process.exit(0));
