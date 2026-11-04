// bus-echo: the smallest useful bus plugin (docs/relay.html "Plugin bus").
//
// - serves `echo.**` requests: the reply is the request's data, unchanged
//   (`mmux signal echo.hi '{"x":1}' --to <node> --wait` prints `{"x":1}`);
// - on each `deploy.**` signal it publishes `echo.seen` back to the sender
//   (needs the `bus.publish` permission and a relay rule for that edge).
//
// Started lazily by the first matching signal or request.

import { Plugin, type BusMsg } from "@mmux/plugin-sdk";

new Plugin()
  .serve("echo.**", (m: BusMsg) => m.data)
  .onSignal("deploy.**", async (m: BusMsg, plugin: Plugin) => {
    try {
      await plugin.publish("echo.seen", { topic: m.topic, id: m.id }, { to: m.from });
    } catch (e) {
      process.stderr.write(`bus-echo: publish failed: ${e}\n`);
    }
  })
  .run();
