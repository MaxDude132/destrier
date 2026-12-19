// The page side of a Destrier program built with `dst build --target web`.
//
//     <script type="module">
//       import { run } from "./destrier.js";
//       run("app.wasm", document.getElementById("app"));
//     </script>
//
// The program is WebAssembly linked against wasi-libc, so this file gives
// it the few WASI calls it makes (console output, clocks, random bytes)
// and nothing else: there are no files in a page. Then it starts the
// program, which shows its first view, and sends it each event as text.
// The program answers with JSON: the new view, which is compared with the
// one on screen to change only what differs, and commands (fetch, timers,
// local storage, history) whose results go back as events. Clicks on
// links to the page's own URLs, and Back and Forward, change the page
// without loading it again: the program gets the new URL as an event. See library/browser.dst
// for the protocol.

const encoder = new TextEncoder();
const decoder = new TextDecoder();

class Exit extends Error {
  constructor(code) {
    super(`exit ${code}`);
    this.code = code;
  }
}

class Panic extends Error {}

// ----- WASI, the little a page program uses ----------------------------------

function wasi(memory, out) {
  const view = () => new DataView(memory().buffer);
  const bytes = () => new Uint8Array(memory().buffer);
  const ERRNO_BADF = 8;
  const ERRNO_NOSYS = 52;
  const lines = { 1: "", 2: "" };
  const calls = {
    fd_write(fd, iovs, count, written) {
      let total = 0;
      let text = "";
      for (let i = 0; i < count; i++) {
        const pointer = view().getUint32(iovs + i * 8, true);
        const length = view().getUint32(iovs + i * 8 + 4, true);
        text += decoder.decode(bytes().subarray(pointer, pointer + length));
        total += length;
      }
      view().setUint32(written, total, true);
      if (fd !== 1 && fd !== 2) return ERRNO_BADF;
      const parts = (lines[fd] + text).split("\n");
      lines[fd] = parts.pop();
      for (const line of parts) out(fd, line);
      return 0;
    },
    fd_close: () => 0,
    fd_seek: () => ERRNO_BADF,
    fd_fdstat_get(fd, stat) {
      if (fd > 2) return ERRNO_BADF;
      view().setUint8(stat, 2); // a character device
      return 0;
    },
    fd_prestat_get: () => ERRNO_BADF,
    fd_prestat_dir_name: () => ERRNO_BADF,
    environ_sizes_get(count, size) {
      view().setUint32(count, 0, true);
      view().setUint32(size, 0, true);
      return 0;
    },
    environ_get: () => 0,
    args_sizes_get(count, size) {
      view().setUint32(count, 1, true);
      view().setUint32(size, 5, true);
      return 0;
    },
    args_get(argv, buffer) {
      view().setUint32(argv, buffer, true);
      bytes().set(encoder.encode("page\0"), buffer);
      return 0;
    },
    clock_time_get(id, precision, time) {
      const now =
        id === 0
          ? BigInt(Date.now()) * 1000000n
          : BigInt(Math.round(performance.now() * 1e6));
      view().setBigUint64(time, now, true);
      return 0;
    },
    clock_res_get(id, resolution) {
      view().setBigUint64(resolution, 1000n, true);
      return 0;
    },
    random_get(pointer, length) {
      for (let at = 0; at < length; at += 65536) {
        crypto.getRandomValues(bytes().subarray(pointer + at, pointer + Math.min(length, at + 65536)));
      }
      return 0;
    },
    poll_oneoff: () => ERRNO_NOSYS,
    sched_yield: () => 0,
    proc_exit(code) {
      for (const fd of [1, 2]) if (lines[fd]) out(fd, lines[fd]);
      throw new Exit(code);
    },
  };
  // Anything else (files, sockets) is not there.
  return new Proxy(calls, {
    get: (target, name) => target[name] ?? (() => ERRNO_NOSYS),
  });
}

// ----- The DOM -------------------------------------------------------------------
//
// A node is a string (text) or [tag, attributes, children]. An attribute
// `on:<event>` holds the number of the program's handler for that event.
// Children given as {html: markup} (from `unsafe_html`) are markup the
// program trusts, put in with innerHTML as it is.
//
// `<svg>` and everything in it are SVG elements: made in the SVG namespace,
// or the browser does not draw them. A `<foreignObject>`'s children are HTML
// again.

const SVG = "http://www.w3.org/2000/svg";

// Whether a child of `parent` named `tag` is an SVG element.
function inSvg(parent, tag) {
  if (tag === "svg") return true;
  return (
    parent != null &&
    parent.namespaceURI === SVG &&
    parent.localName !== "foreignObject"
  );
}

function create(node, send, svg) {
  if (typeof node === "string") return document.createTextNode(node);
  const [tag, attributes, children] = node;
  const element =
    svg || tag === "svg"
      ? document.createElementNS(SVG, tag)
      : document.createElement(tag);
  element.__destrier = {};
  setAttributes(element, {}, attributes, send);
  // `autofocus` works for elements the program adds, not only on load.
  if (attributes.autofocus === true) setTimeout(() => element.focus(), 0);
  if (Array.isArray(children)) {
    const inside = element.namespaceURI === SVG && tag !== "foreignObject";
    for (const child of children) element.appendChild(create(child, send, inside));
    chooseValue(element, attributes);
  } else {
    element.innerHTML = children.html;
  }
  return element;
}

const PROPERTIES = new Set(["value", "checked", "disabled", "selected", "muted"]);

// The named fields of a form as `[name, value]` pairs, in order, as the
// browser would send them: a checkbox or radio button only when ticked, each
// chosen option of a select, no disabled fields, buttons or files.
function formFields(form) {
  const pairs = [];
  const walk = (node) => {
    for (const child of node.childNodes) {
      if (child.nodeType !== undefined && child.nodeType !== 1) continue;
      if (!child.localName) continue;
      const tag = child.localName;
      const name = child.getAttribute("name");
      if (name && !child.disabled && (tag === "input" || tag === "textarea" || tag === "select")) {
        const type = (child.getAttribute("type") || "").toLowerCase();
        if (tag === "select") {
          for (const option of options(child)) {
            if (option.selected && !option.disabled) pairs.push([name, optionValue(option)]);
          }
        } else if (type === "checkbox" || type === "radio") {
          if (child.checked) pairs.push([name, child.getAttribute("value") ?? "on"]);
        } else if (!["submit", "button", "reset", "image", "file"].includes(type)) {
          pairs.push([name, String(child.value)]);
        }
        if (tag === "select") continue;
      }
      walk(child);
    }
  };
  walk(form);
  return pairs;
}

// A select's options, inside optgroups too.
function options(select) {
  const found = [];
  const walk = (node) => {
    for (const child of node.childNodes) {
      if (child.localName === "option") found.push(child);
      else if (child.localName === "optgroup") walk(child);
    }
  };
  walk(select);
  return found;
}

function optionValue(option) {
  if (option.hasAttribute("value")) return option.getAttribute("value");
  return option.value ? String(option.value) : option.textContent;
}

// A select's value picks among its options, so it is set again once they
// are there.
function chooseValue(element, attributes) {
  if (element.localName === "select" && "value" in attributes && element.value !== attributes.value) {
    element.value = attributes.value;
  }
}

// A key as the program gets it: `Enter`, `k`, `Mod+k` (Control, or ⌘ on a
// Mac), `Alt+ArrowUp`, `Shift+Tab`.
function keyName(happened) {
  const parts = [];
  if (happened.ctrlKey || happened.metaKey) parts.push("Mod");
  if (happened.altKey) parts.push("Alt");
  const key = happened.key || "";
  if (happened.shiftKey && key.length > 1) parts.push("Shift");
  parts.push(key.length === 1 ? key.toLowerCase() : key);
  return parts.join("+");
}

// Whether the element asks for the browser's own action for `key` to be
// stopped (`prevent_keys([...])`, kept in `data-keys`).
function keysStopped(element, key) {
  const keys = element.getAttribute && element.getAttribute("data-keys");
  return keys ? keys.split(" ").includes(key) : false;
}

function setAttributes(element, old, attributes, send) {
  for (const name of Object.keys(old)) {
    if (name in attributes) continue;
    if (name.startsWith("on:")) {
      delete element.__destrier[name.slice(3)];
    } else if (PROPERTIES.has(name)) {
      element[name] = typeof old[name] === "boolean" ? false : "";
    } else {
      element.removeAttribute(name);
    }
  }
  for (const [name, value] of Object.entries(attributes)) {
    if (name.startsWith("on:")) {
      const event = name.slice(3);
      if (!(event in element.__destrier)) {
        element.addEventListener(event, (happened) => {
          const id = element.__destrier[event];
          if (id === undefined) return;
          if (event === "submit") happened.preventDefault();
          const target = happened.target;
          if (event === "keydown" || event === "keyup") {
            const key = keyName(happened);
            if (keysStopped(element, key)) happened.preventDefault();
            send(`event ${id}\n${key}`);
            return;
          }
          const given =
            event === "submit"
              ? JSON.stringify(formFields(element))
              : target && target.type === "checkbox"
              ? String(target.checked)
              : target && "value" in target
                ? String(target.value)
                : "";
          send(`event ${id}\n${given}`);
        });
      }
      element.__destrier[event] = value;
    } else if (PROPERTIES.has(name)) {
      if (element[name] !== value) element[name] = value;
    } else if (typeof value === "boolean") {
      if (value) element.setAttribute(name, "");
      else element.removeAttribute(name);
    } else if (old[name] !== value) {
      element.setAttribute(name, value);
    }
  }
}

function patch(parent, element, old, node, send) {
  const svg = typeof node !== "string" && inSvg(parent, node[0]);
  if (old === undefined) {
    parent.appendChild(create(node, send, svg));
    return;
  }
  // An element whose children are markup and one whose children are nodes
  // are different kinds: the markup's DOM nodes are not the program's.
  const sameKind =
    typeof old === typeof node &&
    (typeof node === "string" ||
      (old[0] === node[0] && Array.isArray(old[2]) === Array.isArray(node[2])));
  if (!sameKind) {
    parent.replaceChild(create(node, send, svg), element);
    return;
  }
  if (typeof node === "string") {
    if (old !== node) element.nodeValue = node;
    return;
  }
  setAttributes(element, old[1], node[1], send);
  if (!Array.isArray(node[2])) {
    if (old[2].html !== node[2].html) element.innerHTML = node[2].html;
    return;
  }
  const oldChildren = old[2];
  const children = node[2];
  const elements = Array.from(element.childNodes);
  for (let i = 0; i < children.length; i++) {
    patch(element, elements[i], oldChildren[i], children[i], send);
  }
  for (let i = elements.length - 1; i >= children.length; i--) {
    element.removeChild(elements[i]);
  }
  chooseValue(element, node[1]);
}

// ----- URLs --------------------------------------------------------------------------
//
// The program reads a URL with only `%`, `/`, `?`, `#`, `&`, `=`, `+`, `"`
// and spaces encoded (library/browser.dst, `url_decode`), so the script
// gives it URLs in that form: each part decoded, then those encoded again.

function part(text) {
  return text
    .replace(/%/g, "%25")
    .replace(/ /g, "%20")
    .replace(/\//g, "%2F")
    .replace(/\?/g, "%3F")
    .replace(/#/g, "%23")
    .replace(/&/g, "%26")
    .replace(/=/g, "%3D")
    .replace(/\+/g, "%2B")
    .replace(/"/g, "%22");
}

function decoded(text) {
  try {
    return decodeURIComponent(text);
  } catch {
    return text;
  }
}

// A URL as the program reads it: `/blog/my%20post?tab=2#top`.
function programUrl(url) {
  const path = url.pathname
    .split("/")
    .map((segment) => part(decoded(segment)))
    .join("/");
  const pairs = [];
  for (const [name, value] of new URLSearchParams(url.search)) pairs.push(`${part(name)}=${part(value)}`);
  const query = pairs.length > 0 ? `?${pairs.join("&")}` : "";
  const fragment = url.hash.length > 1 ? `#${part(decoded(url.hash.slice(1)))}` : "";
  return path + query + fragment;
}

// Whether a route's path (`/blog/{slug}`) matches a URL's path.
function fits(route, pathname) {
  const wanted = route.split("/").filter((piece) => piece !== "");
  const given = pathname.split("/").filter((piece) => piece !== "");
  if (wanted.length !== given.length) return false;
  return wanted.every(
    (piece, index) => (piece.startsWith("{") && piece.endsWith("}")) || piece === decoded(given[index]),
  );
}

// The page's own URLs: the program says which on its first answer.
const pages = { routes: [], every: false };

// Whether the page shows `url` itself (else the browser loads it).
function ownUrl(url) {
  if (url.origin !== location.origin) return false;
  return pages.every || pages.routes.some((route) => fits(route, url.pathname));
}

// After the page changed to a new URL: to its `#fragment`, or to the top.
function scrollFor(url) {
  const id = url.hash.length > 1 ? decoded(url.hash.slice(1)) : "";
  const target = id && document.getElementById(id);
  if (target) target.scrollIntoView();
  else window.scrollTo(0, 0);
}

// Goes to `href` (a link's, or `go`/`replace`'s): in the page when it is
// one of the page's URLs, else by loading it.
function navigate(href, send, replacing) {
  const url = new URL(href, location.href);
  if (!ownUrl(url)) {
    if (replacing) location.replace(url.href);
    else location.assign(url.href);
    return;
  }
  const samePage = url.pathname === location.pathname && url.search === location.search;
  if (replacing) history.replaceState(null, "", url.href);
  else if (url.href !== location.href) history.pushState(null, "", url.href);
  if (samePage && url.hash !== "" && !replacing) {
    // Only the fragment changed: the browser's own scrolling.
    scrollFor(url);
    return;
  }
  send(`url\n${programUrl(url)}`);
  if (!replacing) scrollFor(url);
}

// Link clicks inside the page: those to the page's own URLs change the page
// without loading it, as `go` does.
function followLinks(root, send) {
  root.addEventListener("click", (happened) => {
    if (happened.defaultPrevented || happened.button !== 0) return;
    if (happened.metaKey || happened.ctrlKey || happened.shiftKey || happened.altKey) return;
    const link = happened.target && happened.target.closest ? happened.target.closest("a") : null;
    if (!link || !root.contains(link) || !link.hasAttribute("href")) return;
    const target = link.getAttribute("target");
    if ((target && target !== "_self") || link.hasAttribute("download")) return;
    const url = new URL(link.getAttribute("href"), location.href);
    if (!ownUrl(url)) return;
    happened.preventDefault();
    navigate(url.href, send, false);
  });
  window.addEventListener("popstate", () => send(`url\n${programUrl(new URL(location.href))}`));
}

// ----- Commands ----------------------------------------------------------------------

function perform(command, send, replay) {
  switch (command.do) {
    case "fetch": {
      // An answer the page was rendered with (see `run`).
      const kept = replay.get(`${command.method} ${command.url}\n${command.body}`);
      if (kept && kept.length > 0) {
        const { status, text } = kept.shift();
        queueMicrotask(() => send(`fetched ${command.id}\n${status}\n${text}`));
        break;
      }
      const headers = { ...command.headers };
      // `upload(...)`: the file of an input, sent as a form.
      const upload = headers["x-destrier-upload"];
      if (upload !== undefined) {
        delete headers["x-destrier-upload"];
        const [input, field] = upload.split(" ");
        const form = new FormData();
        const chosen = document.getElementById(input);
        if (chosen && chosen.files && chosen.files.length > 0) form.append(field, chosen.files[0]);
        fetch(command.url, { method: "POST", headers, body: form })
          .then(async (response) => send(`fetched ${command.id}\n${response.status}\n${await response.text()}`))
          .catch((error) => send(`fetched ${command.id}\n0\n${error.message || error}`));
        break;
      }
      const hasType = Object.keys(headers).some((name) => name.toLowerCase() === "content-type");
      if (command.body !== "" && !hasType) headers["content-type"] = "application/json";
      fetch(command.url, {
        method: command.method,
        headers,
        body: command.body === "" ? undefined : command.body,
      })
        .then(async (response) => send(`fetched ${command.id}\n${response.status}\n${await response.text()}`))
        .catch((error) => send(`fetched ${command.id}\n0\n${error.message || error}`));
      break;
    }
    case "after":
      setTimeout(() => send(`timer ${command.id}`), command.milliseconds);
      break;
    case "save":
      localStorage.setItem(command.key, command.value);
      break;
    case "load": {
      const value = localStorage.getItem(command.key);
      queueMicrotask(() =>
        send(value === null ? `loaded ${command.id}\n0` : `loaded ${command.id}\n1\n${value}`),
      );
      break;
    }
    case "remove":
      localStorage.removeItem(command.key);
      break;
    case "title":
      document.title = command.text;
      break;
    case "language":
      document.documentElement.lang = command.code;
      break;
    case "go":
      queueMicrotask(() => navigate(command.url, send, false));
      break;
    case "replace":
      queueMicrotask(() => navigate(command.url, send, true));
      break;
    case "back":
      history.back();
      break;
    case "status":
      // Only for the HTML a server or the build renders: nothing to do here.
      break;
    case "meta": {
      const name = command.name;
      let tag = [...document.head.getElementsByTagName("meta")].find(
        (each) => each.getAttribute("name") === name || each.getAttribute("property") === name,
      );
      if (!tag) {
        // Open Graph tags (`og:title`, link previews) are properties.
        tag = document.createElement("meta");
        tag.setAttribute(name.startsWith("og:") ? "property" : "name", name);
        document.head.appendChild(tag);
      }
      tag.setAttribute("content", command.content);
      break;
    }
  }
}

// ----- Running -------------------------------------------------------------------------

function showProblem(root, text) {
  const box = document.createElement("pre");
  box.className = "destrier-problem";
  box.style.cssText =
    "position:fixed;left:0;right:0;bottom:0;margin:0;padding:1em;background:#fee;color:#900;" +
    "border-top:2px solid #c00;font:14px monospace;white-space:pre-wrap;z-index:99999";
  box.textContent = text;
  (root.ownerDocument || document).body.appendChild(box);
}

// An app (the graphics module) draws in a canvas. Each event goes to the
// program as text (see `destrier_graphics_event` in runtime/graphics.c); the
// program answers with the frame, which the runtime has already turned into
// triangles in its memory: vertices of 20 floats (the position in clip
// space, the color, the place in the image atlas, the normal, the place in
// the world), segments of 5 numbers (first vertex, count, drawn with depth,
// depth cleared, view), a block of 128 floats of lights for each view, and
// the atlas of images, whose changed rows are copied to the GPU. They are
// drawn here with WebGPU, as wgpu-native draws them on the desktop, with the
// same shaders.

const GRAPHICS_SHADER = `
struct Light { position: vec4f, color: vec4f }
struct View { eye: vec4f, ambient: vec4f, lights: array<Light, 8> }
@group(0) @binding(0) var<uniform> scene: View;
@group(0) @binding(1) var atlas: texture_2d<f32>;
@group(0) @binding(2) var atlas_sampler: sampler;
struct Out {
    @builtin(position) position: vec4f,
    @location(0) color: vec4f,
    @location(1) surface: vec4f,
    @location(2) normal: vec4f,
    @location(3) world: vec4f,
}
@vertex fn vertex_main(@location(0) position: vec4f, @location(1) color: vec4f,
        @location(2) surface: vec4f, @location(3) normal: vec4f,
        @location(4) world: vec4f) -> Out {
    var out: Out;
    out.position = position;
    out.color = color;
    out.surface = surface;
    out.normal = normal;
    out.world = world;
    return out;
}
@fragment fn fragment_main(in: Out) -> @location(0) vec4f {
    let sampled = textureSample(atlas, atlas_sampler, in.surface.xy);
    let base = in.color * mix(vec4f(1.0), sampled, in.surface.z);
    if (scene.eye.w < 0.5 || in.surface.w > 0.5) {
        return base;
    }
    let normal = normalize(in.normal.xyz);
    let to_eye = normalize(scene.eye.xyz - in.world.xyz);
    var lit = scene.ambient.rgb * base.rgb;
    let count = u32(scene.ambient.w);
    for (var index = 0u; index < count; index++) {
        let light = scene.lights[index];
        var toward = light.position.xyz;
        var strength = 1.0;
        if (light.position.w > 0.5) {
            let offset = light.position.xyz - in.world.xyz;
            let distance = length(offset);
            toward = offset / max(distance, 0.0001);
            if (light.color.w > 0.0) {
                let fade = clamp(1.0 - distance / light.color.w, 0.0, 1.0);
                strength = fade * fade;
            }
        }
        let diffuse = max(dot(normal, toward), 0.0);
        var shine = 0.0;
        if (diffuse > 0.0) {
            let half_way = normalize(toward + to_eye);
            shine = pow(max(dot(normal, half_way), 0.0), in.world.w) * in.normal.w;
        }
        lit += (base.rgb * diffuse + vec3f(shine)) * light.color.rgb * strength;
    }
    return vec4f(lit, base.a);
}
`;

// The name the program gets for a key: "Left", "Space", "Enter", "a", "7".
function graphicsKey(happened) {
  const key = happened.key || "";
  const named = {
    ArrowLeft: "Left", ArrowRight: "Right", ArrowUp: "Up", ArrowDown: "Down",
    " ": "Space", Enter: "Enter", Escape: "Escape", Tab: "Tab", Backspace: "Backspace",
    Shift: "Shift", Control: "Control", Alt: "Alt", Meta: "Meta",
  };
  if (named[key]) return named[key];
  return key.length === 1 ? key.toLowerCase() : key;
}

// The text at `pointer` in the program's memory, up to its NUL byte.
function cText(memory, pointer) {
  const bytes = new Uint8Array(memory().buffer, pointer);
  let end = 0;
  while (bytes[end] !== 0) end++;
  return decoder.decode(bytes.subarray(0, end));
}

async function runApp(instance, memory, root, settings) {
  const exports = instance.exports;
  const [title, , , frames] = settings.split("\n");
  const page = root.ownerDocument || document;
  if (title) page.title = title;
  page.body.style.margin = "0";
  const canvas = page.createElement("canvas");
  canvas.style.display = "block";
  canvas.style.width = "100vw";
  canvas.style.height = "100vh";
  canvas.style.touchAction = "none";
  canvas.tabIndex = 0;
  root.appendChild(canvas);
  if (!navigator.gpu) {
    showProblem(root, "this browser cannot draw the app: it has no WebGPU");
    return;
  }
  const adapter = await navigator.gpu.requestAdapter();
  if (!adapter) {
    showProblem(root, "this browser cannot draw the app: WebGPU found no GPU");
    return;
  }
  const device = await adapter.requestDevice();
  const context = canvas.getContext("webgpu");
  const format = navigator.gpu.getPreferredCanvasFormat();
  const module = device.createShaderModule({ code: GRAPHICS_SHADER });
  const ATLAS = 2048;
  const VIEW_BYTES = 512;
  const bindings = device.createBindGroupLayout({
    entries: [
      {
        binding: 0,
        visibility: GPUShaderStage.VERTEX | GPUShaderStage.FRAGMENT,
        buffer: { type: "uniform", hasDynamicOffset: true, minBindingSize: 288 },
      },
      { binding: 1, visibility: GPUShaderStage.FRAGMENT, texture: { sampleType: "float" } },
      { binding: 2, visibility: GPUShaderStage.FRAGMENT, sampler: { type: "filtering" } },
    ],
  });
  const layout = device.createPipelineLayout({ bindGroupLayouts: [bindings] });
  const atlas = device.createTexture({
    size: [ATLAS, ATLAS],
    format: "rgba8unorm",
    usage: GPUTextureUsage.TEXTURE_BINDING | GPUTextureUsage.COPY_DST,
  });
  const sampler = device.createSampler({ magFilter: "linear", minFilter: "linear" });
  const pipeline = (depth) =>
    device.createRenderPipeline({
      layout,
      vertex: {
        module,
        entryPoint: "vertex_main",
        buffers: [{
          arrayStride: 80,
          attributes: [0, 1, 2, 3, 4].map((index) => ({
            shaderLocation: index,
            offset: index * 16,
            format: "float32x4",
          })),
        }],
      },
      fragment: {
        module,
        entryPoint: "fragment_main",
        targets: [{
          format,
          blend: {
            color: { srcFactor: "src-alpha", dstFactor: "one-minus-src-alpha", operation: "add" },
            alpha: { srcFactor: "one", dstFactor: "one-minus-src-alpha", operation: "add" },
          },
        }],
      },
      primitive: { topology: "triangle-list", cullMode: depth ? "back" : "none", frontFace: "ccw" },
      depthStencil: {
        format: "depth24plus",
        depthWriteEnabled: depth,
        depthCompare: depth ? "less" : "always",
      },
      multisample: { count: 4 },
    });
  const flat = pipeline(false);
  const deep = pipeline(true);
  let vertices = null;
  let uniforms = null;
  let group = null;
  let size = { width: 0, height: 0, pixelWidth: 0, pixelHeight: 0 };
  let color = null;
  let depth = null;
  const resize = () => {
    const width = canvas.clientWidth || 1;
    const height = canvas.clientHeight || 1;
    const ratio = window.devicePixelRatio || 1;
    const pixelWidth = Math.max(1, Math.round(width * ratio));
    const pixelHeight = Math.max(1, Math.round(height * ratio));
    if (pixelWidth === size.pixelWidth && pixelHeight === size.pixelHeight) return false;
    size = { width, height, pixelWidth, pixelHeight };
    canvas.width = pixelWidth;
    canvas.height = pixelHeight;
    context.configure({ device, format, alphaMode: "opaque" });
    if (color) color.destroy();
    if (depth) depth.destroy();
    const texture = (textureFormat) =>
      device.createTexture({
        size: [pixelWidth, pixelHeight],
        format: textureFormat,
        sampleCount: 4,
        usage: GPUTextureUsage.RENDER_ATTACHMENT,
      });
    color = texture(format);
    depth = texture("depth24plus");
    return true;
  };
  resize();

  // A buffer at least `bytes` long, made anew (twice as long) when `old`
  // is too short.
  const grown = (old, bytes, usage) => {
    if (old && old.size >= bytes) return old;
    if (old) old.destroy();
    let room = 65536;
    while (room < bytes) room *= 2;
    return device.createBuffer({ size: room, usage: usage | GPUBufferUsage.COPY_DST });
  };
  const draw = (segmentCount) => {
    const buffer = memory().buffer;
    const vertexCount = exports.destrier_graphics_vertex_count();
    const data = new Float32Array(buffer, exports.destrier_graphics_vertices(), vertexCount * 20);
    const segments = new Int32Array(buffer, exports.destrier_graphics_segments(), segmentCount * 5);
    const clear = new Float32Array(buffer, exports.destrier_graphics_clear(), 4);
    const viewCount = exports.destrier_graphics_view_count();
    const views = new Float32Array(buffer, exports.destrier_graphics_views(), viewCount * 128);
    if (vertexCount > 0) {
      vertices = grown(vertices, data.byteLength, GPUBufferUsage.VERTEX);
      device.queue.writeBuffer(vertices, 0, data);
    }
    if (viewCount > 0) {
      const before = uniforms;
      uniforms = grown(uniforms, views.byteLength, GPUBufferUsage.UNIFORM);
      if (uniforms !== before) {
        group = device.createBindGroup({
          layout: bindings,
          entries: [
            { binding: 0, resource: { buffer: uniforms, offset: 0, size: 288 } },
            { binding: 1, resource: atlas.createView() },
            { binding: 2, resource: sampler },
          ],
        });
      }
      device.queue.writeBuffer(uniforms, 0, views);
    }
    const changed = exports.destrier_graphics_atlas_changed();
    if (changed > 0) {
      const top = Math.floor(changed / 65536);
      const rows = (changed % 65536) - top;
      const pixels = new Uint8Array(buffer, exports.destrier_graphics_atlas() + top * ATLAS * 4, rows * ATLAS * 4);
      device.queue.writeTexture(
        { texture: atlas, origin: [0, top] },
        pixels,
        { bytesPerRow: ATLAS * 4, rowsPerImage: rows },
        [ATLAS, rows],
      );
    }
    const commands = device.createCommandEncoder();
    const view = context.getCurrentTexture().createView();
    for (let index = 0; index < segmentCount; index++) {
      const [first, count, deepSegment, clearDepth, segmentView] = segments.subarray(index * 5, index * 5 + 5);
      if (index > 0 && count === 0 && !clearDepth) continue;
      const pass = commands.beginRenderPass({
        colorAttachments: [{
          view: color.createView(),
          resolveTarget: view,
          loadOp: index === 0 ? "clear" : "load",
          storeOp: "store",
          clearValue: { r: clear[0], g: clear[1], b: clear[2], a: clear[3] },
        }],
        depthStencilAttachment: {
          view: depth.createView(),
          depthLoadOp: index === 0 || clearDepth ? "clear" : "load",
          depthStoreOp: "store",
          depthClearValue: 1,
        },
      });
      if (count > 0 && group) {
        pass.setPipeline(deepSegment ? deep : flat);
        pass.setBindGroup(0, group, [segmentView * VIEW_BYTES]);
        pass.setVertexBuffer(0, vertices);
        pass.draw(count, 1, first, 0);
      }
      pass.end();
    }
    device.queue.submit([commands.finish()]);
  };

  let stopped = false;
  let pending = false;
  const send = (event) => {
    if (stopped) return;
    const data = encoder.encode(event);
    const pointer = exports.destrier_page_buffer(data.length);
    new Uint8Array(memory().buffer, pointer, data.length).set(data);
    let segmentCount;
    try {
      segmentCount = exports.destrier_graphics_event(pointer, data.length, size.width, size.height);
    } catch (problem) {
      const message = problem instanceof Panic ? `panic: ${problem.message}` : String(problem);
      console.error(message);
      showProblem(root, message);
      stopped = true;
      return;
    }
    if (segmentCount < 0) return;
    const titled = cText(memory, exports.destrier_graphics_title());
    if (titled) page.title = titled;
    pending = segmentCount;
  };
  const show = () => {
    if (pending !== false && !stopped) {
      draw(pending);
      pending = false;
    }
  };

  send(`start\n${size.width}\n${size.height}`);
  show();
  window.addEventListener("keydown", (happened) => {
    if (happened.repeat) return;
    send(`key_down\n${graphicsKey(happened)}`);
    if (["ArrowLeft", "ArrowRight", "ArrowUp", "ArrowDown", " ", "Tab", "Backspace"].includes(happened.key)) {
      happened.preventDefault();
    }
    requestAnimationFrame(show);
  });
  window.addEventListener("keyup", (happened) => {
    send(`key_up\n${graphicsKey(happened)}`);
    requestAnimationFrame(show);
  });
  const pointer = (kind) => (happened) => {
    const box = canvas.getBoundingClientRect();
    const x = happened.clientX - box.left;
    const y = happened.clientY - box.top;
    send(kind === "pointer_move" ? `${kind}\n${x}\n${y}` : `${kind}\n${x}\n${y}\n${happened.button + 1}`);
    requestAnimationFrame(show);
  };
  canvas.addEventListener("pointerdown", pointer("pointer_down"));
  canvas.addEventListener("pointerup", pointer("pointer_up"));
  canvas.addEventListener("pointermove", pointer("pointer_move"));
  window.addEventListener("resize", () => {
    if (resize()) {
      send(`resize\n${size.width}\n${size.height}`);
      requestAnimationFrame(show);
    }
  });
  if (frames === "1") {
    let last = performance.now();
    const tick = (now) => {
      if (stopped) return;
      send(`frame\n${Math.max(0, (now - last) / 1000)}\n${size.width}\n${size.height}`);
      last = now;
      show();
      requestAnimationFrame(tick);
    };
    requestAnimationFrame(tick);
  }
}

// Loads the program from `url` and runs it in `root` (an element, emptied).
// Gives a function that sends an event by hand (for tests).
export async function run(url, root) {
  let instance;
  const memory = () => instance.exports.memory;
  const out = (fd, line) => (fd === 1 ? console.log(line) : console.error(line));
  const imports = {
    wasi_snapshot_preview1: wasi(memory, out),
    destrier: {
      panic(pointer, length) {
        throw new Panic(decoder.decode(new Uint8Array(memory().buffer, pointer, length)));
      },
    },
  };
  const response = fetch(url);
  const compiled =
    WebAssembly.instantiateStreaming && typeof Response !== "undefined"
      ? await WebAssembly.instantiateStreaming(response, imports).catch(async () =>
          WebAssembly.instantiate(await (await fetch(url)).arrayBuffer(), imports),
        )
      : await WebAssembly.instantiate(await (await response).arrayBuffer(), imports);
  instance = compiled.instance;

  // A page rendered ahead (by `dst build --target web`, or by its server
  // for each request) holds what its first fetches gave: the program gets
  // the same answers, so it comes to the state the page shows, without
  // asking again. They are only for those first fetches.
  const replay = new Map();
  const kept = root.querySelector("script#destrier-replay");
  if (kept) {
    try {
      for (const { method, url, body, status, text } of JSON.parse(kept.textContent)) {
        const key = `${method} ${url}\n${body}`;
        if (!replay.has(key)) replay.set(key, []);
        replay.get(key).push({ status, text });
      }
    } catch {
      replay.clear();
    }
  }
  // The ready-made HTML goes; the program's first view replaces it before
  // the browser paints, as do the views after the replayed answers.
  root.textContent = "";
  let shown;
  let busy = false;
  const queue = [];
  const send = (event) => {
    queue.push(event);
    if (busy) return;
    busy = true;
    try {
      while (queue.length > 0) answer(queue.shift());
    } finally {
      busy = false;
    }
  };
  const answer = (event) => {
    const exports = instance.exports;
    const data = encoder.encode(event);
    const pointer = exports.destrier_page_buffer(data.length);
    new Uint8Array(memory().buffer, pointer, data.length).set(data);
    let text;
    try {
      const at = exports.destrier_page_event(pointer, data.length);
      const length = exports.destrier_page_answer_length();
      text = decoder.decode(new Uint8Array(memory().buffer, at, length));
    } catch (problem) {
      const message = problem instanceof Panic ? `panic: ${problem.message}` : String(problem);
      console.error(message);
      showProblem(root, message);
      return;
    }
    if (text === "") return;
    const reply = JSON.parse(text);
    if (reply.routes) {
      pages.routes = reply.routes;
      pages.every = reply.every === true;
    }
    patch(root, root.firstChild, shown, reply.view, send);
    shown = reply.view;
    for (const command of reply.run) perform(command, send, replay);
  };

  try {
    if (instance.exports._initialize) instance.exports._initialize();
    const code = instance.exports.destrier_page_main();
    if (code !== 0) throw new Exit(code);
  } catch (problem) {
    if (!(problem instanceof Exit)) {
      const message = problem instanceof Panic ? `panic: ${problem.message}` : String(problem);
      console.error(message);
      showProblem(root, message);
      return send;
    }
    if (problem.code !== 0) {
      showProblem(root, `the program stopped with code ${problem.code} (see the console)`);
      return send;
    }
  }
  // A program that started an app draws in a canvas instead.
  const settings = instance.exports.destrier_graphics_settings
    ? cText(memory, instance.exports.destrier_graphics_settings())
    : "";
  if (settings !== "") {
    await runApp(instance, memory, root, settings);
    return send;
  }
  followLinks(root, send);
  // Keys pressed when nothing has the focus go to the view's outermost
  // element, when it listens for them (`on_key`).
  if (typeof document.addEventListener === "function") document.addEventListener("keydown", (happened) => {
    if (happened.target !== document.body && happened.target !== document.documentElement) return;
    const first = root.firstElementChild;
    if (!first || !first.__destrier || first.__destrier.keydown === undefined) return;
    const key = keyName(happened);
    if (keysStopped(first, key)) happened.preventDefault();
    send(`event ${first.__destrier.keydown}\n${key}`);
  });
  send(`start\n${programUrl(new URL(location.href))}`);
  if (location.hash.length > 1) scrollFor(new URL(location.href));
  // The replayed answers arrive as microtasks of this task; after them,
  // fetches go to the network.
  setTimeout(() => replay.clear(), 0);
  return send;
}
