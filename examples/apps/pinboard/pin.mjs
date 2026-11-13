#!/usr/bin/env node
import { send } from "./socket.mjs";
const [op = "list", ...args] = process.argv.slice(2);
try {
  const input =
    op === "add"
      ? { op, text: args.join(" ") }
      : op === "list"
        ? { op }
        : JSON.parse([op, ...args].join(" "));
  const result = await send(input);
  if (input.op === "list" && args[0])
    result.cards = result.cards.filter((c) => c.tags.includes(args[0].replace(/^@/, "").toLowerCase()));
  console.log(JSON.stringify(result));
} catch (e) {
  console.error(e.message);
  process.exitCode = 1;
}
