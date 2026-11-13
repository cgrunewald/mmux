import { View, div } from "gpui-kit";
import { h_flex } from "gpui-base";
import { agents, spaces, theme, run } from "herdr";
export default class OrbitBar extends View {
  render() {
    const t = theme(),
      s = spaces().find((s) => s.active),
      count = agents().filter((a) => a.status === "blocked").length;
    return h_flex()
      .size_full()
      .items_center()
      .pl(86)
      .pr(20)
      .gap(20)
      .text_color(t.foreground)
      .text_size(13)
      .child(div().text_size(17).font_bold().text_color(t.accent).child("◒  Orbit"))
      .child(div().text_color(t.muted).child("/"))
      .child(
        div()
          .flex_1()
          .truncate()
          .font_semibold()
          .child(s?.name || "New session"),
      )
      .child(
        div()
          .id("orbit-command")
          .on_click(() => run("app.palette"))
          .text_color(t.muted)
          .child("Commands   ⌘K"),
      )
      .child(
        h_flex()
          .w(215)
          .gap(8)
          .items_center()
          .child(
            div()
              .text_color(count ? t.blocked : t.done)
              .child(count ? "◆" : "●"),
          )
          .child(count ? count + " need input" : "No blockers"),
      );
  }
}
