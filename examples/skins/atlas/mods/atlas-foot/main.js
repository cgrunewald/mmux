import { View, div } from "gpui-kit";
import { h_flex } from "gpui-base";
import { machines, theme, panes, run } from "herdr";
export default class AtlasFoot extends View {
  render() {
    const t = theme(),
      n = machines(),
      p = panes().find((p) => p.focused);
    return h_flex()
      .size_full()
      .items_center()
      .text_size(12)
      .text_color(t.muted)
      .px(18)
      .gap(16)
      .child(
        div()
          .w(222)
          .text_color(t.accent)
          .child(
            "◉   " + n.filter((m) => m.layout === "ready").length + " / " + n.length + " machines online",
          ),
      )
      .child(
        div()
          .flex_1()
          .truncate()
          .child(p?.cwd || "~"),
      )
      .child(
        div()
          .id("atlas-split")
          .on_click(() => run("pane.split", { direction: "right" }))
          .child("Split right   ⌃S  \\"),
      )
      .child(
        div()
          .id("atlas-zoom")
          .on_click(() => run("pane.zoom"))
          .child("Zoom   ⌃S Z"),
      );
  }
}
