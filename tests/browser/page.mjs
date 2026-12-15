// Runs a page built with `mur build --target web` in Node, with just enough
// of a DOM for runtime/murmur.js, then follows a script of steps given as
// JSON: `{"click": "button text"}`, `{"type": ["input index", "text"]}`,
// `{"submit": form index}`, `{"wait": milliseconds}`, `{"head": 1}` (prints
// the title and the tags added to the head instead). Prints the page's text
// (`#app`'s HTML) after the start and after each step.
//
//     node tests/browser/page.mjs <folder> <name> '<steps>' ['<replay>']
//
// A replay (JSON, as a rendered page holds it) goes into `#app` as the
// page's `script#murmur-replay`. Prints `network: <n>` at the end, the
// number of fetches the fake server answered.
//
// `fetch` answers from a fake notes server (examples/notes): `GET
// /api/notes` lists the notes, `POST` adds one, `DELETE /api/notes/<id>`
// removes one.

import { readFile } from "node:fs/promises";
import { pathToFileURL } from "node:url";
import path from "node:path";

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
  // Only `tag#id`.
  querySelector(selector) {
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
  addEventListener(name, listener) {
    (this.listeners[name] ??= []).push(listener);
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
    const properties = this.tagName === "input" ? ` value="${this.value}"${this.checked ? " checked" : ""}` : "";
    // Like XMLSerializer: an element in another namespace than its parent's
    // says which, so a test sees where the page made it.
    const parent = this.parentNode?.namespaceURI ?? HTML;
    const namespace = this.namespaceURI !== parent ? ` xmlns="${this.namespaceURI}"` : "";
    return `<${this.tagName}${namespace}${attributes}${properties}>${this.childNodes.map((child) => child.html).join("")}</${this.tagName}>`;
  }
}

globalThis.document = {
  createElement: (tag) => new Element(tag),
  createElementNS: (namespace, tag) => new Element(tag, namespace),
  createTextNode: (value) => new Text(value),
  body: null,
  head: null,
  title: "",
};
document.body = new Element("body");
document.head = new Element("head");
const storage = new Map();
globalThis.localStorage = {
  getItem: (key) => (storage.has(key) ? storage.get(key) : null),
  setItem: (key, value) => storage.set(key, String(value)),
  removeItem: (key) => storage.delete(key),
};

const [folder, name, stepsText, replayText] = process.argv.slice(2);
const notes = [];
let network = 0;
globalThis.fetch = async (url, options = {}) => {
  if (url.endsWith(".wasm")) {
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
const { run } = await import(pathToFileURL(path.join(folder, "murmur.js")).href);
const root = new Element("div");
root.setAttribute("id", "app");
document.body.appendChild(root);
if (replayText !== undefined) {
  const script = new Element("script");
  script.setAttribute("id", "murmur-replay");
  script.appendChild(new Text(replayText));
  root.appendChild(script);
}
await run(`${name}.wasm`, root);
await settle();

const all = (node, tag) =>
  node.childNodes.flatMap((child) => (child instanceof Element ? [...(child.tagName === tag ? [child] : []), ...all(child, tag)] : []));
const shown = () => root.childNodes.map((child) => child.html).join("");
console.log(shown());
for (const step of JSON.parse(stepsText)) {
  if (step.click !== undefined) {
    const button = all(root, "button").find((each) => each.textContent === step.click);
    button.dispatch("click");
  } else if (step.type !== undefined) {
    const [index, text] = step.type;
    const input = all(root, "input")[index];
    input.value = text;
    input.dispatch("input");
  } else if (step.submit !== undefined) {
    all(root, "form")[step.submit].dispatch("submit");
  } else if (step.head !== undefined) {
    // The title and the head's tags, instead of the page.
    console.log(`title: ${document.title} head: ${document.head.childNodes.map((child) => child.html).join("")}`);
    continue;
  }
  await settle(step.wait ?? 20);
  console.log(shown());
}
const problems = document.body.childNodes.filter((child) => child !== root);
for (const problem of problems) console.log(`problem: ${problem.textContent}`);
console.log(`network: ${network}`);
