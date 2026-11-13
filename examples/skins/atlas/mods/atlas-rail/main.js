import { View, div, image } from "gpui-kit";
import { v_flex, h_flex, ScrollHandle } from "gpui-base";
import { theme, spaces, machines, run } from "herdr";
export default class Atlas extends View {
  init() {
    this.scroll = ScrollHandle.new();
  }
  render() {
    const t = theme(),
      nodes = machines(),
      all = spaces();
    const title = (name, n) =>
      h_flex()
        .items_center()
        .h(36)
        .px(5)
        .font_semibold()
        .text_size(11)
        .text_color(t.muted)
        .child(name)
        .child(div().flex_1())
        .child(String(n).padStart(2, "0"));
    const stations = nodes.map((m) =>
      h_flex()
        .h(30)
        .items_center()
        .px(6)
        .gap(9)
        .text_size(13)
        .child(
          div()
            .text_color(m.layout === "ready" ? t.accent : t.blocked)
            .child(m.layout === "ready" ? "●" : "○"),
        )
        .child(m.name || "Local")
        .child(div().flex_1())
        .child(div().text_size(11).text_color(t.muted).child(m.layout)),
    );
    const tabs = all.map((s, i) =>
      v_flex()
        .id("atlas-" + s.id)
        .h(57)
        .flex_none()
        .justify_center()
        .px(11)
        .gap(4)
        .rounded(7)
        .bg(s.active ? t.selected : t.chrome)
        .hover((a) => a.bg(t.hover))
        .on_click(() => run("space.select", { id: s.id }))
        .child(
          h_flex()
            .gap(9)
            .items_center()
            .child(
              div()
                .text_color(s.active ? t.accent : t.muted)
                .text_size(11)
                .child(String(i + 1).padStart(2, "0")),
            )
            .child(div().font_semibold().truncate().child(s.name)),
        )
        .child(
          div()
            .pl(22)
            .text_color(t.muted)
            .text_size(11)
            .truncate()
            .child((s.machine || "local") + "   /   " + (s.branch || s.folder || "~")),
        ),
    );
    return v_flex()
      .size_full()
      .bg(t.chrome)
      .text_color(t.foreground)
      .text_size(13)
      .px(15)
      .gap(6)
      .child(image("mods/atlas-rail/landscape.png").w(220).h(108).flex_none().rounded(8))
      .child(
        v_flex()
          .flex_1()
          .min_h(0)
          .overflow_y_scrollbar()
          .track_scroll(this.scroll)
          .child(title("MACHINES", nodes.length))
          .children(stations)
          .child(div().h(16).flex_none())
          .child(title("SESSIONS", tabs.length))
          .children(tabs),
      );
  }
}
