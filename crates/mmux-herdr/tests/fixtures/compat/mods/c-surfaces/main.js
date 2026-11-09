// Element methods third-party layouts call on gpui-base surfaces and boxes: Popover + on_open_change and
// HoverCard + anchor/open_delay/close_delay (Herdr-Roundup, estro), .border_3() (herdr-office),
// .shadow_xs() (project-pals).
import { View, div } from "gpui-kit";
import { v_flex, h_flex, Popover, HoverCard } from "gpui-base";

export default class Surfaces extends View {
  init() {
    this.open = false;
    this.changes = [];
  }
  render() {
    const box = (id, w, text) => div().id(id).w(w).h(20).child(text);
    return v_flex().id("root").p(10).gap(40)
      .child(h_flex()
        .child(Popover.new("menu").anchor("top_left").open(this.open)
          .on_open_change((open, cx) => { this.open = open; this.changes.push(open); cx.notify(); })
          .trigger(box("menu-trigger", 60, "menu"))
          .content(div().id("menu-body").w(90).child("menu body"))))
      .child(h_flex().pl(300)
        .child(HoverCard.new("card").anchor("top_right").open_delay(400).close_delay(150)
          .on_open_change(() => { this.changes.push("hovercard"); })
          .trigger(box("card-trigger", 60, "hover me"))
          .content(div().id("card-body").w(150).child("card body"))))
      .child(div().id("boxed").w(40).h(40).border_3().shadow_xs())
      .child(div().id("after").child(`changes ${this.changes.join(",")}`));
  }
}
