// globalThis.window.viewport_size() in render (persona5 sizes its torn edges from it).
import { View, div } from "gpui-kit";

export default class Viewport extends View {
  render() {
    const { width, height } = globalThis.window.viewport_size();
    return div().child(`viewport ${width}x${height}`);
  }
}
