import { View, div } from "gpui-kit";
import { h_flex } from "gpui-base";
import { spaces, run, theme } from "herdr";
export default class AtlasBar extends View {
  render() {
    const t = theme(),
      s = spaces().find((s) => s.active);
    return h_flex()
      .size_full()
      .pl(85)
      .pr(16)
      .items_center()
      .text_color(t.foreground)
      .text_size(13)
      .gap(18)
      .child(div().text_color(t.accent).font_bold().w(153).child("◈   A T L A S"))
      .child(
        div()
          .font_semibold()
          .truncate()
          .child(s?.name || "Sessions"),
      )
      .child(
        div()
          .flex_1()
          .truncate()
          .text_color(t.muted)
          .child(s?.folder || ""),
      )
      .child(
        div()
          .id("atlas-new")
          .on_click(() => run("space.new"))
          .text_color(t.accent)
          .child("＋  Session"),
      )
      .child(
        div()
          .id("atlas-menu")
          .on_click(() => run("app.palette"))
          .text_color(t.foreground)
          .child("Commands  ⌘K"),
      );
  }
}
