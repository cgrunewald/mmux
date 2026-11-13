import { View, div } from "gpui-kit";
import { h_flex } from "gpui-base";
import { agents, theme, run } from "herdr";
export default class OrbitFoot extends View {
  render() {
    const t = theme(),
      all = agents();
    return h_flex()
      .size_full()
      .px(18)
      .gap(15)
      .items_center()
      .text_size(12)
      .text_color(t.muted)
      .child(
        div()
          .text_color(t.working)
          .child("◍   " + all.filter((a) => a.status === "working").length + " working"),
      )
      .child(
        div()
          .text_color(t.done)
          .child("✓   " + all.filter((a) => a.status === "done").length + " done"),
      )
      .child(div().flex_1())
      .child(
        div()
          .id("orbit-prev")
          .on_click(() => run("agent.prev"))
          .child("←   Previous agent"),
      )
      .child(
        div()
          .id("orbit-next")
          .on_click(() => run("agent.next"))
          .text_color(t.accent)
          .child("Next agent   →"),
      );
  }
}
