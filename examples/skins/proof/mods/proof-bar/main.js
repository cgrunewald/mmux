import { View, div } from "gpui-kit";
import { h_flex, ScrollHandle } from "gpui-base";
import { spaces, theme, run } from "herdr";
export default class ProofBar extends View {
  init() {
    this.scroll = ScrollHandle.new();
  }
  render() {
    const t = theme();
    return h_flex()
      .size_full()
      .items_center()
      .text_color(t.foreground)
      .text_size(13)
      .gap(14)
      .pl(84)
      .pr(16)
      .border_b(1)
      .border_color(t.border)
      .child(div().font_family("Georgia").text_size(21).font_bold().text_color(t.accent).child("§  Proof"))
      .child(
        h_flex()
          .flex_1()
          .min_w(0)
          .overflow_x_scrollbar()
          .track_scroll(this.scroll)
          .gap(6)
          .items_center()
          .children(
            spaces().map((s, i) =>
              h_flex()
                .id("proof-" + s.id)
                .flex_none()
                .h(30)
                .px(11)
                .gap(8)
                .rounded(4)
                .items_center()
                .bg(s.active ? t.foreground : t.chrome)
                .text_color(s.active ? t.background : t.foreground)
                .on_click(() => run("space.select", { id: s.id }))
                .child(
                  div()
                    .text_size(11)
                    .child(String(i + 1).padStart(2, "0")),
                )
                .child(div().max_w(162).truncate().font_medium().child(s.name)),
            ),
          ),
      )
      .child(
        div()
          .id("proof-review")
          .text_color(t.accent)
          .font_semibold()
          .on_click(() => run("layout.toggle", { id: "inspector" }))
          .child("Inspector  ⌃⇧B"),
      );
  }
}
