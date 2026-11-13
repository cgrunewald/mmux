import { View, div, image } from "gpui-kit";
import { v_flex, h_flex, ScrollHandle } from "gpui-base";
import { agents, spaces, theme, run } from "herdr";
export default class Orbit extends View {
  init() {
    this.scroll = ScrollHandle.new();
  }
  render() {
    const t = theme(),
      all = agents()
        .slice()
        .sort((a, b) => Number(b.status === "blocked") - Number(a.status === "blocked"));
    const titles = { blocked: "Needs you", working: "Working", done: "Done", idle: "Idle" };
    const status = { blocked: "◆", working: "◍", done: "✓", idle: "○" };
    const label = (name, n) =>
      h_flex()
        .h(44)
        .flex_none()
        .items_center()
        .gap(9)
        .text_size(11)
        .font_semibold()
        .text_color(t.muted)
        .child(name)
        .child("·  " + n);
    return v_flex()
      .size_full()
      .px(16)
      .text_color(t.foreground)
      .text_size(13)
      .child(image("mods/orbit-rail/landscape.png").w(220).h(108).flex_none().rounded(10))
      .child(
        v_flex()
          .flex_1()
          .min_h(0)
          .overflow_y_scrollbar()
          .track_scroll(this.scroll)
          .gap(5)
          .child(label("AGENT QUEUE", all.length))
          .when(!all.length, (x) => x.child(div().text_color(t.muted).child("No agent sessions yet")))
          .children(
            all.map((a) => {
              const token = t[a.status] || t.muted;
              return v_flex()
                .id("orbit-" + a.pane)
                .h(72)
                .flex_none()
                .justify_center()
                .gap(7)
                .px(12)
                .rounded(10)
                .bg(a.focused ? t.selected : t.surface)
                .hover((s) => s.bg(t.hover))
                .on_click(() => run("pane.focus", { pane: a.pane }))
                .child(
                  h_flex()
                    .items_center()
                    .gap(7)
                    .child(
                      div()
                        .text_color(token)
                        .child(status[a.status] || "○"),
                    )
                    .child(
                      div()
                        .text_color(token)
                        .font_semibold()
                        .child(titles[a.status] || a.status),
                    )
                    .child(div().flex_1())
                    .child(
                      div()
                        .truncate()
                        .text_size(11)
                        .text_color(t.muted)
                        .child(a.program?.name || a.app || "Agent"),
                    ),
                )
                .child(
                  div()
                    .truncate()
                    .child(a.title || a.pane_name || a.space_name || a.address),
                );
            }),
          )
          .child(label("SESSIONS", spaces().length))
          .children(
            spaces().map((s) =>
              h_flex()
                .id("os-" + s.id)
                .h(34)
                .flex_none()
                .px(10)
                .rounded(5)
                .gap(8)
                .items_center()
                .text_color(s.active ? t.accent : t.muted)
                .on_click(() => run("space.select", { id: s.id }))
                .hover((a) => a.bg(t.hover))
                .child(s.active ? "▶" : "·")
                .child(div().truncate().child(s.name)),
            ),
          ),
      );
  }
}
