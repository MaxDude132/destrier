// Runs a page built with `dst build --target web` in Node, with just enough
// of a DOM for runtime/destrier.js, then follows a script of steps given as
// JSON: `{"click": "button text"}`, `{"type": ["input index", "text"]}`,
// `{"fill": ["field name", "text"]}` (an input or textarea; for a select,
// the value or list of values to choose), `{"tick": "field name"}` (a
// checkbox), `{"check": input index}` (a checkbox or radio button by index), `{"point": [x, y]}` (a press at that point of the first
// canvas, in its own pixels), `{"submit": form index}`, `{"wait": milliseconds}`, `{"head": 1}` (prints
// the title and the tags added to the head instead), `{"key": "Escape"}` (a
// key pressed where the focus is), `{"shortcut": "Shift+s"}` (with Control), `{"focus": 1}` (prints what has the
// focus instead), `{"grip": [index, "ArrowDown"]}` (a key pressed on the
// handle of a `reorderable_list`'s item), `{"theme": "dark"}` (the system's
// theme; prints the background of the first canvas instead), `{"wheel": [x, y,
// dx, dy]}` (over the first canvas; prints whether the page kept from
// scrolling too), `{"link": "link text"}`
// (a click on an `a`), `{"back": true}`, `{"forward": true}`. Prints the
// page's text (`#app`'s HTML) after the start and after each step; after a
// link, Back or Forward, the URL first (`at /blog/hello`, or `load <url>`
// when the browser would have loaded the page).
//
//     node tests/browser/page.mjs <folder> <name> '<steps>' ['<replay>']
//
// A replay (JSON, as a rendered page holds it) goes into `#app` as the
// page's `script#destrier-replay`. Prints `network: <n>` at the end, the
// number of fetches the fake server answered.
//
// The page starts at the URL in the environment's PAGE_URL (default `/`).
//
// `fetch` answers from a fake notes server (examples/notes): `GET
// /api/notes` lists the notes, `POST` adds one, `DELETE /api/notes/<id>`
// removes one.

import { readFile } from "node:fs/promises";
import { pathToFileURL } from "node:url";
import path from "node:path";
import { PageWorker, workersMade } from "./worker.mjs";

globalThis.Worker = PageWorker;

class Node {
  constructor(name) {
    this.nodeName = name;
    this.childNodes = [];
    this.parentNode = null;
    this.ownerDocument = document;
  }
  appendChild(child) {
    if (child.parentNode) child.parentNode.removeChild(child);
    child.parentNode = this;
    this.childNodes.push(child);
    return child;
  }
  removeChild(child) {
    this.childNodes = this.childNodes.filter((each) => each !== child);
    child.parentNode = null;
    return child;
  }
  replaceChild(next, old) {
    const at = this.childNodes.indexOf(old);
    if (next.parentNode) next.parentNode.removeChild(next);
    this.childNodes[at] = next;
    next.parentNode = this;
    old.parentNode = null;
    return old;
  }
  get firstChild() {
    return this.childNodes[0] ?? null;
  }
  get textContent() {
    return this.childNodes.map((child) => child.textContent).join("");
  }
  // Only `tag#id` and `.class`.
  querySelector(selector) {
    if (selector.startsWith(".")) return this.querySelectorAll?.(selector)[0] ?? null;
    const [tag, id] = selector.split("#");
    for (const child of this.childNodes) {
      if (!(child instanceof Element)) continue;
      if (child.tagName === tag && child.attributes.get("id") === id) return child;
      const found = child.querySelector(selector);
      if (found) return found;
    }
    return null;
  }
  set textContent(value) {
    this.childNodes = [];
    if (value !== "") this.appendChild(new Text(value));
  }
}

class Text extends Node {
  constructor(value) {
    super("#text");
    this.nodeValue = value;
  }
  get textContent() {
    return this.nodeValue;
  }
  get html() {
    return this.nodeValue.replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;");
  }
}

// Markup put in with innerHTML, kept as it is.
class Markup extends Node {
  constructor(value) {
    super("#markup");
    this.markup = value;
  }
  get textContent() {
    return this.markup.replace(/<[^>]*>/g, "");
  }
  get html() {
    return this.markup;
  }
}

const HTML = "http://www.w3.org/1999/xhtml";

class Element extends Node {
  constructor(tag, namespace = HTML) {
    super(namespace === HTML ? tag.toUpperCase() : tag);
    this.tagName = tag;
    this.localName = tag;
    this.namespaceURI = namespace;
    this.attributes = new Map();
    this.listeners = {};
    this.style = {};
    this.value = "";
    this.checked = false;
    this.disabled = false;
    this.selected = false;
    if (tag === "select") {
      // A select's value is its first chosen option's; setting it chooses.
      Object.defineProperty(this, "value", {
        get: () => {
          const chosen = this.getElementsByTagName("option").find((option) => option.selected);
          return chosen ? (chosen.value || chosen.textContent) : "";
        },
        set: (value) => {
          for (const option of this.getElementsByTagName("option")) option.selected = (option.value || option.textContent) === value;
        },
      });
    }
  }
  get type() {
    return this.attributes.get("type") ?? "";
  }
  set innerHTML(value) {
    this.childNodes = [];
    if (value !== "") this.appendChild(new Markup(value));
  }
  setAttribute(name, value) {
    this.attributes.set(name, String(value));
  }
  getAttribute(name) {
    return this.attributes.get(name) ?? null;
  }
  getElementsByTagName(tag) {
    return this.childNodes.flatMap((child) =>
      child instanceof Element ? [...(child.tagName === tag ? [child] : []), ...child.getElementsByTagName(tag)] : [],
    );
  }
  removeAttribute(name) {
    this.attributes.delete(name);
  }
  getAttribute(name) {
    return this.attributes.has(name) ? this.attributes.get(name) : null;
  }
  hasAttribute(name) {
    return this.attributes.has(name);
  }
  get children() {
    return this.childNodes.filter((child) => child instanceof Element);
  }
  get parentElement() {
    return this.parentNode instanceof Element ? this.parentNode : null;
  }
  // Only a tag, `.class` or `[name]`.
  closest(wanted) {
    for (let node = this; node instanceof Element; node = node.parentNode) {
      const classes = (node.getAttribute("class") ?? "").split(" ");
      if (wanted === `[${wanted.slice(1, -1)}]` && node.attributes.has(wanted.slice(1, -1))) return node;
      if (node.tagName === wanted || (wanted.startsWith(".") && classes.includes(wanted.slice(1)))) return node;
    }
    return null;
  }
  contains(other) {
    for (let node = other; node; node = node.parentNode) if (node === this) return true;
    return false;
  }
  focus() {
    document.activeElement = this;
    for (const listener of documentFocus) listener({ target: this });
  }
  blur() {
    if (document.activeElement === this) document.activeElement = document.body;
  }
  // Only `.class > [name=value]`: the elements with that attribute whose
  // parent has that class; `[name]`; and `.class`.
  querySelectorAll(selector) {
    // What Tab reaches: here, the buttons.
    if (selector.startsWith("a[href],button")) {
      return this.querySelectorAll("button").filter((button) => !button.attributes.has("disabled") && !button.disabled);
    }
    // And a list of tags.
    if (/^\w+(, \w+)*$/.test(selector)) {
      const tags = selector.split(", ");
      const within = (node) =>
        node.childNodes.flatMap((child) =>
          child instanceof Element ? [...(tags.includes(child.tagName) ? [child] : []), ...within(child)] : [],
        );
      return within(this);
    }
    const plain = /^(?:\[([\w-]+)\]|\.([\w-]+))$/.exec(selector);
    if (plain) {
      const [, has, named] = plain;
      const fits = (child) =>
        has ? child.attributes.has(has) : (child.getAttribute("class") ?? "").split(" ").includes(named);
      const within = (node) =>
        node.childNodes.flatMap((child) =>
          child instanceof Element ? [...(fits(child) ? [child] : []), ...within(child)] : [],
        );
      return within(this);
    }
    const found = /^\.([\w-]+) > \[([\w-]+)=([\w-]+)\]$/.exec(selector);
    if (!found) return [];
    const [, parentClass, name, value] = found;
    const inside = (node) =>
      node.childNodes.flatMap((child) =>
        child instanceof Element
          ? [
              ...(child.getAttribute(name) === value &&
              (node.getAttribute?.("class") ?? "").split(" ").includes(parentClass)
                ? [child]
                : []),
              ...inside(child),
            ]
          : [],
      );
    return inside(this);
  }
  // A click, bubbling up from here; whether a listener prevented it. On
  // a file input (`take_photo`, `pick_photo`), a photo is chosen at once.
  click() {
    if (this.tagName === "input" && this.getAttribute("type") === "file") {
      const camera = this.getAttribute("capture") ?? "none";
      phoneAsked.push(`photo ${this.getAttribute("accept")} capture ${camera}`);
      this.files = [new File([new Uint8Array([0xff, 0xd8, 0xff, 0xe0])], "shot.jpg", { type: "image/jpeg" })];
      this.dispatch("change");
      return false;
    }
    if (this.tagName === "input" && this.getAttribute("type") === "checkbox") {
      this.checked = !this.checked;
      this.dispatch("change");
      return false;
    }
    const event = {
      target: this,
      button: 0,
      defaultPrevented: false,
      metaKey: false,
      ctrlKey: false,
      shiftKey: false,
      altKey: false,
      preventDefault() {
        this.defaultPrevented = true;
      },
    };
    for (let node = this; node instanceof Element; node = node.parentNode) {
      for (const listener of node.listeners.click ?? []) listener(event);
    }
    return event.defaultPrevented;
  }
  // Elements are laid out at their own size, at the page's top left.
  getBoundingClientRect() {
    return {
      left: 0,
      top: 0,
      width: Number(this.getAttribute("data-width") ?? 0),
      height: Number(this.getAttribute("data-height") ?? 0),
      right: Number(this.getAttribute("data-width") ?? 0),
      bottom: Number(this.getAttribute("data-height") ?? 0),
    };
  }
  get isConnected() {
    for (let node = this; node; node = node.parentNode) if (node === document.body) return true;
    return false;
  }
  scrollIntoView() {
    scrolled = `#${this.getAttribute("id")}`;
  }
  addEventListener(name, listener) {
    (this.listeners[name] ??= []).push(listener);
  }
  // The browser's events that destrier.js sends itself.
  dispatchEvent(event) {
    for (let node = this; node instanceof Element; node = node.parentNode) {
      for (const listener of node.listeners[event.type] ?? []) listener({ type: event.type, target: this, preventDefault() {} });
    }
  }
  requestSubmit() {
    this.dispatch("submit");
  }
  dispatch(name) {
    let prevented = false;
    for (const listener of this.listeners[name] ?? []) {
      listener({ target: this, preventDefault: () => (prevented = true) });
    }
    return prevented;
  }
  get html() {
    const attributes = [...this.attributes].map(([name, value]) => ` ${name}="${value}"`).join("");
    const properties =
      this.tagName === "input" || this.tagName === "textarea" || this.tagName === "select"
        ? ` value="${this.value}"${this.checked ? " checked" : ""}`
        : this.tagName === "option" && this.selected
          ? " selected"
          : "";
    const optionValue = this.tagName === "option" && this.value ? ` value="${this.value}"` : "";
    // Like XMLSerializer: an element in another namespace than its parent's
    // says which, so a test sees where the page made it.
    const parent = this.parentNode?.namespaceURI ?? HTML;
    const namespace = this.namespaceURI !== parent ? ` xmlns="${this.namespaceURI}"` : "";
    return `<${this.tagName}${namespace}${attributes}${optionValue}${properties}>${this.childNodes.map((child) => child.html).join("")}</${this.tagName}>`;
  }
}

// The document's own listeners: only keys (`shortcut`) and the focus are
// told to them.
const documentKeys = [];
const documentFocus = [];
globalThis.document = {
  addEventListener: (name, listener) => {
    if (name === "keydown") documentKeys.push(listener);
    if (name === "focusin") documentFocus.push(listener);
  },
  createElement: (tag) => new Element(tag),
  querySelector: () => null,
  createElementNS: (namespace, tag) => new Element(tag, namespace),
  createTextNode: (value) => new Text(value),
  getElementById: (id) => {
    const find = (node) => {
      if (node instanceof Element && node.getAttribute("id") === id) return node;
      for (const child of node.childNodes) {
        const found = find(child);
        if (found) return found;
      }
      return null;
    };
    return find(document.body);
  },
  body: null,
  // What has the keyboard's focus (`focus()` gives it).
  activeElement: null,
  head: null,
  title: "",
  // `<html>`, for its `lang`.
  documentElement: { lang: "" },
};

// The page's URL and history: `history` changes `location` without loading;
// `location.assign` stands for loading another page.
let scrolled = "";
let loaded = null;
const startUrl = process.env.PAGE_URL || "/";
const entries = [new URL(startUrl, "http://localhost:8000")];
let entry = 0;
const windowListeners = {};
globalThis.location = {
  get href() {
    return entries[entry].href;
  },
  get origin() {
    return entries[entry].origin;
  },
  get pathname() {
    return entries[entry].pathname;
  },
  get search() {
    return entries[entry].search;
  },
  get hash() {
    return entries[entry].hash;
  },
  assign: (url) => (loaded = url),
  replace: (url) => (loaded = url),
  reload: () => (loaded = location.href),
};
globalThis.history = {
  pushState(state, title, url) {
    entries.splice(entry + 1);
    entries.push(new URL(url, location.href));
    entry = entries.length - 1;
  },
  replaceState(state, title, url) {
    entries[entry] = new URL(url, location.href);
  },
  back() {
    if (entry > 0) {
      entry--;
      for (const listener of windowListeners.popstate ?? []) listener({});
    }
  },
  forward() {
    if (entry < entries.length - 1) {
      entry++;
      for (const listener of windowListeners.popstate ?? []) listener({});
    }
  },
};
globalThis.window = {
  addEventListener: (name, listener) => (windowListeners[name] ??= []).push(listener),
  scrollTo: () => (scrolled = "top"),
  matchMedia: () => ({ addEventListener: (name, listener) => themeListeners.push(listener) }),
};
// The theme's variables in the page's style sheet, the dark ones when the
// system is (`theme`), and nothing else of an element's style.
let dark = false;
const themeListeners = [];
globalThis.getComputedStyle = () => ({
  getPropertyValue(name) {
    const css = document.body.getElementsByTagName("style").map((style) => style.textContent).join("");
    const [light, night] = css.split("prefers-color-scheme: dark");
    const of = (text) => new RegExp(`${name}:([^;}]*)`).exec(text ?? "")?.[1];
    const found = (dark ? of(night) : undefined) ?? of(light) ?? "";
    const other = /^var\((.*)\)$/.exec(found);
    return other ? this.getPropertyValue(other[1]) : found;
  },
});
// Web Audio, as far as destrier.js uses it: the pieces of sound it queues
// are noted (how many, and the loudest sample), and shown at the end.
const sounds = { pieces: 0, peak: 0 };
const started = performance.now();
globalThis.addEventListener = window.addEventListener;
globalThis.removeEventListener = (name, listener) => {
  windowListeners[name] = (windowListeners[name] ?? []).filter((each) => each !== listener);
};
globalThis.AudioContext = class {
  state = "running";
  sampleRate = 48000;
  destination = {};
  get currentTime() {
    return (performance.now() - started) / 1000;
  }
  createBuffer(channels, length) {
    const data = Array.from({ length: channels }, () => new Float32Array(length));
    return { getChannelData: (channel) => data[channel] };
  }
  createBufferSource() {
    return {
      connect() {},
      start() {
        sounds.pieces++;
        for (const sample of this.buffer.getChannelData(0)) {
          sounds.peak = Math.max(sounds.peak, Math.abs(sample));
        }
      },
    };
  }
  resume() {
    return Promise.resolve();
  }
};
document.body = new Element("body");
document.head = new Element("head");
const storage = new Map();
globalThis.localStorage = {
  getItem: (key) => (storage.has(key) ? storage.get(key) : null),
  // Full after 5 MB, as in a browser.
  setItem(key, value) {
    if (String(value).length > 5_000_000) throw new DOMException("the quota was exceeded", "QuotaExceededError");
    storage.set(key, String(value));
  },
  removeItem: (key) => storage.delete(key),
};

// The browser's recorder: two channels of three samples, whatever it hears.
globalThis.MediaRecorder = class extends EventTarget {
  state = "inactive";
  start() {
    this.state = "recording";
  }
  stop() {
    this.state = "inactive";
    this.dispatchEvent(Object.assign(new Event("dataavailable"), { data: "webm" }));
    this.dispatchEvent(new Event("stop"));
  }
};
globalThis.OfflineAudioContext = class {
  async decodeAudioData() {
    const channels = [[0.5, -1, 2], [0.25, -1, 2]];
    return { length: 3, numberOfChannels: 2, getChannelData: (at) => channels[at] };
  }
};

// A phone's browser: what `haptic` and `share` asked of it, shown at the
// end.
const phoneAsked = [];
Object.defineProperty(globalThis, "navigator", {
  value: {
    vibrate: (pattern) => phoneAsked.push(`vibrate ${JSON.stringify(pattern)}`),
    geolocation: {
      getCurrentPosition(found, failed, options) {
        phoneAsked.push(`position high accuracy ${options.enableHighAccuracy}`);
        if (options.enableHighAccuracy) {
          found({ coords: { latitude: 59.91, longitude: 10.75, accuracy: 20, altitude: null }, timestamp: 1700000000000 });
        } else {
          failed({ code: 1, message: "User denied Geolocation" });
        }
      },
    },
    // Hears what `MediaRecorder` below says, or refuses the second time.
    mediaDevices: {
      getUserMedia: async () => {
        if (phoneAsked.includes("microphone")) throw Object.assign(new Error("Permission denied"), { name: "NotAllowedError" });
        phoneAsked.push("microphone");
        return { getTracks: () => [{ stop: () => phoneAsked.push("microphone off") }] };
      },
    },
    canShare: () => true,
    share: async ({ text, title, files }) => {
      const names = (files ?? []).map((file) => `${file.name} ${file.type} ${file.size}`);
      phoneAsked.push(`share ${title ?? ""}|${text ?? ""}|${names.join(",")}`);
    },
  },
  configurable: true,
});

// With PAGE_EARLY (steps in JSON), the page is then started again, from the
// HTML of its first view, and the steps are done before its program is
// there: `{"type": [index, text]}` in an input, `{"tick": index}`,
// `{"click": label}` on a button (its text) and `{"submit": index}`.
let arrived = Promise.resolve();
// A field as the page was sent, with `value`. A slider's value is a number
// in the browser's own writing: "3" where the page has "3.0".
function asSent(field, value) {
  if (field.getAttribute("type") === "range") {
    let now = "";
    Object.defineProperty(field, "value", { get: () => now, set: (to) => (now = String(Number(to))) });
  }
  field.defaultValue = field.value = value;
  field.cloneNode = () => {
    const copy = new Element(field.tagName, field.namespaceURI);
    copy.attributes = new Map(field.attributes);
    asSent(copy, value);
    return copy;
  };
}

async function startAgain(steps) {
  const copy = (node) => {
    if (!(node instanceof Element)) return new Text(node.nodeValue);
    const made = new Element(node.tagName, node.namespaceURI);
    made.attributes = new Map(node.attributes);
    if (node.tagName !== "select") asSent(made, node.value);
    made.defaultChecked = made.checked = node.checked;
    made.defaultSelected = made.selected = node.selected;
    for (const child of node.childNodes) made.appendChild(copy(child));
    return made;
  };
  const ready = copy(root);
  document.body.removeChild(root);
  document.body.appendChild(ready);
  root = ready;
  await import("../../runtime/early.js");
  let come;
  arrived = new Promise((done) => (come = done));
  const running = run(`${name}.wasm`, root);
  const tell = (type, target) => {
    for (const listener of windowListeners[type] ?? []) listener({ type, target, preventDefault() {} });
  };
  for (const step of steps) {
    if (step.type) {
      const field = root.querySelectorAll("input, textarea")[step.type[0]];
      field.value = step.type[1];
      field.focus();
    } else if (step.tick !== undefined) {
      const box = root.querySelectorAll("input")[step.tick];
      box.checked = !box.checked;
    } else if (step.click) {
      tell("click", root.querySelectorAll("button").find((button) => button.textContent === step.click));
    } else {
      tell("submit", root.querySelectorAll("form")[step.submit]);
    }
  }
  come();
  await running;
  await settle();
  console.log(`early focus ${document.activeElement?.tagName} in the page ${document.activeElement?.isConnected}`);
}

const [folder, name, stepsText, replayText] = process.argv.slice(2);
const notes = [];
let network = 0;
globalThis.fetch = async (url, options = {}) => {
  if (url.endsWith(".wasm")) {
    await arrived;
    const bytes = await readFile(path.join(folder, url));
    return { arrayBuffer: async () => bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.length) };
  }
  network++;
  const method = options.method ?? "GET";
  let status = 200;
  let body = JSON.stringify(notes);
  if (url === "/api/notes" && method === "POST") {
    const { text } = JSON.parse(options.body);
    if (text.trim() === "") {
      status = 422;
      body = "[]";
    } else {
      notes.push({ id: notes.length + 1, text });
      status = 201;
      body = JSON.stringify(notes.at(-1));
    }
  }
  const removed = url.match(/^\/api\/notes\/(\d+)$/);
  if (removed && method === "DELETE") {
    const at = notes.findIndex((note) => note.id === Number(removed[1]));
    if (at >= 0) notes.splice(at, 1);
    body = JSON.stringify(notes);
  }
  return { status, text: async () => body };
};
// Streaming compilation needs a real Response.
globalThis.Response = undefined;

const settle = (milliseconds = 20) => new Promise((done) => setTimeout(done, milliseconds));
const { run } = await import(pathToFileURL(path.join(folder, "destrier.js")).href);
let root = new Element("div");
root.setAttribute("id", "app");
document.body.appendChild(root);
if (replayText !== undefined) {
  const script = new Element("script");
  script.setAttribute("id", "destrier-replay");
  script.appendChild(new Text(replayText));
  root.appendChild(script);
}
await run(`${name}.wasm`, root);
await settle();
if (process.env.PAGE_EARLY) await startAgain(JSON.parse(process.env.PAGE_EARLY));

const all = (node, tag) =>
  node.childNodes.flatMap((child) => (child instanceof Element ? [...(child.tagName === tag ? [child] : []), ...all(child, tag)] : []));
const named = (node, field) =>
  ["input", "textarea", "select"].flatMap((tag) => all(node, tag)).find((each) => each.getAttribute("name") === field);
const shown = () => root.childNodes.map((child) => child.html).join("");
console.log(shown());
for (const step of JSON.parse(stepsText)) {
  if (step.click !== undefined) {
    for (const listener of windowListeners.pointerdown ?? []) listener({});
    const button = all(root, "button").find((each) => each.textContent === step.click);
    button.focus();
    button.dispatch("click");
  } else if (step.type !== undefined) {
    const [index, text] = step.type;
    const input = all(root, "input")[index];
    input.value = text;
    input.dispatch("input");
  } else if (step.fill !== undefined) {
    const [field, text] = step.fill;
    const found = named(root, field);
    if (found.tagName === "select") {
      const chosen = Array.isArray(text) ? text : [text];
      for (const option of all(found, "option")) {
        option.selected = chosen.includes(option.getAttribute("value") ?? option.textContent);
      }
      found.dispatch("change");
    } else {
      found.value = text;
      found.dispatch("input");
    }
  } else if (step.point !== undefined) {
    const [x, y] = step.point;
    const canvas = all(root, "canvas")[0];
    for (const listener of canvas.listeners.pointerdown ?? []) {
      listener({ target: canvas, clientX: x, clientY: y, button: 0, preventDefault() {} });
    }
  } else if (step.pointer !== undefined) {
    // `["down" | "move" | "up", x, y, id, kind]` over the first canvas.
    const [change, x, y, id = 1, kind = "mouse"] = step.pointer;
    const canvas = all(root, "canvas")[0];
    const button = change === "move" ? -1 : 0;
    for (const listener of canvas.listeners[`pointer${change}`] ?? []) {
      listener({ target: canvas, clientX: x, clientY: y, button, pointerId: id, pointerType: kind, preventDefault() {} });
    }
  } else if (step.drop !== undefined) {
    // Files ([name, text] each) dropped on the element with `on_drop`, the
    // first found, depth first.
    const files = step.drop.map(([name, text]) => ({
      name,
      arrayBuffer: async () => new TextEncoder().encode(text).buffer,
    }));
    const zones = (node) =>
      node.childNodes.flatMap((child) =>
        child instanceof Element ? [...(child.listeners.drop ? [child] : []), ...zones(child)] : [],
      );
    const zone = zones(root)[0];
    for (const listener of zone.listeners.drop) {
      listener({
        target: zone,
        dataTransfer: { types: ["Files"], files },
        preventDefault() {},
        stopPropagation() {},
      });
    }
  } else if (step.check !== undefined) {
    // A click on the input at that index: a checkbox flips, a radio button
    // is chosen.
    const input = all(root, "input")[step.check];
    input.checked = input.getAttribute("type") === "radio" ? true : !input.checked;
    input.dispatch("change");
  } else if (step.tick !== undefined) {
    const found = named(root, step.tick);
    found.checked = !found.checked;
    found.dispatch("change");
  } else if (step.submit !== undefined) {
    all(root, "form")[step.submit].dispatch("submit");
  } else if (step.head !== undefined) {
    // The title and the head's tags, instead of the page.
    const lang = document.documentElement.lang ? ` lang: ${document.documentElement.lang}` : "";
    console.log(`title: ${document.title} head: ${document.head.childNodes.map((child) => child.html).join("")}${lang}`);
    continue;
  } else if (step.link !== undefined) {
    const link = all(root, "a").find((each) => each.textContent === step.link);
    if (!link.click()) loaded = new URL(link.getAttribute("href"), location.href).href;
  } else if (step.key !== undefined) {
    // A key pressed where the focus is, bubbling up.
    const target = document.activeElement;
    const event = { target, key: step.key, preventDefault() {} };
    for (let node = target; node instanceof Element && target.isConnected; node = node.parentNode) {
      for (const listener of node.listeners.keydown ?? []) listener(event);
    }
  } else if (step.shortcut !== undefined) {
    // Control and a key (after "Shift+"), heard by the document.
    const shiftKey = step.shortcut.startsWith("Shift+");
    const key = step.shortcut.slice(shiftKey ? 6 : 0);
    const target = document.activeElement ?? document.body;
    const event = { target, key, shiftKey, ctrlKey: true, metaKey: false, altKey: false, repeat: false, preventDefault() {} };
    for (const listener of documentKeys) listener(event);
  } else if (step.grip !== undefined) {
    // A key pressed on the handle of the item at an index
    // (`reorderable_list`), heard by the document; then what is said and
    // what has the focus.
    const [index, key] = step.grip;
    const target = root.querySelectorAll(".ui-grip")[index];
    globalThis.requestAnimationFrame = (then) => setTimeout(then, 1);
    target.focus();
    for (const listener of documentKeys) listener({ target, key, preventDefault() {} });
    await settle(50);
    const said = document.body.childNodes.filter((child) => child.className === "ui-moved").map((child) => child.textContent);
    console.log(`said: ${said.at(-1) ?? "nothing"}; focus: ${document.activeElement.getAttribute("aria-label")}`);
    document.body.childNodes = document.body.childNodes.filter((child) => child.className !== "ui-moved");
  } else if (step.board !== undefined) {
    // Keys pressed from the button at an index of a grid with
    // `arrow_keys`, laid out in so many columns ("click": that button
    // clicked instead); then what has the focus, and how many keys were kept
    // from scrolling the page.
    const [columns, index, ...keys] = step.board;
    const buttons = root.querySelectorAll("button");
    buttons.forEach((button, place) => {
      button.getBoundingClientRect = () => ({
        left: (place % columns) * 100, top: Math.floor(place / columns) * 40, width: 100, height: 40,
      });
    });
    let kept = 0;
    buttons[index].focus();
    for (const key of keys) {
      if (key === "click") {
        document.activeElement.click();
        await settle(20);
        continue;
      }
      // (A browser takes the focus from what is gone.)
      if (!document.activeElement.isConnected) document.activeElement = document.body;
      for (const listener of documentKeys) {
        listener({ target: document.activeElement, key, preventDefault() { kept += 1; } });
      }
    }
    const active = document.activeElement;
    console.log(`focus: ${active === document.body ? "nothing" : active.textContent}; kept: ${kept}`);
    continue;
  } else if (step.theme !== undefined) {
    dark = step.theme === "dark";
    for (const listener of themeListeners) listener({});
    const clear = [...all(root, "canvas")[0].__drawing.frame.clear];
    console.log(`background: ${clear.map((part) => part.toFixed(2)).join(" ")}`);
    continue;
  } else if (step.wheel !== undefined) {
    const [clientX, clientY, deltaX, deltaY] = step.wheel;
    const canvas = all(root, "canvas")[0];
    let kept = false;
    for (const listener of canvas.listeners.wheel ?? []) {
      listener({ target: canvas, clientX, clientY, deltaX, deltaY, deltaMode: 0, preventDefault: () => (kept = true) });
    }
    console.log(`kept: ${kept}`);
  } else if (step.focus !== undefined) {
    // What has the focus, instead of the page: its id, else its class.
    const active = document.activeElement;
    const name = active && active.isConnected ? active.getAttribute("id") ?? active.getAttribute("class") : "nothing";
    console.log(`focus: ${name}`);
    continue;
  } else if (step.back !== undefined) {
    history.back();
  } else if (step.forward !== undefined) {
    history.forward();
  }
  await settle(step.wait ?? 20);
  // Until the page shows a text, however slow the machine is.
  for (let tries = 0; step.until !== undefined && !shown().includes(step.until) && tries < 1500; tries += 1) {
    await settle();
  }
  if (step.link !== undefined || step.back !== undefined || step.forward !== undefined || loaded !== null) {
    const here = entries[entry];
    console.log(loaded !== null ? `load ${loaded}` : `at ${here.pathname}${here.search}${here.hash}`);
    loaded = null;
  }
  console.log(shown());
}
const problems = document.body.childNodes.filter((child) => child !== root);
for (const problem of problems) console.log(`problem: ${problem.textContent}`);
console.log(`network: ${network}`);
for (const asked of phoneAsked) console.log(`phone: ${asked}`);
if (sounds.pieces > 0) console.log(`sound: ${sounds.peak.toFixed(2)} at most`);
if (workersMade.length > 0) console.log(`workers: ${workersMade.join(", ")}`);
// Sound's timer would keep the script going.
process.exit(0);
