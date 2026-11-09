// mmux gpui-kit glue. Evaluated once per realm as a script; receives the native `k` object built in
// builders.rs and returns { kit, base }: the export objects of "gpui-kit" (minus View) and "gpui-base".
// Also: the unknown-method fallback on the element prototype, Context additions, global window methods.
(function (k) {
  "use strict";

  // ---- unknown element methods: a miss on the element prototype lands on this Proxy, which answers with a
  // no-op returning `this` (one Diag per name, filed by k.unknown). Symbols and Object.prototype names, and
  // probes like `then`/`toJSON`, resolve normally so elements are not thenables and JSON.stringify works.
  const noops = new Map();
  const passthrough = new Set(["then", "toJSON", "constructor", "inspect", "$$typeof", "nodeType", "length", "prototype"]);
  const fallback = new Proxy(Object.create(Object.prototype), {
    get(target, key, receiver) {
      if (typeof key === "symbol" || key in target || passthrough.has(key)) return Reflect.get(target, key, receiver);
      let f = noops.get(key);
      if (!f) {
        f = function () {
          k.unknown(key);
          return this;
        };
        noops.set(key, f);
      }
      return f;
    },
  });
  Object.setPrototypeOf(k.proto, fallback);

  // ---- Context additions (GK:302-414)
  const def = (o, name, v) => Object.defineProperty(o, name, { value: v, writable: true, configurable: true, enumerable: false });
  def(k.cxProto, "write_to_clipboard", function (text) {
    this.__check();
    k.clipboard(String(text));
  });
  def(k.cxProto, "bind_keys", function (bindings) {
    return k.bind_keys(this, bindings);
  });

  // ---- scroll handles (GK:21393-21445). h07/h08 write _offset/_content/_viewport and consume _target.
  function scrollHandle(virtual) {
    const h = {
      _offset: { x: 0, y: 0 },
      _content: { width: 0, height: 0 },
      _viewport: { width: 0, height: 0 },
      _target: null,
      offset() {
        return { x: this._offset.x, y: this._offset.y };
      },
      content_size() {
        return { width: this._content.width, height: this._content.height };
      },
      viewport_size() {
        return { width: this._viewport.width, height: this._viewport.height };
      },
      scroll_to_item(index, strategy) {
        this._target = { index: Number(index) || 0, strategy: strategy || "top" };
      },
      release() {
        return true;
      },
    };
    if (virtual)
      h.scroll_to_bottom = function () {
        this._target = { bottom: true };
      };
    return h;
  }

  // ---- PathBuilder / Background (GK:20428-20460): plain descriptors read by k.paint.
  function pathBuilder(mode, width) {
    const cmds = [];
    const b = {
      move_to(x, y) { cmds.push(["M", x, y]); return b; },
      line_to(x, y) { cmds.push(["L", x, y]); return b; },
      curve_to(x, y, cx, cy) { cmds.push(["Q", x, y, cx, cy]); return b; },
      cubic_bezier_to(x, y, ax, ay, bx, by) { cmds.push(["C", x, y, ax, ay, bx, by]); return b; },
      arc_to(rx, ry, rot, large, sweep, x, y) { cmds.push(["A", rx, ry, rot, !!large, !!sweep, x, y]); return b; },
      add_polygon(points, closed) {
        (points || []).forEach((p, i) => cmds.push([i ? "L" : "M", p[0], p[1]]));
        if (closed !== false) cmds.push(["Z"]);
        return b;
      },
      close() { cmds.push(["Z"]); return b; },
      dash_array() { return b; },
      build() { return Object.freeze({ mode, width: width ?? null, cmds: cmds.slice() }); },
    };
    return b;
  }
  const PathBuilder = Object.freeze({ fill: () => pathBuilder("fill"), stroke: (w) => pathBuilder("stroke", Number(w) || 1) });

  // A Background descriptor: `__bg` kind + fields, `alpha` (read by k.paint), `opacity(f)` returns a copy.
  function bgd(d) {
    const alpha = d.alpha ?? 1;
    return Object.freeze(
      Object.assign({}, d, {
        alpha,
        opacity(f) { return bgd(Object.assign({}, d, { alpha: alpha * Number(f) })); },
        color_space() { return bgd(d); },
      })
    );
  }
  const Background = Object.freeze({
    solid: (color) => bgd({ __bg: "solid", color }),
    stop: (color, pct) => Object.freeze({ color, pct: Number(pct) }),
    linear_gradient: (angle, from, to) => bgd({ __bg: "linear", angle: Number(angle) || 0, from, to }),
    pattern_slash: (color, width, interval) => bgd({ __bg: "pattern", color, width, interval }),
    checkerboard: (color, size) => bgd({ __bg: "checker", color, size }),
  });

  // ---- global window (GK:20475): coexists with h05's { localStorage, sessionStorage }.
  const w = globalThis.window;
  if (w && typeof w === "object") {
    def(w, "paint_path", (path, background) => k.paint(path, background));
    def(w, "rem_size", () => 16);
    def(w, "refresh", () => {});
    def(w, "dispatch_action", () => {});
    def(w, "viewport_size", () => k.viewport());
  }

  const component = (name) => Object.freeze({ new: (id) => k.component(name, id) });
  const virtualList = (horizontal) => (id, count, sizes, getKey, render) => k.vlist(id, count, sizes, getKey, render, horizontal);

  const kit = {
    div: k.div,
    svg: k.svg,
    image: k.image,
    PathBuilder,
    Background,
  };
  const base = {
    h_flex: k.h_flex,
    v_flex: k.v_flex,
    InputState: Object.freeze({ new: k.input_state }),
    TextareaState: Object.freeze({ new: k.textarea_state }),
    Textarea: Object.freeze({ new: k.textarea }),
    Popup: Object.freeze({ new: (id, trigger) => k.popup(id, trigger) }),
    Input: Object.freeze({ new: k.input }),
    NumberInput: Object.freeze({ new: k.input }),
    EditorState: Object.freeze({ new: k.editor_state }),
    Editor: Object.freeze({ new: k.editor }),
    ScrollHandle: Object.freeze({ new: () => scrollHandle(false) }),
    VirtualListScrollHandle: Object.freeze({ new: () => scrollHandle(true) }),
    Scrollbar: Object.freeze({
      new: (id) => k.scrollbar(id, "both"),
      horizontal: (id) => k.scrollbar(id, "x"),
      vertical: (id) => k.scrollbar(id, "y"),
    }),
    TextView: Object.freeze({
      html: (id, html) => k.text_view(id, String(html ?? ""), "html"),
      markdown: (id, md) => k.text_view(id, String(md ?? ""), "markdown"),
    }),
    v_virtual_list: virtualList(false),
    h_virtual_list: virtualList(true),
  };
  for (const name of ["Button", "Link", "Checkbox", "Switch", "Tabs", "Tab", "Radio", "Toggle", "RadioGroup", "ToggleGroup",
    "Table", "TableHeader", "TableBody", "TableCaption", "Pagination", "Accordion", "AccordionTrigger", "Popover",
    "HoverCard", "Select", "Combobox"])
    base[name] = component(name);
  return { kit, base };
});
