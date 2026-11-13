import { randomUUID } from "node:crypto";
import { readFile, rename, writeFile, mkdir } from "node:fs/promises";
import { join } from "node:path";

export const colors = ["lemon", "rose", "mint", "sky", "lilac", "paper"];
const valid = (ok, msg) => {
  if (!ok) throw new Error(msg);
};
export function revise(state, input, author, now = Date.now()) {
  const { op, id, rev, text, color, x, y, kind } = input || {};
  const cards = state.cards.slice();
  const i = cards.findIndex((c) => c.id === id);
  const creating = op === "add";
  if (creating) {
    valid(cards.length < 240, "Board full. Delete a finished card first.");
  } else {
    valid(i >= 0, "Card no longer exists. Refresh the board.");
    valid(cards[i].rev === rev, "A teammate changed this card. Refresh before saving.");
  }
  const n = cards.length;
  const c = creating
    ? {
        id: randomUUID(),
        text: "",
        kind: "task",
        done: false,
        color: colors[n % colors.length],
        x: (n % 3) * 274,
        y: Math.floor(n / 3) * 202,
        author,
        rev: 0,
      }
    : { ...cards[i] };
  if (creating && x === undefined && y === undefined) {
    // Place CLI cards next to the first one, even after a drag, delete or an off-origin start.
    const origin = cards[0] || { x: 0, y: 0 };
    for (let slot = 0; ; slot++) {
      c.x = origin.x + (slot % 3) * 274;
      c.y = origin.y + Math.floor(slot / 3) * 202;
      if (!Number.isSafeInteger(c.x) || !Number.isSafeInteger(c.y))
        throw Error("Choose a position closer to the origin");
      if (!cards.some((other) => Math.abs(other.x - c.x) < 260 && Math.abs(other.y - c.y) < 190)) break;
    }
  }
  if (creating || op === "edit") {
    valid(typeof text === "string" && text.trim() && text.length <= 600, "Write 1–600 characters.");
    c.text = text.trim();
    if (kind !== undefined) {
      valid(["task", "note"].includes(kind), "Choose task or note");
      c.kind = kind;
      if (kind === "note") c.done = false;
    }
    if (color !== undefined) {
      valid(colors.includes(color), "Unknown color");
      c.color = color;
    }
  }
  if (op === "move" || (creating && (x !== undefined || y !== undefined))) {
    valid(
      [x, y].every((v) => Number.isFinite(v) && Math.abs(v) <= Number.MAX_SAFE_INTEGER),
      "Choose finite coordinates",
    );
    Object.assign(c, { x: Math.round(x), y: Math.round(y) });
  }
  if (op === "check") {
    valid(c.kind === "task" && typeof input.done === "boolean", "Choose an open or completed task");
    c.done = input.done;
  }
  valid(["add", "move", "edit", "check", "delete"].includes(op), "Unknown board operation");
  c.tags = [
    ...new Set(
      Array.from(c.text.matchAll(/(?:^|\s)@([\w.-]{1,48})/g), (m) =>
        m[1].replace(/[.]+$/, "").toLowerCase(),
      ).filter(Boolean),
    ),
  ];
  c.rev++;
  c.by = author;
  c.updated = now;
  if (op === "delete") cards.splice(i, 1);
  else if (creating) cards.push(c);
  else cards[i] = c;
  const next = { version: state.version + 1, cards };
  valid(Buffer.byteLength(JSON.stringify(next)) < 215000, "Board storage full. Shorten or remove a note.");
  return next;
}
export async function openBoard(dir, notify = () => {}) {
  await mkdir(dir, { recursive: true, mode: 0o700 });
  const path = join(dir, "canvas.json");
  let state;
  try {
    state = JSON.parse(await readFile(path, "utf8"));
  } catch (e) {
    if (e.code !== "ENOENT") throw e;
    state = { version: 0, cards: [] };
  }
  let tail = Promise.resolve();
  const change = async (data, from) => {
    const next = revise(state, data, from);
    const tmp = path + ".new";
    await writeFile(tmp, JSON.stringify(next), { mode: 0o600 });
    await rename(tmp, path);
    const old = state;
    state = next;
    const card = data.op === "add" ? next.cards.at(-1) : next.cards.find((c) => c.id === data.id);
    const tags = card?.tags.filter((t) => !old.cards.find((c) => c.id === card.id)?.tags.includes(t)) || [];
    Promise.resolve()
      .then(() => notify(next.version, tags, from))
      .catch((e) => console.warn(e.message));
    return { version: next.version, card: card || null };
  };
  return {
    list: () => state,
    edit(data, from) {
      const result = tail.then(() => change(data, from));
      tail = result.catch(() => {});
      return result;
    },
  };
}
