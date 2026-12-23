// Runs a page's service worker with stand-ins for what the browser gives it:
// what it keeps, what it answers without a network, and what it shows.

import { readFileSync } from "node:fs";
import vm from "node:vm";

const [folder] = process.argv.slice(2);
const site = "https://example.org/app/";
const listeners = {};
const kept = new Map([["destrier files old https://example.org/app/", new Map()], ["other", new Map()]]);
let online = true;
let windows = [];
const shown = [];
const told = [];

const url = (request) => (typeof request === "string" ? request : request.url);
const cache = (entries) => ({
  addAll: async (requests) => {
    for (const request of requests) entries.set(url(request), new Response(`kept ${url(request)}`));
  },
  match: async (request) => entries.get(url(request))?.clone(),
  put: async (request, answer) => void entries.set(url(request), answer),
});
const self = {
  registration: {
    scope: site,
    showNotification: async (title, options) => void shown.push([title, options]),
  },
  navigator: {},
  skipWaiting() {},
  addEventListener: (name, listener) => void (listeners[name] = listener),
  clients: {
    claim: async () => {},
    matchAll: async () => windows,
    openWindow: async (address) => {
      told.push(`opened ${address}`);
      return page("hidden");
    },
  },
};
const page = (visibilityState) => ({
  url: `${site}list`,
  visibilityState,
  focus: async () => void told.push("focused"),
  postMessage: (message) => void told.push(message),
});
const world = {
  self,
  URL,
  Response,
  Set,
  Request: class {
    constructor(address) {
      this.url = address;
    }
  },
  caches: {
    open: async (name) => {
      if (!kept.has(name)) kept.set(name, new Map());
      return cache(kept.get(name));
    },
    keys: async () => [...kept.keys()],
    delete: async (name) => kept.delete(name),
  },
  fetch: async (request) => {
    if (!online) throw new TypeError("no network");
    return new Response(`page ${url(request)}`, { headers: { "content-type": "text/html" } });
  },
};
vm.runInNewContext(readFileSync(`${folder}/service-worker.js`, "utf8"), world);

async function happen(name, event) {
  let wait;
  let answer;
  listeners[name]?.({ ...event, waitUntil: (work) => (wait = work), respondWith: (work) => (answer = work) });
  await wait;
  return answer === undefined ? undefined : (await answer).text();
}
const get = (path, mode = "no-cors", method = "GET") =>
  happen("fetch", { request: { url: new URL(path, site).href, mode, method } });

await happen("install", {});
await happen("activate", {});
console.log([...kept.keys()].map((name) => name.replace(/files [0-9a-f]{16}/, "files VERSION")).join(", "));
console.log(await get("destrier.js"));
console.log(await get("api/list"), await get("list", "navigate", "POST"));
console.log(await get("list", "navigate"));
online = false;
console.log(await get("list", "navigate"));
const shell = await get("deep/er", "navigate");
console.log(shell === undefined ? shell : /import .*/.exec(shell)[0]);

const push = (text) => happen("push", { data: { text: () => text } });
await push('{"title":"Ann","body":"Hi","data":{},"sound":false,"group":"chat"}');
await push('{"title":"","body":"","data":{},"sound":true}');
windows = [page("hidden"), page("visible")];
await push('{"title":"Seen","body":"","data":{},"sound":true}');
console.log(JSON.stringify(shown));
await happen("notificationclick", { notification: { close() {}, data: "{}" } });
windows = [];
await happen("notificationclick", { notification: { close() {}, data: "{}" } });
console.log(JSON.stringify(told));
