import { App } from "./vendor/mmux-app-sdk.mjs";
import { openBoard } from "./model.mjs";
const app = new App();
await app.ready();
const model = await openBoard(process.env.MMUX_APP_STATE, async (version, tags, from) => {
  const calls = [app.signal("mac", "pins.changed", { version })];
  if (tags.length)
    calls.push(
      app.signal("mac", "pins.mention", {
        title: "Pinboard · " + from,
        body: "Handed off to " + tags.map((t) => "@" + t).join(", "),
      }),
    );
  await Promise.all(calls);
});
await app.serve("pins.list", () => model.list());
await app.serve("pins.edit", (m) => model.edit(m.data, m.from || "mac"));
await app.serve(
  "pins.summary",
  () => model.list().cards.filter((c) => c.kind === "task" && !c.done).length + " open",
);
await app.run();
