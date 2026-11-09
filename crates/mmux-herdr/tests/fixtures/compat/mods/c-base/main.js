// gpui-base's Popup and Textarea/TextareaState (herdr-lumiere's tips and selects, estro's text areas).
import { View, div } from "gpui-kit";
import { v_flex, Popup, Textarea, TextareaState } from "gpui-base";

export default class Base extends View {
  init() {
    this.area = TextareaState.new({ placeholder: "notes", rows: 3 });
    this.area.on("change", (_e, cx) => cx.notify());
  }
  render() {
    return v_flex().id("root").p(10).gap(40)
      .child(Popup.new("pop", div().id("pop-trigger").w(80).h(20).child("trigger")).anchor("top_left")
        .content(div().id("pop-body").w(120).h(40).child("popup body")))
      .child(div().id("next").h(20).child("next"))
      .child(Textarea.new(this.area).id("area").w(200))
      .child(div().id("value").child(`value ${JSON.stringify(this.area.value())}`));
  }
}
