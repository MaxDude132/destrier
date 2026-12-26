// Runs an app built with `dst build --target web` (a program that starts a
// graphics `App`) in Node, with a fake canvas and a fake WebGPU that record
// what runtime/destrier.js draws, then follows a script of steps given as
// JSON: `{"key": "ArrowLeft"}` (pressed and released), `{"click": [x, y]}`,
// `{"drag": [x1, y1, x2, y2, steps]}`,
// `{"frames": n}` (n animation frames, 1/60 s apart), `{"resize": [w, h]}`.
// With APP_SCREEN ("<ratio> <width> <height> <device width> <device
// height>"), the window is <width> by <height> CSS pixels with that pixel
// ratio, and a ResizeObserver tells that the canvas covers <device width>
// by <device height> device pixels; each line then ends with the canvas's
// own size.
// With `webgl2` after the steps, the browser has no WebGPU and a fake
// WebGL2 records the draws instead (a pass for each draw call).
// Prints what the last draw drew after the start and after each step:
//
//     title <title> | <vertices> vertices | <passes> passes | draws <how> <first>+<count> view <view>, ... | atlas <rows copied so far> rows | sum <the vertices' x + y + z, weighted by place>
//
// <how> is 2d, 3d, `3d clear` (see-through: no depth written), `3d glow`
// (added to what is behind) or `shadow` (into the shadow map).
//
//     node tests/browser/app.mjs <folder> <name> '<steps>' [webgl2]

import { readFile } from "node:fs/promises";
import { pathToFileURL } from "node:url";
import path from "node:path";
import { PageWorker, workersMade } from "./worker.mjs";

globalThis.Worker = PageWorker;

const [folder, name, stepsText = "[]", drawer = "webgpu"] = process.argv.slice(2);
const { run } = await import(pathToFileURL(path.join(folder, "destrier.js")).href);

const listeners = {};
const listen = (target) => (kind, handler) => {
  (listeners[`${target}:${kind}`] ??= []).push(handler);
};
const fire = (target, kind, happened) => {
  for (const handler of listeners[`${target}:${kind}`] ?? []) handler(happened);
};

let frameQueue = [];
// Time stands still between frames, which are 1/60 s apart.
let clock = 0;
Object.defineProperty(globalThis, "performance", { value: { now: () => clock }, configurable: true });
const flushFrames = () => {
  const queued = frameQueue;
  frameQueue = [];
  clock += 1000 / 60;
  for (const callback of queued) callback(clock);
};

let width = 800;
let height = 600;
let last = null;
let atlasRows = 0;
// How many frames were drawn.
let framesDrawn = 0;
const passes = [];

let appCanvas = null;
class Canvas {
  constructor() {
    this.style = {};
    this.width = 300;
    this.height = 150;
    this.addEventListener = listen("canvas");
    appCanvas = this;
  }
  get clientWidth() {
    return width;
  }
  get clientHeight() {
    return height;
  }
  getBoundingClientRect() {
    return { left: 0, top: 0, width, height };
  }
  getContext(kind) {
    if (kind === "webgl2" && drawer === "webgl2") return gl;
    if (kind !== "webgpu" || drawer !== "webgpu") return null;
    return { configure() {}, getCurrentTexture: () => ({ createView: () => ({ canvas: true }) }) };
  }
}

class Root {
  constructor() {
    this.childNodes = [];
    this.ownerDocument = undefined;
    this.textContent = "";
  }
  appendChild(child) {
    this.childNodes.push(child);
    return child;
  }
  querySelector() {
    return null;
  }
  replaceChildren(...children) {
    this.childNodes = children;
  }
}

globalThis.document = {
  title: "",
  body: { style: {} },
  createElement: (tag) => (tag === "canvas" ? new Canvas() : new Root()),
  createTextNode: (text) => ({ textContent: text }),
  addEventListener: listen("document"),
  visibilityState: "visible",
};
globalThis.window = { addEventListener: listen("window"), devicePixelRatio: 1 };
const screen = process.env.APP_SCREEN ? process.env.APP_SCREEN.split(" ").map(Number) : null;
if (screen) {
  window.devicePixelRatio = screen[0];
  [width, height] = [screen[1], screen[2]];
  globalThis.ResizeObserver = class {
    constructor(told) {
      this.told = told;
    }
    observe() {
      setTimeout(() => this.told([{
        contentBoxSize: [{ inlineSize: width, blockSize: height }],
        devicePixelContentBoxSize: [{ inlineSize: screen[3], blockSize: screen[4] }],
      }]), 0);
    }
    disconnect() {}
  };
}
globalThis.location = { href: "http://localhost/", hash: "", pathname: "/", search: "" };
globalThis.requestAnimationFrame = (callback) => frameQueue.push(callback);
// Local storage, filled from APP_STORAGE (JSON) and shown at the end.
const stored = new Map(Object.entries(JSON.parse(process.env.APP_STORAGE ?? "{}")));
globalThis.localStorage = {
  getItem: (key) => (stored.has(key) ? stored.get(key) : null),
  // Full after 5 MB, as in a browser.
  setItem(key, value) {
    if (String(value).length > 5_000_000) throw new DOMException("the quota was exceeded", "QuotaExceededError");
    stored.set(key, String(value));
  },
  removeItem: (key) => stored.delete(key),
};
globalThis.GPUTextureUsage = { RENDER_ATTACHMENT: 16, COPY_SRC: 1, TEXTURE_BINDING: 4 };
globalThis.GPUBufferUsage = { VERTEX: 32, INDEX: 16, UNIFORM: 64, STORAGE: 128, COPY_DST: 8 };
globalThis.GPUShaderStage = { VERTEX: 1, FRAGMENT: 2 };
globalThis.Response = undefined;
globalThis.fetch = async (url) => {
  const bytes = await readFile(path.join(folder, String(url)));
  return { ok: true, arrayBuffer: async () => bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) };
};

const how = (depth, writes, glows) => (!depth ? "2d" : writes ? "3d" : glows ? "3d glow" : "3d clear");
// What a draw is and where it reads: `count` vertices from `first`, quads (a
// row of 16 numbers each), or copies of a shape (28 numbers each). `buffer`
// has the bytes written to it, read from `offset` on.
const DRAWN = {
  vertices: { floats: 20, read: 3, shown: (first, count) => `${first}+${count}` },
  quads: { floats: 16, read: 4, shown: (first, count, copies) => `${copies} quads` },
  shapes: { floats: 28, read: 12, shown: (first, count, copies) => `${count} corners x${copies}` },
};
function drawn(kind, { buffer, offset }, first, count, copies) {
  const { floats, read, shown } = DRAWN[kind];
  const [from, rows] = kind === "vertices" ? [first, count] : [0, copies];
  // A sum of where its vertices, quads or copies are (in clip space, but for
  // the copies), each weighted by its place, to see them move.
  let sum = 0;
  const data = new Float32Array(buffer.bytes.buffer, offset + from * floats * 4, rows * floats);
  for (let row = 0; row < rows; row++) {
    for (let index = 0; index < read; index++) sum += data[row * floats + index] * (row + 1);
  }
  return { text: shown(first, count, copies), corners: count * copies, sum };
}
const write = (buffer, offset, data) => {
  buffer.bytes ??= new Uint8Array(buffer.size);
  buffer.bytes.set(new Uint8Array(data.buffer, data.byteOffset, data.byteLength), offset);
};
// A WebGPU that keeps what it is asked to draw.
const device = {
  limits: { maxTextureDimension2D: 8192 },
  createShaderModule: () => ({}),
  createRenderPipeline: ({ vertex, fragment, depthStencil }) => ({
    draws: { vertex: "vertices", shadow: "vertices", quad: "quads", blit: "blit" }[vertex.entryPoint.split("_")[0]] ?? "shapes",
    how: !fragment
      ? "shadow"
      : how(
        depthStencil?.depthCompare === "less",
        depthStencil?.depthWriteEnabled,
        fragment.targets[0].blend?.color.dstFactor === "one",
      ),
  }),
  createBindGroupLayout: () => ({}),
  createPipelineLayout: () => ({}),
  createBindGroup: () => ({}),
  createSampler: () => ({}),
  createTexture: () => ({ createView: () => ({}), destroy() {} }),
  createBuffer: ({ size, usage }) => ({ size, usage, destroy() {} }),
  createCommandEncoder: () => {
    const recorded = [];
    return {
      beginRenderPass: (description) => {
        const pass = { load: description.colorAttachments[0]?.loadOp, draws: [] };
        recorded.push(pass);
        const buffers = [];
        let pipeline = null;
        let view = 0;
        let viewport = "";
        const keep = (first, count, copies) => {
          // (The 3 vertices showing a canvas of fixed size come from none.)
          const found = pipeline.draws === "blit"
            ? { text: `${first}+${count}`, corners: count, sum: 0 }
            : drawn(pipeline.draws, buffers[pipeline.draws === "shapes" ? 1 : 0], first, count, copies);
          pass.draws.push({ ...found, text: `${pipeline.how} ${found.text} view ${view}${viewport}` });
        };
        return {
          setPipeline: (given) => {
            pipeline = given;
          },
          setBindGroup: (index, group, offsets) => {
            view = (offsets?.[0] ?? 0) / 768;
          },
          setViewport: (...place) => {
            viewport = ` at ${place.slice(0, 4).join(",")}`;
          },
          setScissorRect: () => {},
          setVertexBuffer: (slot, buffer, offset = 0) => {
            buffers[slot] = { buffer, offset };
          },
          setIndexBuffer: () => {},
          draw: (count, copies, first) => keep(first, count, copies),
          drawIndexed: (count, copies, first) => keep(first, count, copies),
          end: () => {},
        };
      },
      finish: () => recorded,
    };
  },
  queue: {
    writeBuffer: write,
    writeTexture: (destination, data, layout, [, rows]) => {
      atlasRows += rows;
    },
      submit: ([recorded]) => {
      framesDrawn++;
      passes.length = 0;
      passes.push(...recorded);
      last = { passes: recorded };
    },
  },
};
// A WebGL2 that keeps what it is asked to draw.
const glState = {
  depthMask: true, depthFunc: 0, glows: false, shadow: null, target: null, view: 0, buffer: null, array: { read: [] }, ended: true,
};
const glDrawn = () =>
  glState.target && glState.target === glState.shadow
    ? "shadow"
    : how(glState.depthFunc === 7, glState.depthMask, glState.glows);
// (A shadow map can be drawn before the canvas is cleared.)
const glFrame = () => {
  if (glState.ended) {
    last = { passes: [] };
    framesDrawn++;
  }
  glState.ended = false;
};
const glKeep = (kind, first, count, copies) => {
  glFrame();
  const from = glState.array.read[kind === "shapes" ? 3 : 0];
  const found = drawn(kind, from, first, count, copies);
  last.passes.push({ draws: [{ ...found, text: `${glDrawn()} ${found.text} view ${glState.view}` }] });
};
const gl = new Proxy(
  {
    ARRAY_BUFFER: 1, UNIFORM_BUFFER: 2, CULL_FACE: 3, LESS: 7, ONE: 8, DEPTH_ATTACHMENT: 9, COLOR_BUFFER_BIT: 16384, DEPTH_BUFFER_BIT: 256,
    COMPILE_STATUS: 4, LINK_STATUS: 5, UNIFORM_BUFFER_OFFSET_ALIGNMENT: 6, MAX_VIEWPORT_DIMS: 10,
    getShaderParameter: () => true,
    getProgramParameter: () => true,
    getParameter: (name) => (name === 6 ? 256 : name === 10 ? [8192, 8192] : 8192),
    bindBuffer: (target, buffer) => {
      if (target === 1) glState.buffer = buffer;
    },
    bufferData: (target, data) => {
      if (target !== 1) return;
      glState.buffer.size = typeof data === "number" ? data : data.byteLength;
      glState.buffer.bytes = null;
      if (typeof data !== "number") write(glState.buffer, 0, data);
    },
    bufferSubData: (target, offset, data) => {
      if (target === 1) write(glState.buffer, offset, data);
    },
    createVertexArray: () => ({ read: [] }),
    bindVertexArray: (array) => {
      glState.array = array;
    },
    vertexAttribPointer: (index, size, type, normalized, stride, offset) => {
      glState.array.read[index] = { buffer: glState.buffer, offset };
    },
    texSubImage3D: (target, level, x, y, layer, width, rows) => {
      atlasRows += rows;
    },
    depthFunc: (compare) => {
      glState.depthFunc = compare;
    },
    blendFuncSeparate: (source, destination) => {
      glState.glows = destination === 8;
    },
    bindFramebuffer: (kind, framebuffer) => {
      glState.target = framebuffer;
    },
    // The shadow map's framebuffer is the one whose depth is a texture.
    framebufferTexture2D: (kind, attachment) => {
      if (attachment === 9) glState.shadow = glState.target;
    },
    depthMask: (on) => {
      glState.depthMask = on;
    },
    clear: (bits) => {
      if (bits & 16384) glFrame();
    },
    // The last of a frame's own calls.
    invalidateFramebuffer: () => {
      glState.ended = true;
    },
    bindBufferRange: (target, index, buffer, offset) => {
      glState.view = offset / 768;
    },
    drawArrays: (mode, first, count) => {
      if (glState.array.read[0].buffer.bytes) glKeep("vertices", first, count, 1);
    },
    drawArraysInstanced: (mode, first, count, copies) => glKeep("quads", first, count, copies),
    drawElementsInstanced: (mode, count, type, first, copies) => glKeep("shapes", first / 4, count, copies),
  },
  { get: (target, key) => (key in target ? target[key] : () => ({})) },
);

// The Storage API, when APP_PERSIST says what the browser answers
// ("granted" or "refused"); none otherwise, as in an older browser.
const persist = process.env.APP_PERSIST;
const storageApi = persist
  ? {
      storage: {
        persist: async () => persist === "granted",
        persisted: async () => persist === "granted",
      },
    }
  : {};
// Gamepads, as a step sets them (`pad`).
const gamepads = [];
const rumbles = [];
const padApi = { getGamepads: () => gamepads };
// A phone's browser: what `haptic` and `share` asked of it, shown at the
// end.
const phoneAsked = [];
const phoneApi = {
  vibrate: (pattern) => phoneAsked.push(`vibrate ${JSON.stringify(pattern)}`),
  canShare: () => true,
  share: async ({ text, title, files }) => {
    const names = (files ?? []).map((file) => `${file.name} ${file.type} ${file.size}`);
    phoneAsked.push(`share ${title ?? ""}|${text ?? ""}|${names.join(",")}`);
  },
};
Object.defineProperty(globalThis, "navigator", {
  value: drawer === "webgl2" ? { ...storageApi, ...phoneApi, ...padApi } : {
    ...storageApi,
    ...phoneApi,
    ...padApi,
    gpu: {
      requestAdapter: async () => ({ requestDevice: async () => device }),
      getPreferredCanvasFormat: () => "bgra8unorm",
    },
  },
  configurable: true,
});

const root = new Root();
await run(`${name}.wasm`, root);
// Answers that come back later (what `load` read).
await new Promise((done) => setTimeout(done, 0));
flushFrames();

const shown = () => {
  if (!last) return `title ${document.title} | nothing drawn`;
  const draws = last.passes.flatMap((pass) => pass.draws);
  const vertices = draws.reduce((count, draw) => count + draw.corners, 0);
  const sum = draws.reduce((all, draw, index) => all + draw.sum * (index + 1), 0);
  const own = screen ? ` | canvas ${appCanvas.width}x${appCanvas.height}` : "";
  return `title ${document.title} | ${vertices} vertices | ${last.passes.length} passes | draws ${draws.map((draw) => draw.text).join(", ")} | atlas ${atlasRows} rows | ${framesDrawn} drawn | sum ${sum.toFixed(2)}${own}`;
};
console.log(shown());
for (const step of JSON.parse(stepsText)) {
  if (step.key !== undefined) {
    fire("window", "keydown", { key: step.key, repeat: false, preventDefault() {} });
    fire("window", "keyup", { key: step.key, preventDefault() {} });
    flushFrames();
  } else if (step.click !== undefined) {
    const [x, y] = step.click;
    fire("canvas", "pointerdown", { clientX: x, clientY: y, button: 0 });
    fire("canvas", "pointerup", { clientX: x, clientY: y, button: 0 });
    flushFrames();
  } else if (step.drag !== undefined) {
    // Pressed at (x1, y1), moved in `count` steps (a frame apart) to (x2, y2)
    // and let go there.
    const [x1, y1, x2, y2, count] = step.drag;
    fire("canvas", "pointerdown", { clientX: x1, clientY: y1, button: 0 });
    for (let index = 1; index <= count; index++) {
      const part = index / count;
      fire("canvas", "pointermove", { clientX: x1 + (x2 - x1) * part, clientY: y1 + (y2 - y1) * part, button: 0 });
      flushFrames();
    }
    fire("canvas", "pointerup", { clientX: x2, clientY: y2, button: 0 });
    flushFrames();
  } else if (step.frames !== undefined) {
    for (let index = 0; index < step.frames; index++) flushFrames();
  } else if (step.hide !== undefined || step.show !== undefined) {
    document.visibilityState = step.hide !== undefined ? "hidden" : "visible";
    fire("document", "visibilitychange", {});
    flushFrames();
  } else if (step.pad !== undefined) {
    // Gamepad 0's state: pressed buttons by index, its four axes; null, gone.
    const given = step.pad;
    const connected = gamepads[0] && gamepads[0].connected;
    gamepads[0] = given === null ? null : {
      id: given.id ?? "Pad",
      connected: true,
      buttons: Array.from({ length: 17 }, (_, index) => ({
        pressed: (given.pressed ?? []).includes(index),
        value: (given.pressed ?? []).includes(index) ? 1 : 0,
      })),
      axes: given.axes ?? [0, 0, 0, 0],
      vibrationActuator: {
        playEffect: async (kind, effect) => rumbles.push(`${kind} ${effect.duration} ${effect.strongMagnitude}`),
      },
    };
    if (given !== null && !connected) fire("window", "gamepadconnected", {});
    flushFrames();
    flushFrames();
  } else if (step.sleep !== undefined) {
    await new Promise((done) => setTimeout(done, step.sleep));
    flushFrames();
  } else if (step.leave !== undefined) {
    fire("window", "pagehide", {});
    flushFrames();
  } else if (step.resize !== undefined) {
    [width, height] = step.resize;
    fire("window", "resize", {});
    flushFrames();
  }
  await new Promise((done) => setTimeout(done, 0));
  flushFrames();
  console.log(shown());
}
if (stored.size > 0) console.log(`storage ${JSON.stringify(Object.fromEntries(stored))}`);
for (const asked of phoneAsked) console.log(`phone: ${asked}`);
if (rumbles.length > 0) console.log(`rumbles ${rumbles.join(", ")}`);
if (workersMade.length > 0) console.log(`workers: ${workersMade.join(", ")}`);
