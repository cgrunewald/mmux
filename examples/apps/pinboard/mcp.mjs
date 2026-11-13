#!/usr/bin/env node
// Opt-in MCP stdio adapter. Only the local Pinboard agent socket is accessible.
import { createInterface } from "node:readline";
import { send } from "./socket.mjs";
const actions = {
  list: ["Read notes and tasks. Use id and rev for edits.", {}],
  add: [
    "Create a task or note. Use @name to tag a human.",
    { text: "string", kind: "string", color: "string", x: "number", y: "number" },
  ],
  edit: [
    "Replace text. Preserve mentions that still apply.",
    { id: "string", rev: "integer", text: "string", kind: "string", color: "string" },
  ],
  move: ["Move a card on the shared canvas.", { id: "string", rev: "integer", x: "number", y: "number" }],
  check: ["Complete or reopen a task.", { id: "string", rev: "integer", done: "boolean" }],
  delete: ["Permanently remove one card. Confirm with the user first.", { id: "string", rev: "integer" }],
};
const tools = Object.entries(actions).map(([op, [description, fields]]) => ({
  name: "pin_" + op,
  description,
  inputSchema: {
    type: "object",
    additionalProperties: false,
    properties: Object.fromEntries(Object.entries(fields).map(([k, type]) => [k, { type }])),
    required: Object.keys(fields).filter(
      (k) => !["kind", "color"].includes(k) && (op !== "add" || k === "text"),
    ),
  },
}));
for await (const line of createInterface({ input: process.stdin })) {
  let id = null;
  try {
    const msg = JSON.parse(line);
    if (msg.id === undefined) continue;
    id = msg.id;
    let result;
    if (msg.method === "initialize")
      result = {
        protocolVersion: ["2025-11-25", "2025-06-18", "2025-03-26"].includes(msg.params?.protocolVersion)
          ? msg.params.protocolVersion
          : "2024-11-05",
        capabilities: { tools: {} },
        serverInfo: { name: "pinboard", version: "1.0.0" },
      };
    else if (msg.method === "tools/list") result = { tools };
    else if (msg.method === "ping") result = {};
    else if (msg.method === "tools/call" && tools.some((t) => t.name === msg.params?.name)) {
      try {
        const reply = await send({ ...msg.params.arguments, op: msg.params.name.slice(4) });
        result = { content: [{ type: "text", text: JSON.stringify(reply) }] };
      } catch (e) {
        result = { isError: true, content: [{ type: "text", text: e.message }] };
      }
    } else {
      console.log(
        JSON.stringify({ jsonrpc: "2.0", id, error: { code: -32601, message: "Unknown method or tool" } }),
      );
      continue;
    }
    console.log(JSON.stringify({ jsonrpc: "2.0", id, result }));
  } catch (e) {
    console.log(JSON.stringify({ jsonrpc: "2.0", id, error: { code: -32700, message: e.message } }));
  }
}
