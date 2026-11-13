import { App } from "./vendor/mmux-app-sdk.mjs";
import { listen } from "./socket.mjs";
const app = new App();
await app.ready();
await listen(process.env.MMUX_APP_STATE, (data) =>
  app.request({ role: "board" }, data.op === "list" ? "pins.list" : "pins.edit", data, { timeout: "12s" }),
);
await app.run();
