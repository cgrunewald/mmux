// A service for the loop + SIGTERM tests. MODE=finish: each run makes one request (the fake daemon
// answers slowly) and prints "done <n>", then sleeps 10 s. MODE=hang: the run never ends.
import { App } from "../../dist/index.js";

const app = new App();
let n = 0;
app.loop(async () => {
  n += 1;
  process.stdout.write(`start ${n}\n`);
  if (process.env.MODE === "hang") await new Promise(() => {});
  await app.request({ role: "server" }, "beads.slow", { n });
  process.stdout.write(`done ${n}\n`);
  await app.sleep("10s");
});
