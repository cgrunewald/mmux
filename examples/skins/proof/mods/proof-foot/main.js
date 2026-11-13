import { View, div } from "gpui-kit";
import { h_flex } from "gpui-base";
import { panes, spaces, theme, run } from "herdr";
export default class Colophon extends View {
  render() {
    const t = theme(),
      s = spaces().find((s) => s.active),
      p = panes().find((p) => p.focused);
    return h_flex()
      .size_full()
      .px(15)
      .gap(14)
      .items_center()
      .text_size(12)
      .text_color(t.muted)
      .border_t(1)
      .border_color(t.border)
      .child(
        div()
          .text_color(t.accent)
          .font_semibold()
          .child("¶   " + (p?.machine || "local")),
      )
      .child(
        div()
          .flex_1()
          .truncate()
          .child(p?.cwd || s?.folder || "~"),
      )
      .child(
        div()
          .truncate()
          .text_color(t.foreground)
          .font_medium()
          .child(p?.branch || s?.branch || ""),
      )
      .child(
        div()
          .id("proof-zoom")
          .on_click(() => run("pane.zoom"))
          .child(p?.zoomed ? "Restore" : "Focus pane"),
      )
      .child(
        div()
          .id("proof-go")
          .on_click(() => run("app.palette"))
          .text_color(t.accent)
          .child("Commands   ⌘K"),
      );
  }
}
