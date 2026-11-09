// cx.new(View, props): a retained nested view (persona5's animated "Morph" backdrop does this from init).
import { View, div } from "gpui-kit";

class Ticker extends View {
  constructor(props) {
    super(props);
    this.label = props.label;
    this.n = 0;
  }
  init(_props, cx) {
    this.task = cx.timer.every(100, (cx) => {
      this.n += 1;
      cx.notify();
    });
  }
  update(props) {
    this.label = props.label;
  }
  render() {
    return div().id("ticker").child(`${this.label} ${this.n}`);
  }
}

export default class Nested extends View {
  init(_props, cx) {
    this.child = cx.new(Ticker, { label: "tick" });
    this.relabel = cx.timer.after(1000, () => this.child.set_props({ label: "tock" }));
  }
  render(cx) {
    let refused = "";
    try {
      cx.new(Ticker, { label: "x" });
    } catch (e) {
      refused = "refused in render";
    }
    return div().id("root").child(this.child).child(refused);
  }
}
