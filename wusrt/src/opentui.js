// Text renderer for OpenTerMu. The optional native decoder copies RGBA
// pixels into a fresh JS buffer before releasing the image and context.
let decodeImage;
export const RGBA = { fromHex: (hex) => parseInt(hex.slice(1), 16) };
export const resolveImageRenderProtocol = () => "text";
export class NativeImage {
  static fromRgba(data, width, height) {
    return Object.assign(new NativeImage(), { data, width, height });
  }
  static decode(bytes) {
    if (decodeImage) return decodeImage(bytes);
    throw new Error("compressed image decoding unavailable");
  }
  dispose() {
    this.data = undefined;
  }
}
class Frame {
  commands = [];
  fillRect(x, y, w, h, color) {
    this.commands.push([x, y, w, h, color]);
  }
  drawTextFit(text, x, y, w, color) {
    this.commands.push([x, y, w, 1, color, text]);
  }
  drawImage(image, x, y, w, h, _px, _py, left, top, width, height) {
    if (!image.data) return;
    // Sample one RGB pixel per terminal cell.
    for (let j = 0; j < h; j++)
      for (let i = 0; i < w; i++) {
        const sx = left + Math.floor(((i + 0.5) * width) / w);
        const sy = top + Math.floor(((j + 0.5) * height) / h);
        const n = 4 * (sy * image.width + sx);
        const d = image.data;
        this.fillRect(
          x + i,
          y + j,
          1,
          1,
          (d[n] << 16) | (d[n + 1] << 8) | d[n + 2],
        );
      }
  }
}
export class Renderable {
  constructor(renderer, options) {
    this._ctx = renderer;
    this.options = options;
  }
  get width() {
    return this._ctx.width;
  }
  get height() {
    return this._ctx.height;
  }
  requestRender() {
    this._ctx.requestRender();
  }
}
export class InputRenderable extends Renderable {
  value = "";
  focused = false;
  visible = false;
  set width(value) {
    this.columns = value;
  }
  get width() {
    return this.columns;
  }
  focus() {
    this.focused = true;
  }
  blur() {
    this.focused = false;
  }
  edit(key) {
    if (key.name === "backspace")
      this.value = Array.from(this.value).slice(0, -1).join("");
    else if (
      !key.meta &&
      !key.ctrl &&
      key.sequence &&
      this.value.length < this.options.maxLength
    )
      this.value += key.sequence;
    this.requestRender();
  }
  renderSelf(frame) {
    if (!this.visible) return;
    const { left, placeholder, focusedBackgroundColor, focusedTextColor } =
      this.options;
    frame.fillRect(left, this.top, this.width, 1, focusedBackgroundColor);
    frame.drawTextFit(
      this.value ? this.value + "▏" : placeholder,
      left,
      this.top,
      this.width,
      focusedTextColor,
    );
  }
}
class Events {
  events = new Map();
  on(name, cb) {
    if (!this.events.has(name)) this.events.set(name, new Set());
    this.events.get(name).add(cb);
  }
  once(name, cb) {
    const fn = (e) => {
      this.events.get(name).delete(fn);
      cb(e);
    };
    this.on(name, fn);
  }
  emit(name, value) {
    for (const fn of this.events.get(name) ?? []) fn(value);
  }
}
export function createCliRenderer(options = {}) {
  const renderer = new Events();
  const nodes = [];
  renderer.root = {
    add(node) {
      nodes.push(node);
    },
  };
  renderer.keyInput = new Events();
  [renderer.width, renderer.height] = __wusrt("open");
  let done,
    closed = false,
    dirty = false;
  renderer.closed = new Promise((resolve) => {
    done = resolve;
  });
  renderer.requestRender = () => {
    if (dirty || closed) return;
    dirty = true;
    queueMicrotask(() => {
      dirty = false;
      if (closed) return;
      const frame = new Frame();
      for (const node of nodes) node.renderSelf(frame);
      __wusrt("draw", frame.commands);
    });
  };
  renderer.destroy = () => {
    if (closed) return;
    closed = true;
    __wusrtEvents.screen(undefined);
    __wusrt("close");
    for (const node of nodes) node.destroySelf?.();
    renderer.emit("destroy");
    options.onDestroy?.();
    done();
  };
  __wusrtEvents.screen((key) => {
    if (key.size) {
      [renderer.width, renderer.height] = key.size;
      renderer.emit("resize");
      return;
    }
    if (options.exitOnCtrlC && key.ctrl && key.name === "c")
      return renderer.destroy();
    let consumed = false;
    key.preventDefault = () => {
      consumed = true;
    };
    renderer.keyInput.emit("keypress", key);
    if (!consumed) nodes.find((node) => node.focused)?.edit(key);
  });
  return renderer;
}
