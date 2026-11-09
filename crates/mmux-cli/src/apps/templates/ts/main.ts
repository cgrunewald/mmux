// {{name}}: one service for every role ({{role_list}}); MMUX_ROLE says which one this
// instance is. Runs on Node ≥ 22.18 (TypeScript types are stripped). The SDK is
// vendored (vendor/mmux-app-sdk.mjs, @mmux/app-sdk): the bundle needs no npm install.
import { App } from "../vendor/mmux-app-sdk.mjs";

const app = new App();
const server = { role: "{{first}}" };

if (app.role === "{{first}}") {
  await app.serve("{{name}}.ping", (msg) => ({ pong: app.node, got: msg.data }));
  console.log(`serving {{name}}.* as ${app.role} on ${app.node}`);
  await app.run();
} else {
  await app.loop(async () => {
    const reply = await app.request(server, "{{name}}.ping", { from: app.node }, { timeout: "10s" });
    console.log(`reply ${JSON.stringify(reply)}`);
    await app.sleep("30s");
  });
}
