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

// (The sound's own thread, an AudioWorklet, has neither.)
const encoder = typeof TextEncoder === "undefined" ? null : new TextEncoder();
const decoder =
  typeof TextDecoder === "undefined"
    ? { decode: (bytes) => String.fromCharCode(...bytes) }
    : new TextDecoder();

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

// Local storage: what `save`, `load` and `remove` do. Any use of it may
// throw: the site's 5 MB or so are full, or the person blocks storage.
// `saveLocal` gives why the value was not kept, "" when it was.
function saveLocal(key, value) {
  try {
    localStorage.setItem(key, value);
    return "";
  } catch (error) {
    console.error(`cannot save "${key}":`, error);
    const full = error?.name === "QuotaExceededError" || error?.name === "NS_ERROR_DOM_QUOTA_REACHED";
    return full ? "the browser's storage is full" : "the browser does not let this site keep data";
  }
}
function loadLocal(key) {
  try {
    return localStorage.getItem(key);
  } catch {
    return null;
  }
}
function removeLocal(key) {
  try {
    localStorage.removeItem(key);
  } catch {
    // Nothing was kept.
  }
}

// Whether the browser keeps the site's data for good, asking it to when
// `ask` (navigator.storage.persist), or only reading it (persisted).
// false where there is no Storage API (or it fails).
function storageKept(ask) {
  const storage = globalThis.navigator?.storage;
  const read = storage && (ask ? storage.persist : storage.persisted);
  return (read ? Promise.resolve().then(() => read.call(storage)) : Promise.resolve(false))
    .then((kept) => kept === true)
    .catch(() => false);
}

// Notifications asked with `notify_at`: shown with the Notifications API
// while the page is open, if the person allowed them (a closed page shows
// none). Whether they are allowed, asking when `ask`.
const noticeTimers = new Map();
function noticesAllowed(ask) {
  const Notice = globalThis.Notification;
  if (!Notice) return Promise.resolve(false);
  if (Notice.permission === "granted") return Promise.resolve(true);
  if (!ask || Notice.permission === "denied") return Promise.resolve(false);
  return Promise.resolve()
    .then(() => Notice.requestPermission())
    .then((answer) => answer === "granted")
    .catch(() => false);
}
function unnotice(id) {
  const timer = noticeTimers.get(id);
  if (timer !== undefined) clearTimeout(timer);
  noticeTimers.delete(id);
}
// `at` in milliseconds since 1970.
function notice(id, at, title, body) {
  unnotice(id);
  const Notice = globalThis.Notification;
  if (!Notice) return;
  const wait = Math.max(0, Math.min(at - Date.now(), 2147483647));
  noticeTimers.set(id, setTimeout(() => {
    noticeTimers.delete(id);
    if (Notice.permission !== "granted") return;
    try {
      new Notice(title, { body, tag: id });
    } catch {
      // Phones' browsers show them only through a service worker.
    }
  }, wait));
}

// `haptic`: a short vibration where the browser has them (Chrome on
// Android; not Safari), in milliseconds (or a pattern) by feeling.
const HAPTICS = {
  selection: 5,
  light: 10,
  medium: 20,
  heavy: 35,
  success: [15, 60, 15],
  warning: [30, 60, 30],
  failure: [40, 50, 40, 50, 40],
};
function haptic(feel) {
  try {
    globalThis.navigator?.vibrate?.(HAPTICS[feel] ?? 10);
  } catch {
    // Not allowed before the person touched the page.
  }
}

function bytesOf(base64) {
  const binary = atob(base64);
  const array = new Uint8Array(binary.length);
  for (let at = 0; at < binary.length; at++) array[at] = binary.charCodeAt(at);
  return array;
}

// The face of a font index.html names already (see src/head.rs), whose file
// the browser has or is loading.
function namedFont({ family, weight, italic }) {
  const plain = (text) => text.replace(/^(["'])(.*)\1$/, "$2");
  const number = (text) => ({ normal: "400", bold: "700" })[text] ?? text;
  for (const face of document.fonts) {
    const same = plain(face.family) === family && number(face.weight) === String(weight);
    if (same && face.style === (italic ? "italic" : "normal")) return face;
  }
  return null;
}

// A font of the app's own, from its file's bytes, unless the page has it.
function addFont(font) {
  if (typeof FontFace === "undefined" || !document.fonts) return;
  const ready = namedFont(font);
  if (ready) {
    ready.load().catch(() => addFace(font));
    return;
  }
  addFace(font);
}

function addFace({ family, source, weight, italic }) {
  const face = new FontFace(family, bytesOf(source), {
    weight: String(weight),
    style: italic ? "italic" : "normal",
  });
  document.fonts.add(face);
  face.load().catch((problem) => console.error(`the font ${family} cannot be used: ${problem.message}`));
}

// `share`: the browser's share sheet (navigator.share) with the text, the
// title and the files ({name, kind, bytes} in base64), the files left out
// when it cannot share them; without a share sheet, the text is copied.
// Resolves to what it did, as `shared_as` in library/device.dst reads it.
async function share(text, title, files) {
  const nav = globalThis.navigator;
  const made = (files ?? []).map(({ name, kind, bytes }) => new File([bytesOf(bytes)], name, { type: kind }));
  const data = {};
  if (text !== "") data.text = text;
  if (title !== "") data.title = title;
  if (made.length > 0 && nav?.canShare?.({ files: made })) data.files = made;
  const some = data.text !== undefined || data.files !== undefined;
  if (some && nav?.share && (!nav.canShare || nav.canShare(data))) {
    try {
      await nav.share(data);
    } catch (problem) {
      // (Closed without sharing: it did open.)
      if (problem?.name !== "AbortError") return "unavailable";
    }
    return made.length > 0 && !data.files ? "text" : "opened";
  }
  return text !== "" && (await copyText(text)) ? "copied" : "unavailable";
}

// `can_share_files`: whether the share sheet takes files.
function sharesFiles() {
  const nav = globalThis.navigator;
  if (!nav?.share || !nav.canShare || typeof File === "undefined") return false;
  return nav.canShare({ files: [new File(["text"], "text.txt", { type: "text/plain" })] });
}

// `copy_text`: whether the browser let the text on the clipboard.
async function copyText(text) {
  try {
    await globalThis.navigator.clipboard.writeText(text);
    return true;
  } catch {
    return false;
  }
}

// ----- Notifications from the server ------------------------------------------------------

// Where the page's files are, the service worker among them (`run` sets it).
let siteUrl = "";
// What the service worker told before the program heard it (`watchPush`):
// a notification clicked opens the page, and tells it at once.
const pushes = [];
let pushHeard = null;
globalThis.navigator?.serviceWorker?.addEventListener?.("message", ({ data }) => {
  if (data?.destrier !== "push") return;
  if (pushHeard) pushHeard(data);
  else pushes.push(data);
});

// Tells `tell` of each notification: whether it was clicked, and its JSON.
function watchPush(tell) {
  pushHeard = (data) => tell(`${data.opened ? 1 : 0}\nplain\n${data.text}`);
  for (const data of pushes.splice(0)) queueMicrotask(() => pushHeard(data));
}

// `ask_push`: the lines after a "push_token" event's number, "1\ntoken" or
// "0\nproblem\nmessage". The token holds what the server needs to send:
// the browser's keys and the address of its push service.
async function pushToken(key) {
  const no = (problem, message) => `0\n${problem}\n${message}`;
  const workers = globalThis.navigator?.serviceWorker;
  if (key === "") return no("unavailable", "a page asks with `web_key`, the server's public key");
  if (!workers || typeof PushManager === "undefined" || typeof Notification === "undefined") {
    return no("unavailable", "this browser has no push notifications here");
  }
  try {
    if ((await Notification.requestPermission()) !== "granted") {
      return no("denied", "the person does not allow notifications");
    }
    await workers.register(new URL("service-worker.js", siteUrl));
    const { pushManager } = await workers.ready;
    const options = { userVisibleOnly: true, applicationServerKey: fromBase64Url(key) };
    let subscribed;
    try {
      subscribed = await pushManager.subscribe(options);
    } catch (problem) {
      // Subscribed with another key before.
      const old = await pushManager.getSubscription();
      if (!old) throw problem;
      await old.unsubscribe();
      subscribed = await pushManager.subscribe(options);
    }
    const { endpoint, keys } = subscribed.toJSON();
    return `1\nweb:${keys.p256dh}:${keys.auth}:${endpoint}`;
  } catch (problem) {
    return no("failed", String(problem?.message ?? problem).replaceAll("\n", " "));
  }
}

function fromBase64Url(text) {
  const plain = atob(text.replaceAll("-", "+").replaceAll("_", "/").replaceAll("=", ""));
  return Uint8Array.from(plain, (letter) => letter.charCodeAt(0));
}

// `position`: the browser's geolocation, answered as the lines after a
// "position" event's number: "1\nlatitude\nlongitude\naccuracy\naltitude
// \nmilliseconds", or "0\nproblem\nmessage".
function locate(precise, answer) {
  const geolocation = globalThis.navigator?.geolocation;
  if (!geolocation) {
    queueMicrotask(() => answer("0\nunavailable\nthis browser cannot tell where it is"));
    return;
  }
  geolocation.getCurrentPosition(
    ({ coords, timestamp }) =>
      answer(`1\n${coords.latitude}\n${coords.longitude}\n${coords.accuracy}\n${coords.altitude ?? ""}\n${Math.round(timestamp)}`),
    (problem) => {
      // 1: denied, 2: unavailable, 3: timed out.
      const name = problem.code === 1 ? "denied" : problem.code === 2 ? "unavailable" : "failed";
      answer(`0\n${name}\n${problem.message || name}`);
    },
    { enableHighAccuracy: precise, timeout: 30000, maximumAge: 60000 },
  );
}

// `take_photo` and `pick_photo`: a file input for images (for the camera
// with `capture`), answered as the lines after a "photo" event's number:
// "1\nkind\nname\nbase64", "2" when given up, or "0\nproblem\nmessage".
function choosePhoto(camera, answer) {
  if (typeof document === "undefined" || !document.createElement) {
    queueMicrotask(() => answer("0\nunavailable\nno page to choose a photo in"));
    return;
  }
  const input = document.createElement("input");
  input.setAttribute("type", "file");
  input.setAttribute("accept", "image/*");
  if (camera) input.setAttribute("capture", "environment");
  input.setAttribute("style", "display:none");
  let done = false;
  const finish = (text) => {
    if (done) return;
    done = true;
    input.remove?.();
    answer(text);
  };
  input.addEventListener("cancel", () => finish("2"));
  input.addEventListener("change", () => {
    const file = input.files?.[0];
    if (!file) {
      finish("2");
      return;
    }
    file.arrayBuffer().then(
      (buffer) => {
        const name = (file.name || "photo").replace(/\n/g, " ");
        finish(`1\n${file.type || "application/octet-stream"}\n${name}\n${base64(new Uint8Array(buffer))}`);
      },
      (problem) => finish(`0\nfailed\n${problem.message || problem}`),
    );
  });
  document.body?.appendChild?.(input);
  input.click();
}

// `record` and `stop_recording`: the browser's microphone, answered as the
// lines after a "recorded" event's number: "1\nbase64" of a WAV file (one
// channel, 16 bits, 44,100 samples a second), or "0\nproblem\nmessage".
let recording = null;

async function recordSound(answer) {
  if (recording) {
    queueMicrotask(() => answer("0\nfailed\nthe microphone is recording already"));
    return;
  }
  const mine = { stop: null, stopped: false };
  recording = mine;
  const devices = globalThis.navigator?.mediaDevices;
  let stream;
  try {
    if (!devices?.getUserMedia || typeof MediaRecorder === "undefined") {
      await null;
      answer("0\nunavailable\nthis page cannot use a microphone (it needs HTTPS)");
      return;
    }
    stream = await devices.getUserMedia({ audio: true });
    const pieces = [];
    const recorder = new MediaRecorder(stream);
    const began = performance.now();
    recorder.addEventListener("dataavailable", ({ data }) => pieces.push(data));
    await new Promise((resolve, reject) => {
      recorder.addEventListener("stop", resolve);
      recorder.addEventListener("error", ({ error }) => reject(error));
      recorder.start();
      // (The person may also end it from the browser's own bar.)
      mine.stop = () => recorder.state !== "inactive" && recorder.stop();
      if (mine.stopped) mine.stop();
    });
    const bytes = await new Blob(pieces).arrayBuffer();
    let heard = null;
    try {
      heard = await new OfflineAudioContext(1, 1, 44100).decodeAudioData(bytes);
    } catch (problem) {
      // Stopped at once: a file without a sound, which no browser decodes.
      if (performance.now() - began > 500) throw problem;
    }
    answer(`1\n${base64(wavOf(heard))}`);
  } catch (problem) {
    const name =
      problem?.name === "NotAllowedError" ? "denied"
      : problem?.name === "NotFoundError" ? "unavailable"
      : "failed";
    answer(`0\n${name}\n${String(problem?.message || problem).replaceAll("\n", " ")}`);
  } finally {
    for (const track of stream?.getTracks() ?? []) track.stop();
    recording = null;
  }
}

function stopRecording() {
  if (!recording) return;
  recording.stopped = true;
  recording.stop?.();
}

// An AudioBuffer's channels, mixed into one, as a WAV file's bytes.
function wavOf(heard) {
  const frames = heard?.length ?? 0;
  const channels = Array.from({ length: heard?.numberOfChannels ?? 0 }, (_, at) => heard.getChannelData(at));
  const bytes = new Uint8Array(44 + frames * 2);
  const view = new DataView(bytes.buffer);
  const word = (at, text) => {
    for (let index = 0; index < 4; index++) bytes[at + index] = text.charCodeAt(index);
  };
  word(0, "RIFF");
  view.setUint32(4, 36 + frames * 2, true);
  word(8, "WAVE");
  word(12, "fmt ");
  view.setUint32(16, 16, true);
  view.setUint16(20, 1, true);
  view.setUint16(22, 1, true);
  view.setUint32(24, 44100, true);
  view.setUint32(28, 88200, true);
  view.setUint16(32, 2, true);
  view.setUint16(34, 16, true);
  word(36, "data");
  view.setUint32(40, frames * 2, true);
  for (let frame = 0; frame < frames; frame++) {
    let sum = 0;
    for (const channel of channels) sum += channel[frame];
    const sample = Math.max(-1, Math.min(1, sum / channels.length));
    view.setInt16(44 + frame * 2, Math.round(sample * 32767), true);
  }
  return bytes;
}

// Secrets (`save_secret`): in a page, kept in local storage beside what
// `save` keeps, under their own prefix (not encrypted: there is nothing in
// a page to hide them from its own scripts).
const SECRET = "destrier-secret:";

// The safe area of a page filling the screen, as the end of a "start" or
// "resize" event: how far in from the top, right, bottom and left a phone
// draws over it (with `viewport-fit=cover`), in CSS pixels.
function safeInsets() {
  if (!document.body?.appendChild || typeof getComputedStyle !== "function") return "";
  const probe = document.createElement("div");
  probe.style.cssText =
    "position:fixed;visibility:hidden;pointer-events:none;padding:env(safe-area-inset-top) " +
    "env(safe-area-inset-right) env(safe-area-inset-bottom) env(safe-area-inset-left)";
  document.body.appendChild(probe);
  const style = getComputedStyle(probe);
  const sides = [style.paddingTop, style.paddingRight, style.paddingBottom, style.paddingLeft];
  probe.remove();
  return sides.map((side) => `\n${parseFloat(side) || 0}`).join("");
}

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

// A key pressed in a widgets app that hears them (`App.on_key`): sent unless
// what has the focus uses it (a field, a slider, a list, a drawing with keys
// of its own), though shortcuts always are. The arrows would scroll the page.
function pressForApp(element, happened, send) {
  const shortcut = happened.ctrlKey || happened.metaKey;
  const target = happened.target;
  const uses =
    (["INPUT", "TEXTAREA", "SELECT"].includes(String(target.tagName).toUpperCase()) &&
      !["checkbox", "button", "submit"].includes(target.type)) ||
    Boolean(target.classList?.contains("ui-grip"));
  if (!shortcut && (uses || drawingForKeys(target) || boardOf(happened))) return;
  const key = graphicsKey(happened);
  if (!uses && !shortcut && ["Left", "Right", "Up", "Down"].includes(key)) happened.preventDefault();
  send(`event ${element.__destrier.keydown}\n${pressLines(happened)}`);
}

// Clicks the menu item that the keys are the shortcut of (`menu_item`'s):
// true when there is one. A text field keeps the keys that edit it, and an
// open dialog hides the items behind it.
function chooseShortcut(root, happened) {
  if (!(happened.ctrlKey || happened.metaKey) || happened.altKey || happened.repeat) return false;
  if (happened.defaultPrevented || typeof root.querySelectorAll !== "function") return false;
  const key = graphicsKey(happened);
  const editing = ["INPUT", "TEXTAREA"].includes(String(happened.target?.tagName).toUpperCase());
  if (editing && !happened.shiftKey && ["a", "c", "v", "x", "z", "y"].includes(key)) return false;
  const wanted = `${happened.shiftKey ? "Shift+" : ""}${key}`;
  const dialogs = root.querySelectorAll(".ui-backdrop");
  const inside = dialogs.length ? dialogs[dialogs.length - 1] : root;
  for (const item of inside.querySelectorAll("[data-shortcut]")) {
    if (item.getAttribute("data-shortcut") !== wanted) continue;
    happened.preventDefault();
    if (item.disabled) return true;
    item.click();
    return true;
  }
  return false;
}

// A key press as the programs read it (`key_press_of`).
function pressLines(happened) {
  const held = `${happened.shiftKey ? "s" : ""}${happened.ctrlKey ? "c" : ""}${happened.altKey ? "a" : ""}${happened.metaKey ? "m" : ""}`;
  return `${graphicsKey(happened)}\n${held}\n${happened.repeat ? 1 : 0}`;
}

// The bytes of a file in base64.
function base64(bytes) {
  let text = "";
  for (let at = 0; at < bytes.length; at += 0x8000) {
    text += String.fromCharCode.apply(null, bytes.subarray(at, at + 0x8000));
  }
  return btoa(text);
}

// Files as the program reads them (`picked_files`): a line each,
// "name<TAB>path<TAB>base64"; a page's files have no path.
async function filesText(files) {
  const lines = [];
  for (const file of files) {
    const bytes = new Uint8Array(await file.arrayBuffer());
    lines.push(`${file.name.replace(/[\t\n\r]/g, " ")}\t\t${base64(bytes)}`);
  }
  return lines.join("\n");
}

// The browser's file picker (`open_files`): the files chosen, as lines
// ("" when none, or when the picker was closed). Browsers open it only
// right after a click or a key.
function pickFiles(kinds, many) {
  return new Promise((done) => {
    if (typeof document.createElement !== "function") {
      done("");
      return;
    }
    const input = document.createElement("input");
    input.type = "file";
    if (kinds.length > 0) input.accept = kinds.map((kind) => `.${kind}`).join(",");
    input.multiple = many;
    let answered = false;
    const answer = (files) => {
      if (answered) return;
      answered = true;
      filesText(files).then(done);
    };
    input.addEventListener("change", () => answer(Array.from(input.files || [])));
    input.addEventListener("cancel", () => answer([]));
    input.click();
  });
}

// Saves `base64`'s bytes as a download named `name` (`save_file`); gives
// whether the browser took it.
function downloadFile(name, base64Bytes) {
  try {
    const text = atob(base64Bytes);
    const bytes = new Uint8Array(text.length);
    for (let index = 0; index < text.length; index++) bytes[index] = text.charCodeAt(index);
    const url = URL.createObjectURL(new Blob([bytes]));
    const link = document.createElement("a");
    link.href = url;
    link.download = name;
    link.click();
    setTimeout(() => URL.revokeObjectURL(url), 60000);
    return true;
  } catch {
    return false;
  }
}

// The files of a drop (not text or links dragged in).
function droppedFiles(happened) {
  const files = happened.dataTransfer ? Array.from(happened.dataTransfer.files || []) : [];
  return filesText(files);
}

// Files dragged over an element with `on_drop` may be dropped there, and
// give it the class `dragging` meanwhile.
function listenForDrops(element) {
  let inside = 0;
  const carriesFiles = (happened) =>
    happened.dataTransfer && Array.from(happened.dataTransfer.types || []).includes("Files");
  element.addEventListener("dragenter", (happened) => {
    if (!carriesFiles(happened) || element.__destrier.drop === undefined) return;
    happened.preventDefault();
    inside++;
    element.classList?.add("dragging");
  });
  element.addEventListener("dragover", (happened) => {
    if (!carriesFiles(happened) || element.__destrier.drop === undefined) return;
    happened.preventDefault();
    happened.dataTransfer.dropEffect = "copy";
  });
  element.addEventListener("dragleave", () => {
    inside = Math.max(0, inside - 1);
    if (inside === 0) element.classList?.remove("dragging");
  });
  element.addEventListener("drop", () => {
    inside = 0;
  });
}

// An address that would run a script in the page ("javascript:..."), which
// may come from a visitor, goes nowhere. (Browsers pass over spaces and
// control characters in a scheme. `safe_value` in browser.dst is the same.)
function safeValue(name, value) {
  const address = name === "href" || name === "src" || name === "action" ||
    name === "formaction" || name === "xlink:href";
  if (!address || typeof value !== "string") return value;
  const plain = value.slice(0, 200).replace(/[\u0000-\u0020]/g, "").toLowerCase();
  return plain.startsWith("javascript:") || plain.startsWith("vbscript:") ? "#" : value;
}

function setAttributes(element, old, attributes, send) {
  for (const name of Object.keys(old)) {
    if (name in attributes) continue;
    if (name.startsWith("on:")) {
      // Its listener stays, hearing nothing until the handler comes back.
      element.__destrier[name.slice(3)] = undefined;
    } else if (PROPERTIES.has(name)) {
      element[name] = typeof old[name] === "boolean" ? false : "";
    } else {
      element.removeAttribute(name);
    }
  }
  for (const [name, value] of Object.entries(attributes)) {
    if (name === "on:draw") {
      // A drawing (graphics `canvas`): drawn after the view is patched.
      element.__destrier.draw = value;
      drawings.add(element);
    } else if (name === "on:hear") {
      // What happens to a drawing: its pointers, keys and frames.
      if (!("hear" in element.__destrier)) listenToDrawing(element, send);
      element.__destrier.hear = value;
      listenToWheel(element, (attributes["data-hears"] ?? "").split(" ").includes("wheel"), send);
    } else if (name.startsWith("on:")) {
      const event = name.slice(3);
      if (!(event in element.__destrier)) {
        if (event === "drop") listenForDrops(element);
        element.addEventListener(event, (happened) => {
          const id = element.__destrier[event];
          if (id === undefined) return;
          if (event === "drop") {
            // Files dropped (`on_drop`): read, then sent as lines.
            happened.preventDefault();
            happened.stopPropagation();
            element.classList?.remove("dragging");
            droppedFiles(happened).then((lines) => send(`event ${id}\n${lines}`));
            return;
          }
          if (event === "submit") happened.preventDefault();
          const target = happened.target;
          // A dialog's backdrop hears clicks beside the dialog, not in it.
          if (event === "click" && element.classList?.contains("ui-backdrop") && target !== element) return;
          if (event === "keydown" && element.hasAttribute("data-key-presses")) {
            // (Keys while nothing has the focus come from the document.)
            pressForApp(element, happened, send);
            return;
          }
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
      // (An option without a value has its text for one, none yet: a value
      // of "" would seem set already.)
      const unset = name === "value" && element.localName === "option" && !(name in old);
      if (unset || element[name] !== value) element[name] = value;
    } else if (typeof value === "boolean") {
      if (value) element.setAttribute(name, "");
      else element.removeAttribute(name);
    } else if (old[name] !== value) {
      element.setAttribute(name, safeValue(name, value));
    }
  }
}

// ----- The screen, the pointer and the device's preferences ------------------------------
//
// `fullscreen`, `pointer_lock` and `preferences`: each promises its answer.
// Browsers allow the first two only right after a click or a key.

async function fillScreen(on) {
  try {
    if (on) await document.documentElement.requestFullscreen();
    else if (document.fullscreenElement) await document.exitFullscreen();
    return true;
  } catch {
    return false;
  }
}

// Locks the pointer to `element`. (Older browsers give no promise: an event
// tells whether it is.)
function lockPointer(element, on) {
  return new Promise((done) => {
    if (!on) {
      document.exitPointerLock?.();
      done(true);
      return;
    }
    if (!element || typeof element.requestPointerLock !== "function") {
      done(false);
      return;
    }
    const answer = (locked) => {
      document.removeEventListener("pointerlockchange", changed);
      document.removeEventListener("pointerlockerror", failed);
      done(locked);
    };
    const changed = () => answer(document.pointerLockElement === element);
    const failed = () => answer(false);
    document.addEventListener("pointerlockchange", changed);
    document.addEventListener("pointerlockerror", failed);
    try {
      element.requestPointerLock()?.catch?.(failed);
    } catch {
      failed();
    }
  });
}

const PREFERENCES = ["(pointer: coarse)", "(prefers-reduced-motion: reduce)"];

// "1" or "0" for each, a line each.
function preferencesText() {
  return PREFERENCES.map((query) =>
    typeof matchMedia === "function" && matchMedia(query).matches ? 1 : 0,
  ).join("\n");
}

// Tells of changes: those the person makes, and the program's own.
function watchScreen(tell) {
  if (typeof document.addEventListener === "function") {
    document.addEventListener("fullscreenchange", () =>
      tell(`fullscreen_changed\n${document.fullscreenElement ? 1 : 0}`),
    );
    document.addEventListener("pointerlockchange", () =>
      tell(`lock_changed\n${document.pointerLockElement ? 1 : 0}`),
    );
  }
  if (typeof matchMedia !== "function") return;
  for (const query of PREFERENCES) {
    matchMedia(query).addEventListener?.("change", () => tell(`preferences_changed\n${preferencesText()}`));
  }
}

// ----- What drawings hear --------------------------------------------------------------
//
// A graphics `canvas` is told of its pointers, its keys and its frames
// (`data-hears`: which of them it wants) with "hear" events: its handler,
// the drawing's number (the program keeps what the pointer does to each
// drawing), then the event's lines, as `runApp` sends them to an app.

let drawingsHeard = 0;

// Tells the drawing `element` of `lines`.
function tellDrawing(element, lines, send) {
  const heard = element.__destrier;
  if (heard.hear === undefined) return;
  if (heard.number === undefined) heard.number = ++drawingsHeard;
  if (element.__fitted) {
    // (The program does not know its size: told after the event's lines.)
    const told = lines.split("\n");
    while (told.length < 9) told.push("");
    lines = [...told, ...element.__fitted].join("\n");
  }
  send(`hear ${heard.hear} ${heard.number}\n${lines}`);
}

function hears(element, kind) {
  return (element.getAttribute("data-hears") || "").split(" ").includes(kind);
}

// A pointer event's lines: its kind, where it is (in `width` by `height`
// pixels of `box`), the button, which pointer it is, what it is, and how
// far it moved since it was last told (kept in `last`, by pointer).
function pointerLines(kind, happened, box, width, height, last) {
  const across = width / (box.width || 1);
  const down = height / (box.height || 1);
  const x = (happened.clientX - box.left) * across;
  const y = (happened.clientY - box.top) * down;
  const id = happened.pointerId ?? 1;
  let moved = [0, 0];
  if (typeof document !== "undefined" && document.pointerLockElement) {
    // Locked (`pointer_lock`): the pointer stays, only its movement counts.
    if (kind === "pointer_move") moved = [happened.movementX * across, happened.movementY * down];
  } else if (kind === "pointer_move" && last.has(id)) {
    const [from, to] = last.get(id);
    moved = [x - from, y - to];
  }
  if (kind === "pointer_up" && happened.pointerType === "touch") last.delete(id);
  else last.set(id, [x, y]);
  const what = happened.pointerType === "touch" || happened.pointerType === "pen" ? happened.pointerType : "mouse";
  const button = kind === "pointer_move" ? 0 : (happened.button ?? 0) + 1;
  return `${kind}\n${x}\n${y}\n${button}\n${id}\n${what}\n${moved[0]}\n${moved[1]}`;
}

function listenToDrawing(element, send) {
  const last = new Map();
  let holding = 0;
  const pointer = (kind) => (happened) => {
    const box = element.getBoundingClientRect();
    const [width, height] = sizeOf(element);
    const at = pointerLines(kind, happened, box, width || box.width, height || box.height, last);
    tellDrawing(element, at, send);
  };
  const down = pointer("pointer_down");
  const up = pointer("pointer_up");
  element.addEventListener("pointerdown", (happened) => {
    // A drag goes on outside the drawing until it is let go.
    if (happened.pointerId !== undefined && !document.pointerLockElement) {
      try {
        element.setPointerCapture?.(happened.pointerId);
      } catch {
        // The pointer is already gone.
      }
    }
    lastPressed = element;
    down(happened);
    // A long press (`on_hold`), if it is still there then.
    clearTimeout(holding);
    holding = setTimeout(() => tellDrawing(element, "held", send), 500);
  });
  const ended = (happened) => {
    clearTimeout(holding);
    up(happened);
  };
  element.addEventListener("pointerup", ended);
  element.addEventListener("pointercancel", ended);
  element.addEventListener("pointermove", pointer("pointer_move"));
  element.addEventListener("pointerleave", () => tellDrawing(element, "pointer_out", send));
}

// The wheel over a drawing that wants it (`on_wheel`), in its scene's own
// pixels: it then scrolls nothing around it. (Listened to only while wanted:
// a browser scrolls less smoothly over an element that may keep the wheel.)
function listenToWheel(element, wanted, send) {
  if (wanted === Boolean(element.__wheel)) return;
  if (!wanted) {
    element.removeEventListener("wheel", element.__wheel);
    element.__wheel = undefined;
    return;
  }
  element.__wheel = (happened) => {
    if (element.__destrier.hear === undefined) return;
    happened.preventDefault();
    const box = element.getBoundingClientRect();
    const [width, height] = sizeOf(element);
    const across = (width || box.width) / (box.width || 1);
    const down = (height || box.height) / (box.height || 1);
    const turned = happened.deltaMode === 1 ? 16 : happened.deltaMode === 2 ? box.height : 1;
    const x = (happened.clientX - box.left) * across;
    const y = (happened.clientY - box.top) * down;
    const [dx, dy] = [happened.deltaX * turned * across, happened.deltaY * turned * down];
    tellDrawing(element, `wheel\n${dx}\n${dy}\n${x}\n${y}`, send);
  };
  element.addEventListener("wheel", element.__wheel, { passive: false });
}

// The drawing last pressed (`pointer_lock` locks the pointer to it).
let lastPressed = null;

// Keys go to the drawing with the focus, or, when nothing has it, to the
// first drawing that wants them; a key goes up where it went down, and all
// go up when the drawing or the window loses the focus.
// (`drawingForKeys`: the drawing that hears a key pressed at `target`.)
function drawingForKeys(target) {
  const focused = target && target.getAttribute ? target : null;
  if (focused && focused.__destrier && focused.__destrier.hear !== undefined) {
    return hears(focused, "keys") ? focused : null;
  }
  if (target !== document.body && target !== document.documentElement) return null;
  for (const element of drawings) if (element.isConnected && hears(element, "keys")) return element;
  return null;
}

function listenForDrawingKeys(root, send) {
  const held = new Map();
  document.addEventListener("keydown", (happened) => {
    const element = drawingForKeys(happened.target);
    if (!element || (element !== happened.target && boardOf(happened))) return;
    const key = graphicsKey(happened);
    // Those would scroll the page.
    if (["Left", "Right", "Up", "Down", "Space"].includes(key)) happened.preventDefault();
    if (happened.repeat) return;
    held.set(key, element);
    tellDrawing(element, `key_down\n${key}`, send);
  });
  const letGo = (key) => {
    const element = held.get(key);
    if (!element) return;
    held.delete(key);
    tellDrawing(element, `key_up\n${key}`, send);
  };
  document.addEventListener("keyup", (happened) => letGo(graphicsKey(happened)));
  const letAllGo = () => {
    for (const key of [...held.keys()]) letGo(key);
  };
  document.addEventListener("focusin", letAllGo);
  document.addEventListener("focusout", letAllGo);
  window.addEventListener("blur", letAllGo);
}

// The frames of the drawings that want them (`on_frame`): each display
// frame while they are in sight and the page is shown (the browser stops
// the frames of a hidden page), with the seconds since the last one.
let framing = false;

function frameDrawings(send) {
  if (framing || typeof requestAnimationFrame !== "function") return;
  const wanting = () => [...drawings].filter((element) => element.isConnected && hears(element, "frame"));
  if (wanting().length === 0) return;
  framing = true;
  const frame = (now) => {
    const elements = wanting();
    if (elements.length === 0) {
      framing = false;
      return;
    }
    requestAnimationFrame(frame);
    for (const element of elements) {
      const state = element.__destrier;
      const box = element.getBoundingClientRect();
      const seen = box.width > 0 && box.height > 0 && box.bottom > 0 && box.right > 0 &&
        box.top < (window.innerHeight ?? Infinity) && box.left < (window.innerWidth ?? Infinity);
      if (!seen) {
        // Its next frame's seconds start when it is seen again.
        state.framed = undefined;
        continue;
      }
      // (A page hidden meanwhile had no frames: at most a tenth of a second.)
      const seconds = state.framed === undefined ? 0 : Math.min(0.1, (now - state.framed) / 1000);
      state.framed = now;
      if (seconds > 0) tellDrawing(element, `frame\n${seconds}`, send);
    }
  };
  requestAnimationFrame(frame);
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
// The program reads a URL with only `%`, `/`, `?`, `#`, `&`, `=`, `+`, `"`,
// spaces and control characters encoded (library/browser.dst, `url_decode`), so the script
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
    .replace(/"/g, "%22")
    // A line break as it is would end the URL in the message, and what
    // follows would be read as the page's origin.
    .replace(/[\x00-\x1f\x7f]/g, (control) => `%${control.charCodeAt(0).toString(16).toUpperCase().padStart(2, "0")}`);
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

// Whether a route's path (`/blog/{slug}`) matches a URL's path. A last
// `{name...}` takes the rest of the path, one part or more.
function fits(route, pathname) {
  let wanted = route.split("/").filter((piece) => piece !== "");
  let given = pathname.split("/").filter((piece) => piece !== "");
  const last = wanted[wanted.length - 1];
  if (last !== undefined && last.startsWith("{") && last.endsWith("...}")) {
    if (given.length < wanted.length) return false;
    given = given.slice(0, wanted.length - 1);
    wanted = wanted.slice(0, -1);
  }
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

// Widget menus (`details.ui-menu`): choosing an item or clicking anywhere
// else closes them, as Escape does.
function closeMenus(root) {
  const close = (keep) => {
    for (const menu of root.querySelectorAll?.("details.ui-menu[open]") ?? []) {
      if (menu !== keep) menu.removeAttribute("open");
    }
  };
  document.addEventListener("click", (happened) => {
    const target = happened.target;
    const menu = target && target.closest ? target.closest("details.ui-menu") : null;
    const item = target && target.closest ? target.closest(".ui-menu-items button") : null;
    close(item ? null : menu);
  });
  document.addEventListener("keydown", (happened) => {
    if (happened.key === "Escape") close(null);
  });
}

// The lists whose items can be moved (`reorderable_list`): an item follows
// the pointer that drags its handle (`.ui-grip`), the others making room, and
// the list scrolls when it is held near an edge; the arrow keys, Home and End
// move the item whose handle has the focus. The handle hears `move`, with the
// new place for value.
function moveLists(root) {
  let held = null;
  const gripOf = (target) => {
    const grip = target?.closest?.(".ui-grip");
    return grip && !grip.disabled && root.contains(grip) && grip.__destrier?.move !== undefined ? grip : null;
  };
  const rowOf = (grip) => grip.closest(".ui-moving");
  const rowsOf = (grip) => Array.from(rowOf(grip)?.parentElement?.children ?? []);
  // What a screen reader says once an item moved by keys is in its place.
  const say = (words) => {
    let status = document.querySelector("body > .ui-moved");
    if (!status) {
      status = document.createElement("div");
      status.className = "ui-moved";
      status.setAttribute("role", "status");
      status.style.cssText =
        "position:absolute;width:1px;height:1px;overflow:hidden;clip-path:inset(50%);white-space:nowrap";
      document.body.appendChild(status);
    }
    status.textContent = words;
  };
  const move = (grip, to, told) => {
    const list = rowOf(grip).parentElement;
    grip.value = String(to);
    grip.dispatchEvent(new Event("move"));
    grip.removeAttribute("value");
    // (The view may be patched a little later.)
    requestAnimationFrame(() => {
      const now = list.children[to]?.querySelector(".ui-grip");
      if (!now) return;
      if (document.activeElement !== now) now.focus({ preventScroll: !told });
      if (told) say(now.getAttribute("aria-label") ?? "");
    });
  };
  // What scrolls the list: the nearest area that can, or the page.
  const scrollerOf = (element) => {
    for (let at = element.parentElement; at && at !== document.body; at = at.parentElement) {
      if (at.scrollHeight > at.clientHeight && /auto|scroll/.test(getComputedStyle(at).overflowY)) return at;
    }
    return document.scrollingElement ?? document.documentElement;
  };
  const show = () => {
    const { rows, areas, index, scroller } = held;
    held.by = held.y - held.from + scroller.scrollTop - held.scrolled;
    const own = areas[index];
    held.to = areas.filter((area, at) => {
      if (at === index) return false;
      const middle = (area.top + area.bottom) / 2;
      return middle < (at < index ? own.top : own.bottom) + held.by;
    }).length;
    const next = areas[index + 1];
    const before = areas[index - 1];
    const room = next ? next.top - own.top : before ? own.bottom - before.bottom : 0;
    rows.forEach((row, at) => {
      let shift = 0;
      if (at === index) shift = held.by;
      else if (at > index && at <= held.to) shift = -room;
      else if (at < index && at >= held.to) shift = room;
      row.style.transform = shift ? `translateY(${shift / held.scale}px)` : "";
    });
  };
  // Lets go of the item: put where it is, or back in its place.
  const letGo = (placed) => {
    const { grip, rows, index, to } = held;
    held = null;
    for (const row of rows) row.style.transform = "";
    rows[index].classList.remove("ui-lifted");
    if (placed && to !== index && grip.isConnected) move(grip, to, false);
  };
  // (A view shown meanwhile may have other rows.)
  const stillThere = () => {
    const rows = rowsOf(held.grip);
    if (rows.length === held.rows.length && rows.every((row, at) => row === held.rows[at])) return true;
    letGo(false);
    return false;
  };
  const scroll = () => {
    if (!held || !stillThere()) return;
    const { scroller } = held;
    const page = scroller === document.scrollingElement || scroller === document.documentElement;
    const area = page ? { top: 0, bottom: window.innerHeight } : scroller.getBoundingClientRect();
    const up = Math.max(area.top, 0) + 48 - held.y;
    const down = held.y - (Math.min(area.bottom, window.innerHeight) - 48);
    // (An item taken near an edge waits to be moved.)
    if (held.dragged && (up > 0 || down > 0)) {
      const most = scroller.scrollHeight - scroller.clientHeight;
      const by = up > 0 ? -Math.min(up / 4, 16) : Math.min(down / 4, 16);
      const to = Math.min(Math.max(scroller.scrollTop + by, 0), most);
      if (to !== scroller.scrollTop) scroller.scrollTo({ top: to, behavior: "instant" });
    }
    if (held.dragged) show();
    requestAnimationFrame(scroll);
  };
  document.addEventListener("pointerdown", (happened) => {
    const grip = gripOf(happened.target);
    if (!grip || held || happened.button !== 0) return;
    const rows = rowsOf(grip);
    const row = rowOf(grip);
    const index = rows.indexOf(row);
    if (index < 0) return;
    const areas = rows.map((each) => each.getBoundingClientRect());
    const scroller = scrollerOf(row);
    grip.setPointerCapture?.(happened.pointerId);
    held = {
      grip, rows, areas, index, scroller, to: index, by: 0, dragged: false,
      pointer: happened.pointerId, from: happened.clientY, y: happened.clientY,
      scrolled: scroller.scrollTop, scale: areas[index].height / row.offsetHeight || 1,
    };
    row.classList.add("ui-lifted");
    requestAnimationFrame(scroll);
  });
  document.addEventListener("pointermove", (happened) => {
    if (!held || happened.pointerId !== held.pointer || !stillThere()) return;
    held.y = happened.clientY;
    held.dragged = held.dragged || Math.abs(held.y - held.from) > 3;
    if (held.dragged) show();
  });
  document.addEventListener("pointerup", (happened) => {
    if (held && happened.pointerId === held.pointer && stillThere()) letGo(true);
  });
  document.addEventListener("pointercancel", (happened) => {
    if (held && happened.pointerId === held.pointer) letGo(false);
  });
  document.addEventListener("keydown", (happened) => {
    if (held && happened.key === "Escape") {
      letGo(false);
      return;
    }
    const grip = gripOf(happened.target);
    if (!grip || held || happened.ctrlKey || happened.metaKey || happened.altKey) return;
    const rows = rowsOf(grip);
    const index = rows.indexOf(rowOf(grip));
    const to = {
      ArrowUp: index - 1, ArrowLeft: index - 1, ArrowDown: index + 1, ArrowRight: index + 1,
      Home: 0, End: rows.length - 1,
    }[happened.key];
    if (to === undefined) return;
    happened.preventDefault();
    if (to !== index && to >= 0 && to < rows.length) move(grip, to, true);
  });
}

// What has the focus in a grid whose widgets the arrow keys go through
// (`grid(arrow_keys = true)`), when `happened` is one of its keys that the
// widget has no use for itself.
// The widget that had the focus last in such a grid, and where it was in it:
// turned off (a cell just played) or gone, it no longer has the focus, and
// the arrows go on from its place, until something else takes the focus or
// the pointer is pressed elsewhere.
let lastOnBoard = null;

function rememberOnBoard(root, element) {
  const board = root.contains(element) ? element.closest?.("[data-arrows]") : null;
  if (!board || board === element) {
    lastOnBoard = null;
    return;
  }
  const at = element.getBoundingClientRect();
  const from = board.getBoundingClientRect();
  lastOnBoard = {
    element, board, left: at.left - from.left, top: at.top - from.top, width: at.width, height: at.height,
  };
}

// Where the arrows go on from in `board`, for a key pressed at `target`.
function placeOnBoard(board, target) {
  if (board.contains(target)) return target.getBoundingClientRect();
  if (board.contains(lastOnBoard.element)) return lastOnBoard.element.getBoundingClientRect();
  const from = board.getBoundingClientRect();
  const { left, top, width, height } = lastOnBoard;
  return { left: from.left + left, top: from.top + top, width, height };
}

function boardOf(happened) {
  if (happened.ctrlKey || happened.metaKey || happened.altKey || happened.shiftKey) return null;
  if (!["ArrowLeft", "ArrowRight", "ArrowUp", "ArrowDown", "Home", "End"].includes(happened.key)) return null;
  const target = happened.target;
  if (target === document.body || target === document.documentElement) {
    const left = lastOnBoard?.board;
    return left?.isConnected && left.hasAttribute("data-arrows") ? left : null;
  }
  const board = target?.closest?.("[data-arrows]");
  if (!board || board === target) return null;
  const tag = String(target.tagName).toUpperCase();
  const uses =
    ["TEXTAREA", "SELECT", "VIDEO", "AUDIO"].includes(tag) ||
    (tag === "INPUT" && !["checkbox", "button", "submit"].includes(target.type)) ||
    target.classList?.contains("ui-grip") ||
    drawingForKeys(target);
  return uses ? null : board;
}

// Moves the focus in a grid to the nearest widget in an arrow's direction,
// first of those level with the one that has it, or to the first or last
// (next_on_board of library/ui.dst is the same for windows).
function moveOnBoards(root) {
  document.addEventListener("focusin", (happened) => rememberOnBoard(root, happened.target));
  document.addEventListener("pointerdown", (happened) => {
    if (lastOnBoard && !lastOnBoard.element.contains(happened.target)) lastOnBoard = null;
  });
  document.addEventListener("keydown", (happened) => {
    const board = boardOf(happened);
    if (!board || !root.contains(board)) return;
    happened.preventDefault();
    const from = happened.target;
    // (Those of a grid inside it with keys of its own are not its own.)
    const others = tabStops(board).filter((each) => each.closest("[data-arrows]") === board);
    if (happened.key === "Home" || happened.key === "End") {
      others[happened.key === "Home" ? 0 : others.length - 1]?.focus();
      return;
    }
    const [across, down] = {
      ArrowLeft: [-1, 0], ArrowRight: [1, 0], ArrowUp: [0, -1], ArrowDown: [0, 1],
    }[happened.key];
    const here = placeOnBoard(board, from);
    let best = null;
    for (const each of others) {
      if (each === from) continue;
      const box = each.getBoundingClientRect();
      const x = box.left + box.width / 2 - here.left - here.width / 2;
      const y = box.top + box.height / 2 - here.top - here.height / 2;
      const ahead = x * across + y * down;
      if (ahead <= 0.5) continue;
      const aside = Math.abs(x * down + y * across);
      const level = aside < (across === 0 ? box.width + here.width : box.height + here.height) / 2 - 0.5;
      const distance = ahead * ahead + aside * aside;
      if (!best || (level && !best.level) || (level === best.level && distance < best.distance)) {
        best = { each, level, distance };
      }
    }
    best?.each.focus();
  });
}

// A widget dialog (`.ui-backdrop > [role=dialog]`, the last one when
// several are open) takes the keyboard's focus when it is shown, so that
// Escape reaches it and Tab stays in it; what had the focus gets it back
// when the dialog goes. A field with `autofocus` in the dialog keeps it.
function openDialog(root) {
  const found = root.querySelectorAll?.(".ui-backdrop > [role=dialog]") ?? [];
  return found.length > 0 ? found[found.length - 1] : null;
}

function focusDialog(root) {
  if (typeof document === "undefined" || typeof root.querySelectorAll !== "function") return;
  const dialog = openDialog(root);
  const active = document.activeElement;
  if (dialog) {
    if (active && dialog.contains(active)) return;
    if (root.__destrierOpener === undefined) root.__destrierOpener = active ?? null;
    if (typeof dialog.focus === "function") dialog.focus({ preventScroll: true });
    return;
  }
  const opener = root.__destrierOpener;
  if (opener === undefined) return;
  delete root.__destrierOpener;
  const lost =
    !active || active === document.body || active === document.documentElement || active.isConnected === false;
  if (opener && lost && opener.isConnected && typeof opener.focus === "function") {
    opener.focus({ preventScroll: true });
  }
}

// What Tab reaches in a dialog, in order.
function tabStops(dialog) {
  const reached =
    "a[href],button:not([disabled]),input:not([disabled]):not([type=hidden]),select:not([disabled])," +
    "textarea:not([disabled]),summary,audio[controls],video[controls],[tabindex]:not([tabindex^='-'])";
  return Array.from(dialog.querySelectorAll(reached)).filter(
    (each) => each.getClientRects === undefined || each.getClientRects().length > 0,
  );
}

function keepTabInDialogs(root) {
  document.addEventListener("keydown", (happened) => {
    if (happened.key !== "Tab") return;
    const dialog = openDialog(root);
    if (!dialog) return;
    const stops = tabStops(dialog);
    const active = document.activeElement;
    const inside = active && dialog.contains(active);
    const first = stops[0] ?? dialog;
    const last = stops[stops.length - 1] ?? dialog;
    let next = null;
    if (!inside || stops.length === 0) next = happened.shiftKey ? last : first;
    else if (happened.shiftKey && (active === first || active === dialog)) next = last;
    else if (!happened.shiftKey && active === last) next = first;
    if (!next) return;
    happened.preventDefault();
    next.focus();
  });
}

// Link clicks inside the page: those to the page's own URLs change the page
// without loading it, as `go` does.
// An app with a canvas (`data-canvas`: its width and height in art
// pixels, whole scales only, growing): its root scaled by the largest
// whole number that fits the window (or any scale), in its middle; grown
// to fill the window at that scale.
function fitCanvas(root) {
  const element = root.firstElementChild;
  if (!element || typeof element.getAttribute !== "function") return;
  const setting = element.getAttribute("data-canvas");
  if (!setting) return;
  const [width, height, whole, grow] = setting.split(" ").map(Number);
  const view = (root.ownerDocument && root.ownerDocument.defaultView) || globalThis;
  const across = view.innerWidth || width;
  const down = view.innerHeight || height;
  let scale = Math.min(across / width, down / height);
  if (whole && scale >= 1) scale = Math.floor(scale);
  const shownWidth = grow ? Math.max(width, Math.floor(across / scale)) : width;
  const shownHeight = grow ? Math.max(height, Math.floor(down / scale)) : height;
  const left = Math.floor((across - shownWidth * scale) / 2);
  const top = Math.floor((down - shownHeight * scale) / 2);
  element.style.width = `${shownWidth}px`;
  element.style.height = `${shownHeight}px`;
  element.style.transform = `translate(${left}px, ${top}px) scale(${scale})`;
  if (!root.__destrierFitting && typeof view.addEventListener === "function") {
    root.__destrierFitting = true;
    view.addEventListener("resize", () => fitCanvas(root));
  }
}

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

// ----- Websockets (`open_socket`) ------------------------------------------------------

// The sockets open, by the URL the program named them with. Each tells the
// program what happens with `tell`: "opened" and the protocol, "text" and
// the text, "bytes" and base64, or "closed", the code and the reason.
const sockets = new Map();

// A path (`/chat`) reaches the page's own server; http(s) URLs mean ws(s).
function socketAddress(url) {
  const resolved = new URL(url, location.href);
  if (resolved.protocol === "http:") resolved.protocol = "ws:";
  if (resolved.protocol === "https:") resolved.protocol = "wss:";
  return resolved.href;
}

function bytesBase64(bytes) {
  let binary = "";
  for (let at = 0; at < bytes.length; at += 0x8000) {
    binary += String.fromCharCode(...bytes.subarray(at, at + 0x8000));
  }
  return btoa(binary);
}

function socketOpen(url, protocols, tell) {
  // Opened again: the old socket closes without a word.
  const old = sockets.get(url);
  if (old) {
    old.quiet = true;
    sockets.delete(url);
    try {
      old.socket.close();
    } catch {}
  }
  const entry = { socket: null, waiting: [], quiet: false, failed: "", ended: false };
  try {
    entry.socket = new WebSocket(socketAddress(url), protocols);
  } catch (error) {
    queueMicrotask(() => tell(`closed\n1006\n${error.message || error}`));
    return;
  }
  const socket = entry.socket;
  socket.binaryType = "arraybuffer";
  sockets.set(url, entry);
  socket.addEventListener("open", () => {
    if (entry.quiet) return;
    tell(`opened\n${socket.protocol}`);
    // What was sent meanwhile goes out now.
    for (const text of entry.waiting) socket.send(text);
    entry.waiting = [];
  });
  socket.addEventListener("message", (event) => {
    if (entry.quiet) return;
    if (typeof event.data === "string") tell(`text\n${event.data}`);
    else tell(`bytes\n${bytesBase64(new Uint8Array(event.data))}`);
  });
  // The end, told once.
  const finish = (code, reason) => {
    if (sockets.get(url) === entry) sockets.delete(url);
    if (entry.quiet || entry.ended) return;
    entry.ended = true;
    tell(`closed\n${code}\n${reason}`);
  };
  // Browsers say no more about a failure. A close event follows (some
  // runtimes give none when the socket never opened).
  socket.addEventListener("error", () => {
    entry.failed = "the connection failed";
    setTimeout(() => finish(1006, entry.failed), 1000);
  });
  socket.addEventListener("close", (event) => {
    const reason = event.reason || (event.code === 1006 ? entry.failed || "the connection was lost" : "");
    finish(event.code, reason);
  });
}

function socketSend(url, text) {
  const entry = sockets.get(url);
  if (!entry) return;
  if (entry.socket.readyState === WebSocket.CONNECTING) entry.waiting.push(text);
  else if (entry.socket.readyState === WebSocket.OPEN) entry.socket.send(text);
}

function socketClose(url, code, reason) {
  const entry = sockets.get(url);
  if (!entry) return;
  entry.waiting = [];
  try {
    entry.socket.close(code, reason);
  } catch {
    // Browsers take only 1000 and 3000 to 4999, and 123 bytes of reason.
    entry.socket.close();
  }
}

// ----- Commands ----------------------------------------------------------------------

function perform(command, send, replay, program) {
  switch (command.do) {
    case "work":
      workBeside(program, command.id, command.apart, () => send(`worked ${command.id}`));
      break;
    case "socket_open":
      socketOpen(command.url, command.protocols, (text) => send(`socket ${command.id}\n${text}`));
      break;
    case "socket_send":
      socketSend(command.url, command.text);
      break;
    case "socket_close":
      socketClose(command.url, command.code, command.reason);
      break;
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
    case "upload": {
      // `fetch` tells nothing of a body on its way: this does.
      const form = new FormData();
      const chosen = document.getElementById(command.input);
      if (chosen && chosen.files && chosen.files.length > 0) form.append(command.field, chosen.files[0]);
      const request = new XMLHttpRequest();
      request.open("POST", command.url);
      for (const [name, value] of Object.entries(command.headers)) request.setRequestHeader(name, value);
      let told = -1;
      request.upload.onprogress = ({ loaded, total }) => {
        const percent = total > 0 ? Math.floor((loaded / total) * 100) : 0;
        if (percent === told) return;
        told = percent;
        send(`uploading ${command.id}\n${percent}`);
      };
      request.onload = () => send(`fetched ${command.id}\n${request.status}\n${request.responseText}`);
      request.onerror = () => send(`fetched ${command.id}\n0\nthe file could not be sent`);
      request.send(form);
      break;
    }
    case "focus":
      // (After the elements added take their own `autofocus`.)
      setTimeout(() => {
        const found = document.getElementById(command.element);
        // The id of a part that opens and closes stands for its button.
        (found?.querySelector?.(":scope > button[aria-expanded]:first-child") ?? found)?.focus();
      }, 0);
      break;
    case "after":
      setTimeout(() => send(`timer ${command.id}`), command.milliseconds);
      break;
    case "save": {
      const problem = saveLocal(command.key, command.value);
      queueMicrotask(() => send(`saved ${command.id}\n${problem === "" ? 1 : `0\n${problem}`}`));
      break;
    }
    case "load": {
      const value = loadLocal(command.key);
      queueMicrotask(() =>
        send(value === null ? `loaded ${command.id}\n0` : `loaded ${command.id}\n1\n${value}`),
      );
      break;
    }
    case "remove":
      removeLocal(command.key);
      break;
    case "fullscreen":
      fillScreen(command.on).then((done) => send(`fullscreen ${command.id}\n${done ? 1 : 0}`));
      break;
    case "pointer_lock": {
      const element = lastPressed && lastPressed.isConnected ? lastPressed : [...drawings][0];
      lockPointer(element, command.on).then((done) => send(`pointer_lock ${command.id}\n${done ? 1 : 0}`));
      break;
    }
    case "preferences":
      queueMicrotask(() => send(`preferences ${command.id}\n${preferencesText()}`));
      break;
    case "persist":
    case "persisted":
      storageKept(command.do === "persist").then((kept) =>
        send(`persisted ${command.id}\n${kept ? 1 : 0}`),
      );
      break;
    case "open_files":
      pickFiles(command.kinds, command.many).then((lines) => send(`opened_files ${command.id}\n${lines}`));
      break;
    case "save_file": {
      const saved = downloadFile(command.name, command.bytes);
      queueMicrotask(() => send(`saved_file ${command.id}\n${saved ? 1 : 0}`));
      break;
    }
    case "notify":
      notice(command.key, command.at, command.title, command.body);
      break;
    case "unnotify":
      unnotice(command.key);
      break;
    case "notifications":
    case "ask_notifications":
      noticesAllowed(command.do === "ask_notifications").then((allowed) =>
        send(`notifications ${command.id}\n${allowed ? 1 : 0}`),
      );
      break;
    case "haptic":
      haptic(command.feel);
      break;
    case "font":
      addFont(command);
      break;
    case "share":
      share(command.text, command.title, command.files).then((what) => send(`shared ${command.id}\n${what}`));
      break;
    case "share_files":
      queueMicrotask(() => send(`share_files ${command.id}\n${sharesFiles() ? 1 : 0}`));
      break;
    case "copy_text":
      copyText(command.text).then((copied) => send(`copied ${command.id}\n${copied ? 1 : 0}`));
      break;
    case "save_secret":
      saveLocal(SECRET + command.key, command.value);
      break;
    case "load_secret": {
      const value = loadLocal(SECRET + command.key);
      queueMicrotask(() =>
        send(value === null ? `loaded ${command.id}\n0` : `loaded ${command.id}\n1\n${value}`),
      );
      break;
    }
    case "remove_secret":
      removeLocal(SECRET + command.key);
      break;
    case "position":
      locate(command.precise, (text) => send(`position ${command.id}\n${text}`));
      break;
    case "photo":
      choosePhoto(command.camera, (text) => send(`photo ${command.id}\n${text}`));
      break;
    case "record":
      recordSound((text) => send(`recorded ${command.id}\n${text}`));
      break;
    case "quit":
      // Only a window the browser lets a page close.
      globalThis.close?.();
      break;
    case "stop_recording":
      stopRecording();
      break;
    case "ask_push":
      pushToken(command.key).then((text) => send(`push_token ${command.id}\n${text}`));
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
// what the GPU draws in its memory: vertices of 20 floats (the position in
// clip space, the color, the place in the image atlas, the normal, the place
// in the world), quads of 16 floats (a flat parallelogram each: a letter, an
// image, a round shape), segments of 20 numbers (first vertex, count, how it
// is drawn, whether a 3D scene starts there, view, whether it keeps to a
// box, the box in clip space, the first vertex and the count of what casts
// shadows, whether there are shadows, then, for copies of a shape or quads,
// how many, the first one, whether they cast shadows and where the shape
// is), a block of 192 floats of lights for each view, and the layers of the
// atlas of images, whose changed rows are copied to the GPU. The 3D shapes
// drawn frame after frame are kept on the GPU too: a frame has 28 floats for
// each copy of one, and only new shapes are copied there. They are drawn
// here with WebGPU, as wgpu-native draws them on the desktop, with the same
// shaders.

const GRAPHICS_SHADER = `
// (A letter's edge is measured after a test on what a whole triangle shares:
// the four pixels measured together always took the same way.)
diagnostic(off, derivative_uniformity);
struct Light { position: vec4f, color: vec4f }
struct View {
    eye: vec4f, ambient: vec4f, lights: array<Light, 8>,
    ground: vec4f, fog: vec4f, shade: vec4f, shadow: mat4x4f, cones: array<vec4f, 8>,
    camera: mat4x4f,
}
@group(0) @binding(0) var<uniform> scene: View;
@group(0) @binding(1) var atlas: texture_2d_array<f32>;
@group(0) @binding(2) var atlas_sampler: sampler;
@group(0) @binding(3) var shadow_map: texture_depth_2d;
@group(0) @binding(4) var shadow_sampler: sampler_comparison;
@group(0) @binding(5) var<storage, read> joints: array<vec4f>;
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
// The corner of a quad: left top, right top, left bottom, and the other half.
fn quad_corner(index: u32) -> vec2f {
    return vec2f(f32(index == 1u || index > 3u), f32(index == 2u || index == 3u || index == 5u));
}
@vertex fn quad_vertex(@builtin(vertex_index) index: u32, @location(0) sides: vec4f,
        @location(1) rest: vec4f, @location(2) color: vec4f,
        @location(3) about: vec4f) -> Out {
    let corner = quad_corner(index);
    var out: Out;
    out.position = vec4f(sides.xy + sides.zw * corner.x + rest.xy * corner.y, 0.0, 1.0);
    out.color = color;
    if (rest.z == 5.0) {
        out.surface = vec4f((corner * 2.0 - 1.0) * (about.xy + about.w), rest.z, 1.0);
        out.normal = vec4f(about.xyz, rest.w);
    } else {
        out.surface = vec4f(mix(about.xy, about.zw, corner), rest.z, 1.0);
    }
    return out;
}
struct Copy {
    @location(3) across: vec4f, @location(4) up: vec4f, @location(5) toward: vec4f,
    @location(6) stretch: vec4f, @location(7) color: vec4f, @location(8) image: vec4f,
    @location(9) light: vec4f,
}
fn copied(at: vec4f, normal: vec3f, place: vec2f, copy: Copy) -> Out {
    let near = vec3f(dot(copy.across, at), dot(copy.up, at), dot(copy.toward, at));
    var out: Out;
    out.position = scene.camera * vec4f(near, 1.0);
    out.color = copy.color;
    out.surface = vec4f(copy.image.xy + place * copy.image.zw, copy.stretch.w, copy.light.x);
    out.normal = vec4f(dot(copy.across.xyz, normal), dot(copy.up.xyz, normal),
        dot(copy.toward.xyz, normal), copy.light.y);
    out.world = vec4f(near + scene.eye.xyz, copy.light.z);
    return out;
}
@vertex fn copy_vertex(@location(0) corner: vec3f, @location(1) normal: vec3f,
        @location(2) place: vec2f, copy: Copy) -> Out {
    return copied(vec4f(corner * copy.stretch.xyz, 1.0), normal, place, copy);
}
// Where the joints a corner follows take it: three rows of a matrix.
fn joined(first: f32, follows: vec4f, shares: vec4f) -> array<vec4f, 3> {
    var rows: array<vec4f, 3>;
    for (var each = 0; each < 4; each++) {
        let at = u32(first + follows[each]) * 3u;
        for (var row = 0u; row < 3u; row++) {
            rows[row] += joints[at + row] * shares[each];
        }
    }
    return rows;
}
@vertex fn skin_vertex(@location(0) corner: vec3f, @location(1) normal: vec3f,
        @location(2) place: vec2f, copy: Copy, @location(10) follows: vec4f,
        @location(11) shares: vec4f) -> Out {
    let rows = joined(copy.light.w, follows, shares);
    let at = vec4f(corner, 1.0);
    let turned = vec3f(dot(cross(rows[1].xyz, rows[2].xyz), normal),
        dot(cross(rows[2].xyz, rows[0].xyz), normal),
        dot(cross(rows[0].xyz, rows[1].xyz), normal));
    return copied(vec4f(dot(rows[0], at), dot(rows[1], at), dot(rows[2], at), 1.0),
        turned / max(length(turned), 1e-12), place, copy);
}
// How much of the main light reaches a point: the shadow map around it,
// nine times smoothed.
fn main_light(world: vec3f, normal: vec3f) -> f32 {
    if (scene.shade.y < 0.5) {
        return 1.0;
    }
    let at = scene.shadow * vec4f(world + normal * scene.shade.z, 1.0);
    let edge = max(abs(at.x), abs(at.y));
    if (edge > 1.0 || at.z < 0.0 || at.z > 1.0) {
        return 1.0;
    }
    let place = vec2f(at.x * 0.5 + 0.5, 0.5 - at.y * 0.5);
    var sum = 0.0;
    for (var x = -1; x <= 1; x++) {
        for (var y = -1; y <= 1; y++) {
            let near = place + vec2f(f32(x), f32(y)) * scene.shade.w * 1.5;
            sum += textureSampleCompareLevel(shadow_map, shadow_sampler, near, at.z);
        }
    }
    return mix(sum / 9.0, 1.0, smoothstep(0.9, 1.0, edge));
}
fn around_light(way: vec3f) -> vec3f {
    return mix(scene.ground.rgb, scene.ambient.rgb, clamp(way.y * 0.5 + 0.5, 0.0, 1.0));
}
// The color of a pixel before any light. What it changes by to the next
// pixels is told, as it cannot be asked for in a branch.
fn painted(in: Out, across: vec2f, down: vec2f) -> vec4f {
    let layer = i32(floor((in.surface.z + 0.5) / 16.0));
    let textured = in.surface.z - f32(layer) * 16.0;
    if (textured < 0.5) {
        return in.color;
    }
    let place = in.surface.xy;
    if (textured > 4.5 && textured < 5.5) {
        // Round: how far the pixel is from the edge, in pixels, below 0
        // inside.
        let pixel = max(sqrt(abs(across.x * down.y - across.y * down.x)), 1e-12);
        var far: f32;
        if (in.normal.z < 0.0) {
            let share = place / in.normal.xy;
            let near = length(share);
            far = near * (near - 1.0) / max(length(share / in.normal.xy), 1e-12);
        } else {
            let out = abs(place) - in.normal.xy + in.normal.z;
            far = length(max(out, vec2f(0.0))) + min(max(out.x, out.y), 0.0) - in.normal.z;
        }
        let ring = in.normal.w * 0.5;
        var covered = clamp(0.5 + (ring - far) / pixel, 0.0, 1.0);
        if (ring > 0.0) {
            covered -= clamp(0.5 - (ring + far) / pixel, 0.0, 1.0);
        }
        return vec4f(in.color.rgb, in.color.a * covered);
    }
    if (textured > 2.5 && textured < 4.5) {
        // Each pixel of the image a block.
        let texel = clamp(vec2i(floor(place * 2048.0)), vec2i(0), vec2i(2047));
        let blocky = textureLoad(atlas, texel, layer, 0);
        if (textured > 3.5 && blocky.a < 0.5) {
            discard;
        }
        return in.color * blocky;
    }
    let sampled = textureSampleLevel(atlas, atlas_sampler, place, layer, 0.0);
    if (textured > 1.5 && textured < 2.5) {
        // A letter: its atlas tells how far its edge is.
        let edge = max(fwidth(sampled.a), 0.0001) * 0.75;
        let coverage = smoothstep(0.5 - edge, 0.5 + edge, sampled.a);
        if (coverage < 0.004) {
            discard;
        }
        return vec4f(in.color.rgb, in.color.a * coverage);
    }
    return in.color * sampled;
}
// In 2D, that is all.
@fragment fn flat_fragment(in: Out) -> @location(0) vec4f {
    let across = dpdx(in.surface.xy);
    let down = dpdy(in.surface.xy);
    return painted(in, across, down);
}
@fragment fn fragment_main(in: Out, @builtin(front_facing) front: bool) -> @location(0) vec4f {
    let across = dpdx(in.world.xyz);
    let down = dpdy(in.world.xyz);
    let across_image = dpdx(in.surface.xy);
    let down_image = dpdy(in.surface.xy);
    var base = painted(in, across_image, down_image);
    let layer = i32(floor((in.surface.z + 0.5) / 16.0));
    let textured = in.surface.z - f32(layer) * 16.0;
    let bumped = textured > 9.5;
    let glow = in.surface.w > 3.5;
    let kind = in.surface.w - select(0.0, 4.0, glow);
    if (kind < 0.5 || kind > 1.5) {
        let physical = kind > 1.5;
        let filmic = scene.ground.w > 0.0;
        if (filmic) {
            base = vec4f(pow(base.rgb, vec3f(2.2)), base.a);
        }
        var normal = normalize(in.normal.xyz);
        if (!front) {
            normal = -normal;
        }
        if (bumped) {
            // Which way the image goes along the surface, from how both
            // change between pixels.
            let below = in.surface.xy + vec2f(0.0, textured - 10.0);
            let slope = textureSampleLevel(atlas, atlas_sampler, below, layer, 0.0).xyz * 2.0 - 1.0;
            let one = cross(down, normal);
            let other = cross(normal, across);
            let way = sign(dot(across, one));
            let along = (one * across_image.x + other * down_image.x) * way;
            let up = (one * across_image.y + other * down_image.y) * -way;
            normal = normalize(along * slope.x / max(length(along), 1e-12) +
                up * slope.y / max(length(up), 1e-12) + normal * max(slope.z, 0.01));
        }
        let to_eye = normalize(scene.eye.xyz - in.world.xyz);
        let metalness = in.normal.w;
        let roughness = clamp(in.world.w, 0.05, 1.0);
        let mirror = mix(vec3f(0.04), base.rgb, metalness);
        var lit = around_light(normal) * base.rgb;
        if (physical) {
            let facing = pow(1.0 - max(dot(normal, to_eye), 0.0), 5.0);
            let sheen = mirror + (max(vec3f(1.0 - roughness), mirror) - mirror) * facing;
            lit = lit * (1.0 - metalness) + around_light(reflect(-to_eye, normal)) * sheen;
        }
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
                if (light.position.w > 1.5) {
                    let cone = scene.cones[index];
                    let full = max(light.position.w - 3.0, cone.w + 0.0001);
                    strength *= smoothstep(cone.w, full, dot(-toward, cone.xyz));
                }
            }
            if (index == 0u) {
                strength *= main_light(in.world.xyz, normal);
            }
            let diffuse = max(dot(normal, toward), 0.0);
            if (physical) {
                if (diffuse > 0.0) {
                    let half_way = normalize(toward + to_eye);
                    let a = roughness * roughness;
                    let nh = max(dot(normal, half_way), 0.0);
                    let nv = max(dot(normal, to_eye), 0.0001);
                    let vh = max(dot(to_eye, half_way), 0.0);
                    let spread = nh * nh * (a * a - 1.0) + 1.0;
                    let k = (roughness + 1.0) * (roughness + 1.0) / 8.0;
                    let hidden = 4.0 * (diffuse * (1.0 - k) + k) * (nv * (1.0 - k) + k);
                    let shine = mirror + (vec3f(1.0) - mirror) * pow(1.0 - vh, 5.0);
                    let given = (vec3f(1.0) - shine) * (1.0 - metalness) * base.rgb +
                        shine * (a * a / (spread * spread * hidden));
                    lit += given * diffuse * light.color.rgb * strength;
                }
                continue;
            }
            var shine = 0.0;
            if (diffuse > 0.0) {
                let half_way = normalize(toward + to_eye);
                shine = pow(max(dot(normal, half_way), 0.0), in.world.w) * in.normal.w;
            }
            lit += (base.rgb * diffuse + vec3f(shine)) * light.color.rgb * strength;
        }
        if (filmic) {
            let x = lit * scene.ground.w;
            let toned = x * (2.51 * x + 0.03) / (x * (2.43 * x + 0.59) + 0.14);
            lit = pow(clamp(toned, vec3f(0.0), vec3f(1.0)), vec3f(1.0 / 2.2));
        }
        base = vec4f(lit, base.a);
    }
    if (scene.fog.w > 0.0) {
        let distance = length(scene.eye.xyz - in.world.xyz);
        let share = clamp((distance - scene.shade.x) / max(scene.fog.w - scene.shade.x, 0.0001), 0.0, 1.0);
        if (glow) {
            base.a *= 1.0 - share;
        } else {
            base = vec4f(mix(base.rgb, scene.fog.rgb, share), base.a);
        }
    }
    return base;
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

// The atlas of images is 2048 pixels on each side; each view's lights are a
// block of 192 floats (768 bytes), of which the shaders read the first 148.
const GRAPHICS_ATLAS = 2048;
const GRAPHICS_VIEW_FLOATS = 192;
const GRAPHICS_VIEW_READ = 148;
const GRAPHICS_SEGMENT = 20;
// Bytes for each quad, each corner of a shape, each corner of one that
// follows joints, and each copy of a shape (GRAPHICS_QUAD_FLOATS,
// GRAPHICS_CORNER_FLOATS, GRAPHICS_SKIN_FLOATS and GRAPHICS_COPY_FLOATS in
// graphics.c).
const GRAPHICS_QUAD = 64;
const GRAPHICS_CORNER = 32;
const GRAPHICS_SKIN = 64;
const GRAPHICS_COPY = 112;
// Where a segment's vertices come from, by its last number (0 the frame's
// own, 1 its quads, 2 a shape kept, 3 a shape of the frame alone, 4 a part of
// a model that follows joints): the vertex shader, then the shape's store.
const GRAPHICS_DRAWS = ["vertices", "quads", "copies", "copies", "skins"];
const GRAPHICS_STORES = [null, null, "shapes", "loose", "skins"];
// The shadow map is this many texels on each side (GRAPHICS_SHADOW_MAP in
// graphics.c).
const GRAPHICS_SHADOW_MAP = 2048;

// Where the main light of a scene does not reach: the depth of what casts
// shadows, seen from it.
const GRAPHICS_SHADOW_SHADER = `
struct Light { position: vec4f, color: vec4f }
struct View {
    eye: vec4f, ambient: vec4f, lights: array<Light, 8>,
    ground: vec4f, fog: vec4f, shade: vec4f, shadow: mat4x4f, cones: array<vec4f, 8>,
    camera: mat4x4f,
}
@group(0) @binding(0) var<uniform> scene: View;
@group(0) @binding(5) var<storage, read> joints: array<vec4f>;
@vertex fn shadow_vertex(@location(4) world: vec4f) -> @builtin(position) vec4f {
    return scene.shadow * vec4f(world.xyz, 1.0);
}
@vertex fn copy_shadow_vertex(@location(0) corner: vec3f, @location(3) across: vec4f,
        @location(4) up: vec4f, @location(5) toward: vec4f,
        @location(6) stretch: vec4f) -> @builtin(position) vec4f {
    let at = vec4f(corner * stretch.xyz, 1.0);
    let near = vec3f(dot(across, at), dot(up, at), dot(toward, at));
    return scene.shadow * vec4f(near + scene.eye.xyz, 1.0);
}
@vertex fn skin_shadow_vertex(@location(0) corner: vec3f, @location(3) across: vec4f,
        @location(4) up: vec4f, @location(5) toward: vec4f, @location(9) light: vec4f,
        @location(10) follows: vec4f,
        @location(11) shares: vec4f) -> @builtin(position) vec4f {
    var at = vec4f(0.0, 0.0, 0.0, 1.0);
    for (var each = 0; each < 4; each++) {
        let joint = u32(light.w + follows[each]) * 3u;
        for (var row = 0u; row < 3u; row++) {
            at[row] += dot(joints[joint + row], vec4f(corner, 1.0)) * shares[each];
        }
    }
    let near = vec3f(dot(across, at), dot(up, at), dot(toward, at));
    return scene.shadow * vec4f(near + scene.eye.xyz, 1.0);
}
`;

// How a segment of `kind` is drawn (GRAPHICS_FLAT and the others in
// graphics.c): 0 is flat, then solids, see-through ones and glowing ones,
// each from one side then from both.
function graphicsKind(kind) {
  return {
    depth: kind !== 0,
    writes: kind === 1 || kind === 2,
    glows: kind >= 5,
    culls: kind === 1 || kind === 3 || kind === 5,
  };
}

// The segments of a frame, for a target of `width` by `height` pixels: each
// box in its pixels from the top left, none when nothing of it is there.
function* graphicsSegments({ segments, segmentCount }, width, height) {
  const boxes = new Float32Array(segments.buffer, segments.byteOffset, segments.length);
  for (let index = 0; index < segmentCount; index++) {
    const at = index * GRAPHICS_SEGMENT;
    const box = [0, 0, width, height];
    if (segments[at + 5]) {
      const across = (place) => Math.round(((boxes[at + place] + 1) / 2) * width);
      const down = (place) => Math.round(((1 - boxes[at + place]) / 2) * height);
      box[0] = across(6);
      box[1] = down(9);
      box[2] = across(8) - box[0];
      box[3] = down(7) - box[1];
    }
    yield {
      first: segments[at],
      count: box[2] > 0 && box[3] > 0 ? segments[at + 1] : 0,
      kind: segments[at + 2],
      starts: index === 0 || segments[at + 3] !== 0,
      view: segments[at + 4],
      box,
      shadowFirst: segments[at + 10],
      shadowCount: segments[at + 11],
      shadows: segments[at + 12] !== 0,
      copies: segments[at + 13],
      copyFirst: segments[at + 14],
      casts: segments[at + 15] !== 0,
      // (2: out of view, only its shadow may show.)
      seen: segments[at + 15] !== 2,
      draw: GRAPHICS_DRAWS[segments[at + 16]],
      store: GRAPHICS_STORES[segments[at + 16]],
    };
  }
}

// The segments of the scene that `parts[index]` starts whose copies of shapes
// cast shadows.
function castingCopies(parts, index) {
  const found = [];
  for (let at = index; at < parts.length && (at === index || !parts[at].starts); at++) {
    if (parts[at].casts) found.push(parts[at]);
  }
  return found;
}

// Where the passes of a frame begin: at its first segment that draws, and at
// each 3D scene, whose depth starts empty. (A frame that starts with a scene
// has no pass before it.)
function passStarts(parts) {
  const found = [];
  const scenes = parts.some((part, index) => index > 0 && part.starts);
  parts.forEach((part, index) => {
    if (index > 0 ? part.starts || (found.length === 0 && part.count > 0) : part.shadows || part.count > 0 || !scenes) {
      found.push(index);
    }
  });
  return found;
}

// What of a store of shapes (`{ generation, corners, indices, live }`, the
// counts of floats and of indices) a drawer must copy to its GPU, `known`
// (`{ generation, corners: { count, room }, indices }`) being what it has:
// none (null), for each what comes after what it has, in a new buffer of
// `room` numbers when it is too small, or `lost` when they are gone from the
// program's memory (a frame kept for long): the frame must be made again.
function missingShapes(store, known) {
  const same = known.generation === store.generation;
  if (same && known.corners.count >= store.corners && known.indices.count >= store.indices) return null;
  const now = store.live();
  if (now.generation !== store.generation) return { lost: true };
  const missing = {};
  for (const part of ["corners", "indices"]) {
    const has = known[part];
    const { length } = now[part];
    const grows = has.room < length;
    while (has.room < length) has.room = Math.max(has.room * 2, 16384);
    const first = same && !grows ? has.count : 0;
    has.count = length;
    missing[part] = { first, grows, room: has.room, data: now[part].subarray(first) };
  }
  known.generation = store.generation;
  return missing;
}

function noShapes() {
  return { generation: -1, corners: { count: 0, room: 0 }, indices: { count: 0, room: 0 } };
}

// Shows an app's canvas of fixed size (pixel art, `App.canvas`) in the
// viewport, each of its pixels a block: one triangle over the viewport. The
// same as in graphics.c.
const GRAPHICS_BLIT_SHADER = `
@group(0) @binding(0) var art: texture_2d<f32>;
struct Out { @builtin(position) position: vec4f, @location(0) place: vec2f }
@vertex fn blit_vertex(@builtin(vertex_index) index: u32) -> Out {
    let corner = vec2f(f32((index << 1u) & 2u), f32(index & 2u));
    var out: Out;
    out.position = vec4f(corner.x * 2.0 - 1.0, 1.0 - corner.y * 2.0, 0.0, 1.0);
    out.place = corner;
    return out;
}
@fragment fn blit_fragment(in: Out) -> @location(0) vec4f {
    let size = vec2f(textureDimensions(art));
    let texel = clamp(floor(in.place * size), vec2f(0.0), size - 1.0);
    return vec4f(textureLoad(art, vec2i(texel), 0).rgb, 1.0);
}
`;

// Draws with WebGPU, as wgpu-native draws on the desktop, with the same
// shader; null when the browser has no WebGPU or it finds no GPU. With
// `art` (`{ width, height, border }`, an app's canvas of fixed size), each
// frame is drawn on a texture of that size without smoothing, then shown
// scaled where the frame's `place` says, the rest filled with the border.
async function webGpuDrawer(canvas, art = null) {
  if (typeof navigator === "undefined" || !navigator.gpu) return null;
  let device;
  try {
    const adapter = await navigator.gpu.requestAdapter();
    if (!adapter) return null;
    device = await adapter.requestDevice();
  } catch {
    return null;
  }
  const context = canvas.getContext("webgpu");
  const format = navigator.gpu.getPreferredCanvasFormat();
  const module = device.createShaderModule({ code: GRAPHICS_SHADER });
  const bindings = device.createBindGroupLayout({
    entries: [
      {
        binding: 0,
        visibility: GPUShaderStage.VERTEX | GPUShaderStage.FRAGMENT,
        buffer: { type: "uniform", hasDynamicOffset: true, minBindingSize: GRAPHICS_VIEW_READ * 4 },
      },
      {
        binding: 1,
        visibility: GPUShaderStage.FRAGMENT,
        texture: { sampleType: "float", viewDimension: "2d-array" },
      },
      { binding: 2, visibility: GPUShaderStage.FRAGMENT, sampler: { type: "filtering" } },
      { binding: 3, visibility: GPUShaderStage.FRAGMENT, texture: { sampleType: "depth" } },
      { binding: 4, visibility: GPUShaderStage.FRAGMENT, sampler: { type: "comparison" } },
      { binding: 5, visibility: GPUShaderStage.VERTEX, buffer: { type: "read-only-storage" } },
    ],
  });
  const layout = device.createPipelineLayout({ bindGroupLayouts: [bindings] });
  // The atlas, made with as many layers as the first frame's has, and again
  // when it has more.
  let atlas = null;
  let atlasLayers = 0;
  const upload = ({ layer, top, rows, pixels }) => {
    if (layer >= atlasLayers) return;
    device.queue.writeTexture(
      { texture: atlas, origin: [0, top, layer] },
      pixels,
      { bytesPerRow: GRAPHICS_ATLAS * 4, rowsPerImage: rows },
      [GRAPHICS_ATLAS, rows, 1],
    );
  };
  const growAtlas = (layers) => {
    atlas?.destroy();
    atlasLayers = layers;
    atlas = device.createTexture({
      size: [GRAPHICS_ATLAS, GRAPHICS_ATLAS, layers],
      format: "rgba8unorm",
      usage: GPUTextureUsage.TEXTURE_BINDING | GPUTextureUsage.COPY_DST,
    });
  };
  const sampler = device.createSampler({ magFilter: "linear", minFilter: "linear" });
  const shadowSampler = device.createSampler({ magFilter: "linear", minFilter: "linear", compare: "less-equal" });
  const shadowMap = (side) =>
    device.createTexture({
      size: [side, side],
      format: "depth32float",
      usage: GPUTextureUsage.RENDER_ATTACHMENT | GPUTextureUsage.TEXTURE_BINDING,
    });
  // How the vertex shaders read what they draw: vertices, quads, and copies
  // of shapes (the corners, then the joints they follow, then a row per
  // copy).
  const vectors = (count, first, stepMode, arrayStride) => ({
    arrayStride,
    stepMode,
    attributes: Array.from({ length: count }, (_, index) => ({
      shaderLocation: first + index,
      offset: index * 16,
      format: "float32x4",
    })),
  });
  const corners = [
    { shaderLocation: 0, offset: 0, format: "float32x3" },
    { shaderLocation: 1, offset: 12, format: "float32x3" },
    { shaderLocation: 2, offset: 24, format: "float32x2" },
  ];
  const follows = [
    { shaderLocation: 10, offset: 32, format: "float32x4" },
    { shaderLocation: 11, offset: 48, format: "float32x4" },
  ];
  const rows = vectors(7, 3, "instance", GRAPHICS_COPY);
  const draws = {
    vertices: { entryPoint: "vertex_main", shadow: "shadow_vertex", buffers: [vectors(5, 0, "vertex", 80)] },
    quads: { entryPoint: "quad_vertex", buffers: [vectors(4, 0, "instance", GRAPHICS_QUAD)] },
    copies: {
      entryPoint: "copy_vertex",
      shadow: "copy_shadow_vertex",
      buffers: [{ arrayStride: GRAPHICS_CORNER, attributes: corners }, rows],
    },
    skins: {
      entryPoint: "skin_vertex",
      shadow: "skin_shadow_vertex",
      buffers: [{ arrayStride: GRAPHICS_SKIN, attributes: [...corners, ...follows] }, rows],
    },
  };
  // The shadow map (its real size, and what draws it, once a scene has
  // shadows), and the number of what it holds.
  let shadows = { map: shadowMap(1), pipelines: null, held: 0 };
  const startShadows = () => {
    const shadowModule = device.createShaderModule({ code: GRAPHICS_SHADOW_SHADER });
    const shadowBindings = device.createBindGroupLayout({
      entries: [
        {
          binding: 0,
          visibility: GPUShaderStage.VERTEX,
          buffer: { type: "uniform", hasDynamicOffset: true, minBindingSize: GRAPHICS_VIEW_READ * 4 },
        },
        { binding: 5, visibility: GPUShaderStage.VERTEX, buffer: { type: "read-only-storage" } },
      ],
    });
    shadows.map.destroy();
    const casting = ({ shadow, buffers }) =>
      device.createRenderPipeline({
        layout: device.createPipelineLayout({ bindGroupLayouts: [shadowBindings] }),
        vertex: { module: shadowModule, entryPoint: shadow, buffers },
        primitive: { topology: "triangle-list", cullMode: "none", frontFace: "ccw" },
        depthStencil: { format: "depth32float", depthWriteEnabled: true, depthCompare: "less" },
      });
    shadows = {
      map: shadowMap(GRAPHICS_SHADOW_MAP),
      bindings: shadowBindings,
      pipelines: {
        vertices: casting(draws.vertices),
        copies: casting(draws.copies),
        skins: casting(draws.skins),
      },
      held: 0,
    };
  };
  const pipeline = (kind, draw, samples) => {
    const { depth, writes, glows, culls } = graphicsKind(kind);
    const { entryPoint, buffers } = draws[draw];
    return device.createRenderPipeline({
      layout,
      vertex: { module, entryPoint, buffers },
      fragment: {
        module,
        entryPoint: depth ? "fragment_main" : "flat_fragment",
        targets: [{
          format,
          blend: {
            color: { srcFactor: "src-alpha", dstFactor: glows ? "one" : "one-minus-src-alpha", operation: "add" },
            alpha: { srcFactor: "one", dstFactor: "one-minus-src-alpha", operation: "add" },
          },
        }],
      },
      primitive: { topology: "triangle-list", cullMode: culls ? "back" : "none", frontFace: "ccw" },
      depthStencil: {
        format: "depth24plus",
        depthWriteEnabled: writes,
        depthCompare: depth ? "less" : "always",
      },
      multisample: { count: samples },
    });
  };
  // One for each kind of segment and what it draws, made when first drawn.
  const pipelines = {};
  let shown = null;
  if (art) {
    const blitModule = device.createShaderModule({ code: GRAPHICS_BLIT_SHADER });
    const blitBindings = device.createBindGroupLayout({
      entries: [{ binding: 0, visibility: GPUShaderStage.FRAGMENT, texture: { sampleType: "unfilterable-float" } }],
    });
    shown = {
      size: [0, 0],
      // The canvas's textures, at its size now (again when it grows).
      sized(width, height) {
        if (width === this.size[0] && height === this.size[1]) return;
        this.size = [width, height];
        this.color?.destroy();
        this.depth?.destroy();
        this.color = device.createTexture({
          size: this.size,
          format,
          usage: GPUTextureUsage.RENDER_ATTACHMENT | GPUTextureUsage.TEXTURE_BINDING,
        });
        this.depth = device.createTexture({ size: this.size, format: "depth24plus", usage: GPUTextureUsage.RENDER_ATTACHMENT });
        this.group = device.createBindGroup({
          layout: blitBindings,
          entries: [{ binding: 0, resource: this.color.createView() }],
        });
      },
      blit: device.createRenderPipeline({
        layout: device.createPipelineLayout({ bindGroupLayouts: [blitBindings] }),
        vertex: { module: blitModule, entryPoint: "blit_vertex" },
        fragment: { module: blitModule, entryPoint: "blit_fragment", targets: [{ format }] },
        primitive: { topology: "triangle-list" },
      }),
    };
    shown.sized(art.width, art.height);
  }
  let pixels = [1, 1];
  let color = null;
  let depth = null;
  const resize = (pixelWidth, pixelHeight) => {
    pixels = [pixelWidth, pixelHeight];
    context.configure({ device, format, alphaMode: "premultiplied" });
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
  };

  // A buffer at least `bytes` long, made anew (twice as long) when `old`
  // is too short.
  const grown = (old, bytes, usage) => {
    if (old && old.size >= bytes) return old;
    if (old) old.destroy();
    let room = 65536;
    while (room < bytes) room *= 2;
    return device.createBuffer({ size: room, usage: usage | GPUBufferUsage.COPY_DST });
  };
  // The frame's own, by name, each made anew when it is too short.
  const buffers = {};
  const filled = (name, data, usage) => {
    if (data.length === 0) return false;
    const before = buffers[name];
    buffers[name] = grown(before, data.byteLength, usage);
    device.queue.writeBuffer(buffers[name], 0, data);
    return buffers[name] !== before;
  };
  // The shapes kept, those of the frame alone, and the parts of models that
  // follow joints: their corners and their indices.
  const stores = { shapes: { known: noShapes() }, skins: { known: noShapes() }, loose: {} };
  const shapeUsage = {
    corners: GPUBufferUsage.VERTEX | GPUBufferUsage.COPY_DST,
    indices: GPUBufferUsage.INDEX | GPUBufferUsage.COPY_DST,
  };
  const fillStore = (store, wanted) => {
    const missing = missingShapes(wanted, store.known);
    if (missing?.lost) return false;
    for (const part of missing ? ["corners", "indices"] : []) {
      const { first, grows, room, data } = missing[part];
      if (grows) {
        store[part]?.destroy();
        store[part] = device.createBuffer({ size: room * 4, usage: shapeUsage[part] });
      }
      if (data.length > 0) device.queue.writeBuffer(store[part], first * 4, data);
    }
    return true;
  };
  let group = null;
  // Draws a segment, its pipeline set.
  const drawPart = (pass, part) => {
    if (part.draw === "vertices") {
      pass.setVertexBuffer(0, buffers.vertices);
      pass.draw(part.count, 1, part.first, 0);
    } else if (part.draw === "quads") {
      pass.setVertexBuffer(0, buffers.quads, part.copyFirst * GRAPHICS_QUAD, part.copies * GRAPHICS_QUAD);
      pass.draw(part.count, part.copies, 0, 0);
    } else {
      const store = stores[part.store];
      pass.setVertexBuffer(0, store.corners);
      pass.setVertexBuffer(1, buffers.copies, part.copyFirst * GRAPHICS_COPY, part.copies * GRAPHICS_COPY);
      pass.setIndexBuffer(store.indices, "uint32");
      pass.drawIndexed(part.count, part.copies, part.first, 0, 0);
    }
  };
  // Draws `frame`; false when its shapes are gone (see `missingShapes`).
  const draw = (frame) => {
    const { clear, views, place } = frame;
    if (frame.copies.length > 0) {
      if (!fillStore(stores.shapes, frame.shapes) || !fillStore(stores.skins, frame.skins)) return false;
      for (const part of ["corners", "indices"]) {
        filled(part, frame.loose[part], shapeUsage[part]);
        stores.loose[part] = buffers[part];
      }
    }
    // (What binds the buffers and the textures is made again when one is.)
    let unbound = group === null;
    if (atlasLayers < Math.max(frame.atlas.layers, 1)) {
      growAtlas(Math.max(frame.atlas.layers, 1));
      frame.atlas.all().forEach(upload);
      unbound = true;
    } else {
      frame.atlas.changed.forEach(upload);
    }
    filled("copies", frame.copies, GPUBufferUsage.VERTEX);
    filled("vertices", frame.vertices, GPUBufferUsage.VERTEX);
    filled("quads", frame.quads, GPUBufferUsage.VERTEX);
    if (shown && place[4] >= 1 && place[5] >= 1) shown.sized(place[4], place[5]);
    const [across, down] = shown ? shown.size : pixels;
    const parts = [...graphicsSegments(frame, across, down)];
    if (!shadows.pipelines && parts.some((part) => part.shadows)) {
      startShadows();
      unbound = true;
    }
    unbound = filled("joints", frame.joints, GPUBufferUsage.STORAGE) || unbound;
    if (views.length > 0) {
      unbound = filled("uniforms", views, GPUBufferUsage.UNIFORM) || unbound;
      if (unbound) {
        buffers.joints = grown(buffers.joints, 1, GPUBufferUsage.STORAGE);
        const lights = {
          binding: 0,
          resource: { buffer: buffers.uniforms, offset: 0, size: GRAPHICS_VIEW_READ * 4 },
        };
        const joints = { binding: 5, resource: { buffer: buffers.joints } };
        group = device.createBindGroup({
          layout: bindings,
          entries: [
            lights,
            { binding: 1, resource: atlas.createView({ dimension: "2d-array" }) },
            { binding: 2, resource: sampler },
            { binding: 3, resource: shadows.map.createView() },
            { binding: 4, resource: shadowSampler },
            joints,
          ],
        });
        if (shadows.pipelines) {
          shadows.group = device.createBindGroup({ layout: shadows.bindings, entries: [lights, joints] });
        }
      }
    }
    const commands = device.createCommandEncoder();
    const view = context.getCurrentTexture().createView();
    // One pass, until a 3D scene starts: its shadow map comes first, and its
    // depth starts empty. Only the last one's pixels are smoothed, and what
    // no pass reads again is not kept.
    let pass = null;
    const starts = passStarts(parts);
    const last = starts[starts.length - 1];
    parts.forEach((part, index) => {
      const offset = [part.view * GRAPHICS_VIEW_FLOATS * 4];
      if (starts.includes(index)) {
        const first = pass === null;
        pass?.end();
        // (The map there is stays while nothing that casts moves.)
        if (part.shadows && (frame.shadowMap === 0 || frame.shadowMap !== shadows.held)) {
          shadows.held = frame.shadowMap;
          const casting = commands.beginRenderPass({
            colorAttachments: [],
            depthStencilAttachment: {
              view: shadows.map.createView(),
              depthLoadOp: "clear",
              depthStoreOp: "store",
              depthClearValue: 1,
            },
          });
          casting.setBindGroup(0, shadows.group, offset);
          if (part.shadowCount > 0) {
            casting.setPipeline(shadows.pipelines.vertices);
            casting.setVertexBuffer(0, buffers.vertices);
            casting.draw(part.shadowCount, 1, part.shadowFirst, 0);
          }
          for (const each of castingCopies(parts, index)) {
            casting.setPipeline(shadows.pipelines[each.draw]);
            drawPart(casting, each);
          }
          casting.end();
        }
        pass = commands.beginRenderPass({
          colorAttachments: [{
            view: shown ? shown.color.createView() : color.createView(),
            resolveTarget: shown || index !== last ? undefined : view,
            loadOp: first ? "clear" : "load",
            storeOp: shown || index !== last ? "store" : "discard",
            // (Colors are kept multiplied by their alpha, as blending leaves
            // them: a canvas without a background shows the page.)
            clearValue: { r: clear[0] * clear[3], g: clear[1] * clear[3], b: clear[2] * clear[3], a: clear[3] },
          }],
          depthStencilAttachment: {
            view: shown ? shown.depth.createView() : depth.createView(),
            depthLoadOp: "clear",
            depthStoreOp: "discard",
            depthClearValue: 1,
          },
        });
      }
      if (part.count === 0 || !part.seen || !group) return;
      const how = `${part.kind} ${part.draw}`;
      pipelines[how] ??= pipeline(part.kind, part.draw, shown ? 1 : 4);
      pass.setScissorRect(...part.box);
      pass.setPipeline(pipelines[how]);
      pass.setBindGroup(0, group, offset);
      drawPart(pass, part);
    });
    pass?.end();
    if (shown) {
      const [r, g, b] = art.border;
      const pass = commands.beginRenderPass({
        colorAttachments: [{ view, loadOp: "clear", storeOp: "store", clearValue: { r, g, b, a: 1 } }],
      });
      const [left, top, width, height] = place;
      if (width >= 1 && height >= 1) {
        pass.setViewport(left, top, Math.min(width, pixels[0] - left), Math.min(height, pixels[1] - top), 0, 1);
        pass.setPipeline(shown.blit);
        pass.setBindGroup(0, shown.group, []);
        pass.draw(3, 1, 0, 0);
      }
      pass.end();
    }
    device.queue.submit([commands.finish()]);
    return true;
  };
  // (The longest side it can draw.)
  return { resize, draw, upload, most: device.limits.maxTextureDimension2D };
}

// The same shader in GLSL for WebGL2. WebGL's clip space goes from -1 to 1
// in depth where WebGPU's goes from 0 to 1; the rest is the same.
const GRAPHICS_GL_VERTEX = `#version 300 es
layout(location = 0) in vec4 position;
layout(location = 1) in vec4 color;
layout(location = 2) in vec4 surface;
layout(location = 3) in vec4 normal;
layout(location = 4) in vec4 world;
out vec4 v_color;
out vec4 v_surface;
out vec4 v_normal;
out vec4 v_world;
void main() {
    v_color = color;
    v_surface = surface;
    v_normal = normal;
    v_world = world;
    gl_Position = vec4(position.xy, position.z * 2.0 - position.w, position.w);
}
`;

const GRAPHICS_GL_QUAD_VERTEX = `#version 300 es
layout(location = 0) in vec4 sides;
layout(location = 1) in vec4 rest;
layout(location = 2) in vec4 color;
layout(location = 3) in vec4 about;
out vec4 v_color;
out vec4 v_surface;
out vec4 v_normal;
out vec4 v_world;
void main() {
    int index = gl_VertexID;
    vec2 corner = vec2(index == 1 || index > 3 ? 1.0 : 0.0,
        index == 2 || index == 3 || index == 5 ? 1.0 : 0.0);
    bool rounded = rest.z == 5.0;
    v_color = color;
    v_surface = vec4(rounded ? (corner * 2.0 - 1.0) * (about.xy + about.w) : mix(about.xy, about.zw, corner),
        rest.z, 1.0);
    v_normal = rounded ? vec4(about.xyz, rest.w) : vec4(0.0);
    v_world = vec4(0.0);
    gl_Position = vec4(sides.xy + sides.zw * corner.x + rest.xy * corner.y, -1.0, 1.0);
}
`;

// A corner of a shape in one of its copies, then the same for the shadow
// map. `SKIN` is defined for a part of a model that follows joints: where
// they take it is in a texture, three vectors for each, 1536 on a row.
const GRAPHICS_GL_COPY = `
precision highp sampler2D;
struct Light { vec4 position; vec4 color; };
layout(std140) uniform View {
    vec4 eye; vec4 ambient; Light lights[8];
    vec4 ground; vec4 fog; vec4 shade; mat4 shadow; vec4 cones[8]; mat4 camera;
} scene;
layout(location = 0) in vec3 corner;
layout(location = 1) in vec3 normal;
layout(location = 2) in vec2 place;
layout(location = 3) in vec4 across;
layout(location = 4) in vec4 up;
layout(location = 5) in vec4 toward;
layout(location = 6) in vec4 stretch;
layout(location = 7) in vec4 color;
layout(location = 8) in vec4 image;
layout(location = 9) in vec4 light;
#ifdef SKIN
layout(location = 10) in vec4 follows;
layout(location = 11) in vec4 shares;
uniform sampler2D joints;
vec4 joined(int row) {
    vec4 sum = vec4(0.0);
    for (int each = 0; each < 4; each++) {
        int at = int(light.w + follows[each]) * 3 + row;
        sum += texelFetch(joints, ivec2(at % 1536, at / 1536), 0) * shares[each];
    }
    return sum;
}
#endif
// Where the corner is from the eye; the normal there in \`turned\`.
vec3 near_eye(out vec3 turned) {
#ifdef SKIN
    vec4 rows[3] = vec4[3](joined(0), joined(1), joined(2));
    vec4 from = vec4(corner, 1.0);
    vec4 at = vec4(dot(rows[0], from), dot(rows[1], from), dot(rows[2], from), 1.0);
    turned = vec3(dot(cross(rows[1].xyz, rows[2].xyz), normal),
        dot(cross(rows[2].xyz, rows[0].xyz), normal),
        dot(cross(rows[0].xyz, rows[1].xyz), normal));
    turned /= max(length(turned), 1e-12);
#else
    vec4 at = vec4(corner * stretch.xyz, 1.0);
    turned = normal;
#endif
    return vec3(dot(across, at), dot(up, at), dot(toward, at));
}
`;

const GRAPHICS_GL_COPY_VERTEX = `${GRAPHICS_GL_COPY}
out vec4 v_color;
out vec4 v_surface;
out vec4 v_normal;
out vec4 v_world;
void main() {
    vec3 turned;
    vec3 near = near_eye(turned);
    v_color = color;
    v_surface = vec4(image.xy + place * image.zw, stretch.w, light.x);
    v_normal = vec4(dot(across.xyz, turned), dot(up.xyz, turned), dot(toward.xyz, turned), light.y);
    v_world = vec4(near + scene.eye.xyz, light.z);
    vec4 position = scene.camera * vec4(near, 1.0);
    gl_Position = vec4(position.xy, position.z * 2.0 - position.w, position.w);
}
`;

const GRAPHICS_GL_COPY_SHADOW_VERTEX = `${GRAPHICS_GL_COPY}
void main() {
    vec3 turned;
    vec4 at = scene.shadow * vec4(near_eye(turned) + scene.eye.xyz, 1.0);
    gl_Position = vec4(at.xy, at.z * 2.0 - at.w, at.w);
}
`;

// The depth of what casts shadows, from the main light (see
// GRAPHICS_SHADOW_SHADER).
const GRAPHICS_GL_SHADOW_VERTEX = `#version 300 es
struct Light { vec4 position; vec4 color; };
layout(std140) uniform View {
    vec4 eye; vec4 ambient; Light lights[8];
    vec4 ground; vec4 fog; vec4 shade; mat4 shadow; vec4 cones[8]; mat4 camera;
} scene;
layout(location = 4) in vec4 world;
void main() {
    vec4 at = scene.shadow * vec4(world.xyz, 1.0);
    gl_Position = vec4(at.xy, at.z * 2.0 - at.w, at.w);
}
`;

const GRAPHICS_GL_SHADOW_FRAGMENT = `#version 300 es
void main() {}
`;

// The color of a pixel before any light (see `painted` in GRAPHICS_SHADER).
const GRAPHICS_GL_PAINTED = `#version 300 es
precision highp float;
precision highp sampler2DArray;
uniform sampler2DArray atlas;
in vec4 v_color;
in vec4 v_surface;
in vec4 v_normal;
in vec4 v_world;
out vec4 result;
vec4 painted(vec2 across, vec2 down) {
    float layer = floor((v_surface.z + 0.5) / 16.0);
    float textured = v_surface.z - layer * 16.0;
    if (textured < 0.5) {
        return v_color;
    }
    vec2 place = v_surface.xy;
    if (textured > 4.5 && textured < 5.5) {
        float pixel = max(sqrt(abs(across.x * down.y - across.y * down.x)), 1e-12);
        float far;
        if (v_normal.z < 0.0) {
            vec2 share = place / v_normal.xy;
            float near = length(share);
            far = near * (near - 1.0) / max(length(share / v_normal.xy), 1e-12);
        } else {
            vec2 beyond = abs(place) - v_normal.xy + v_normal.z;
            far = length(max(beyond, vec2(0.0))) + min(max(beyond.x, beyond.y), 0.0) - v_normal.z;
        }
        float ring = v_normal.w * 0.5;
        float covered = clamp(0.5 + (ring - far) / pixel, 0.0, 1.0);
        if (ring > 0.0) {
            covered -= clamp(0.5 - (ring + far) / pixel, 0.0, 1.0);
        }
        return vec4(v_color.rgb, v_color.a * covered);
    }
    if (textured > 2.5 && textured < 4.5) {
        ivec2 texel = clamp(ivec2(floor(place * 2048.0)), ivec2(0), ivec2(2047));
        vec4 blocky = texelFetch(atlas, ivec3(texel, int(layer)), 0);
        if (textured > 3.5 && blocky.a < 0.5) {
            discard;
        }
        return v_color * blocky;
    }
    vec4 sampled = textureLod(atlas, vec3(place, layer), 0.0);
    if (textured > 1.5 && textured < 2.5) {
        float edge = max(fwidth(sampled.a), 0.0001) * 0.75;
        float coverage = smoothstep(0.5 - edge, 0.5 + edge, sampled.a);
        if (coverage < 0.004) {
            discard;
        }
        return vec4(v_color.rgb, v_color.a * coverage);
    }
    return v_color * sampled;
}
`;

// In 2D, that is all.
const GRAPHICS_GL_FLAT_FRAGMENT = `${GRAPHICS_GL_PAINTED}
void main() {
    vec2 across = dFdx(v_surface.xy);
    vec2 down = dFdy(v_surface.xy);
    result = painted(across, down);
}
`;

const GRAPHICS_GL_FRAGMENT = `${GRAPHICS_GL_PAINTED}
precision highp sampler2DShadow;
struct Light { vec4 position; vec4 color; };
layout(std140) uniform View {
    vec4 eye; vec4 ambient; Light lights[8];
    vec4 ground; vec4 fog; vec4 shade; mat4 shadow; vec4 cones[8]; mat4 camera;
} scene;
uniform sampler2DShadow shadow_map;
float main_light(vec3 world, vec3 normal) {
    if (scene.shade.y < 0.5) {
        return 1.0;
    }
    vec4 at = scene.shadow * vec4(world + normal * scene.shade.z, 1.0);
    float edge = max(abs(at.x), abs(at.y));
    if (edge > 1.0 || at.z < 0.0 || at.z > 1.0) {
        return 1.0;
    }
    // (WebGL's textures start at the bottom.)
    vec2 place = at.xy * 0.5 + 0.5;
    float sum = 0.0;
    for (int x = -1; x <= 1; x++) {
        for (int y = -1; y <= 1; y++) {
            vec2 near = place + vec2(float(x), float(y)) * scene.shade.w * 1.5;
            sum += textureLod(shadow_map, vec3(near, at.z), 0.0);
        }
    }
    return mix(sum / 9.0, 1.0, smoothstep(0.9, 1.0, edge));
}
vec3 around_light(vec3 way) {
    return mix(scene.ground.rgb, scene.ambient.rgb, clamp(way.y * 0.5 + 0.5, 0.0, 1.0));
}
void main() {
    vec3 across = dFdx(v_world.xyz);
    vec3 down = dFdy(v_world.xyz);
    vec2 across_image = dFdx(v_surface.xy);
    vec2 down_image = dFdy(v_surface.xy);
    vec4 base = painted(across_image, down_image);
    float layer = floor((v_surface.z + 0.5) / 16.0);
    float textured = v_surface.z - layer * 16.0;
    bool bumped = textured > 9.5;
    bool glow = v_surface.w > 3.5;
    float kind = v_surface.w - (glow ? 4.0 : 0.0);
    if (kind < 0.5 || kind > 1.5) {
        bool physical = kind > 1.5;
        bool filmic = scene.ground.w > 0.0;
        if (filmic) {
            base.rgb = pow(base.rgb, vec3(2.2));
        }
        vec3 normal = normalize(v_normal.xyz);
        if (!gl_FrontFacing) {
            normal = -normal;
        }
        if (bumped) {
            vec2 below = v_surface.xy + vec2(0.0, textured - 10.0);
            vec3 slope = textureLod(atlas, vec3(below, layer), 0.0).xyz * 2.0 - 1.0;
            vec3 one = cross(down, normal);
            vec3 other = cross(normal, across);
            float way = sign(dot(across, one));
            vec3 along = (one * across_image.x + other * down_image.x) * way;
            vec3 up = (one * across_image.y + other * down_image.y) * -way;
            normal = normalize(along * slope.x / max(length(along), 1e-12) +
                up * slope.y / max(length(up), 1e-12) + normal * max(slope.z, 0.01));
        }
        vec3 to_eye = normalize(scene.eye.xyz - v_world.xyz);
        float metalness = v_normal.w;
        float roughness = clamp(v_world.w, 0.05, 1.0);
        vec3 mirror = mix(vec3(0.04), base.rgb, metalness);
        vec3 lit = around_light(normal) * base.rgb;
        if (physical) {
            float facing = pow(1.0 - max(dot(normal, to_eye), 0.0), 5.0);
            vec3 sheen = mirror + (max(vec3(1.0 - roughness), mirror) - mirror) * facing;
            lit = lit * (1.0 - metalness) + around_light(reflect(-to_eye, normal)) * sheen;
        }
        int count = int(scene.ambient.w);
        for (int index = 0; index < 8; index++) {
            if (index >= count) break;
            Light light = scene.lights[index];
            vec3 toward = light.position.xyz;
            float strength = 1.0;
            if (light.position.w > 0.5) {
                vec3 offset = light.position.xyz - v_world.xyz;
                float distance = length(offset);
                toward = offset / max(distance, 0.0001);
                if (light.color.w > 0.0) {
                    float fade = clamp(1.0 - distance / light.color.w, 0.0, 1.0);
                    strength = fade * fade;
                }
                if (light.position.w > 1.5) {
                    vec4 cone = scene.cones[index];
                    float full = max(light.position.w - 3.0, cone.w + 0.0001);
                    strength *= smoothstep(cone.w, full, dot(-toward, cone.xyz));
                }
            }
            if (index == 0) {
                strength *= main_light(v_world.xyz, normal);
            }
            float diffuse = max(dot(normal, toward), 0.0);
            if (physical) {
                if (diffuse > 0.0) {
                    vec3 half_way = normalize(toward + to_eye);
                    float a = roughness * roughness;
                    float nh = max(dot(normal, half_way), 0.0);
                    float nv = max(dot(normal, to_eye), 0.0001);
                    float vh = max(dot(to_eye, half_way), 0.0);
                    float spread = nh * nh * (a * a - 1.0) + 1.0;
                    float k = (roughness + 1.0) * (roughness + 1.0) / 8.0;
                    float hidden = 4.0 * (diffuse * (1.0 - k) + k) * (nv * (1.0 - k) + k);
                    vec3 shine = mirror + (vec3(1.0) - mirror) * pow(1.0 - vh, 5.0);
                    vec3 given = (vec3(1.0) - shine) * (1.0 - metalness) * base.rgb +
                        shine * (a * a / (spread * spread * hidden));
                    lit += given * diffuse * light.color.rgb * strength;
                }
                continue;
            }
            float shine = 0.0;
            if (diffuse > 0.0) {
                vec3 half_way = normalize(toward + to_eye);
                shine = pow(max(dot(normal, half_way), 0.0), v_world.w) * v_normal.w;
            }
            lit += (base.rgb * diffuse + vec3(shine)) * light.color.rgb * strength;
        }
        if (filmic) {
            vec3 x = lit * scene.ground.w;
            vec3 toned = x * (2.51 * x + 0.03) / (x * (2.43 * x + 0.59) + 0.14);
            lit = pow(clamp(toned, 0.0, 1.0), vec3(1.0 / 2.2));
        }
        base.rgb = lit;
    }
    if (scene.fog.w > 0.0) {
        float distance = length(scene.eye.xyz - v_world.xyz);
        float share = clamp((distance - scene.shade.x) / max(scene.fog.w - scene.shade.x, 0.0001), 0.0, 1.0);
        if (glow) {
            base.a *= 1.0 - share;
        } else {
            base.rgb = mix(base.rgb, scene.fog.rgb, share);
        }
    }
    result = base;
}
`;

// Shows an app's canvas of fixed size in WebGL2 (see GRAPHICS_BLIT_SHADER).
const GRAPHICS_GL_BLIT_VERTEX = `#version 300 es
out vec2 v_place;
void main() {
    vec2 corner = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
    v_place = corner;
    gl_Position = vec4(corner.x * 2.0 - 1.0, 1.0 - corner.y * 2.0, 0.0, 1.0);
}
`;

const GRAPHICS_GL_BLIT_FRAGMENT = `#version 300 es
precision highp float;
uniform sampler2D art;
in vec2 v_place;
out vec4 result;
void main() {
    vec2 size = vec2(textureSize(art, 0));
    // WebGL's textures start at the bottom: the canvas was drawn upside down
    // there, as it was drawn into from clip space.
    vec2 texel = clamp(floor(vec2(v_place.x, 1.0 - v_place.y) * size), vec2(0.0), size - 1.0);
    result = vec4(texelFetch(art, ivec2(texel), 0).rgb, 1.0);
}
`;

// Draws with WebGL2 where the browser has no WebGPU: the same triangles,
// lights and atlas, each segment one draw call. Null without WebGL2. With
// `art`, as `webGpuDrawer`.
function webGl2Drawer(canvas, art = null) {
  const gl = canvas.getContext("webgl2", { alpha: true, premultipliedAlpha: true, antialias: true, depth: true });
  if (!gl) return null;
  const shader = (kind, source) => {
    const made = gl.createShader(kind);
    gl.shaderSource(made, source);
    gl.compileShader(made);
    if (!gl.getShaderParameter(made, gl.COMPILE_STATUS)) throw new Error(gl.getShaderInfoLog(made));
    return made;
  };
  const linked = (vertex, fragment) => {
    const made = gl.createProgram();
    gl.attachShader(made, shader(gl.VERTEX_SHADER, vertex));
    gl.attachShader(made, shader(gl.FRAGMENT_SHADER, fragment));
    gl.linkProgram(made);
    if (!gl.getProgramParameter(made, gl.LINK_STATUS)) throw new Error(gl.getProgramInfoLog(made));
    return made;
  };
  const GLSL = "#version 300 es\n";
  const SKINNED = `${GLSL}#define SKIN\n`;
  // The vertex shaders, by what they draw, and the one of each that casts.
  const shaders = {
    vertices: [GRAPHICS_GL_VERTEX, GRAPHICS_GL_SHADOW_VERTEX],
    quads: [GRAPHICS_GL_QUAD_VERTEX],
    copies: [GLSL + GRAPHICS_GL_COPY_VERTEX, GLSL + GRAPHICS_GL_COPY_SHADOW_VERTEX],
    skins: [SKINNED + GRAPHICS_GL_COPY_VERTEX, SKINNED + GRAPHICS_GL_COPY_SHADOW_VERTEX],
  };
  const units = { atlas: 0, shadow_map: 2, joints: 3 };
  const program = (vertex, fragment) => {
    const made = linked(vertex, fragment);
    gl.useProgram(made);
    // (Those a program does not use are not there.)
    const block = gl.getUniformBlockIndex(made, "View");
    if (block !== gl.INVALID_INDEX) gl.uniformBlockBinding(made, block, 0);
    for (const [name, unit] of Object.entries(units)) {
      const at = gl.getUniformLocation(made, name);
      if (at !== null) gl.uniform1i(at, unit);
    }
    return made;
  };
  // Made when first drawn with: by what they draw, then "flat" (2D), "lit"
  // (3D) or "cast" (the shadow map).
  const programs = {};
  const useProgram = (draw, how) => {
    const [vertex, cast] = shaders[draw];
    programs[`${draw} ${how}`] ??= how === "cast"
      ? program(cast, GRAPHICS_GL_SHADOW_FRAGMENT)
      : program(vertex, how === "flat" ? GRAPHICS_GL_FLAT_FRAGMENT : GRAPHICS_GL_FRAGMENT);
    gl.useProgram(programs[`${draw} ${how}`]);
  };

  // The frame's own.
  const vertices = gl.createBuffer();
  const quads = gl.createBuffer();
  const rows = gl.createBuffer();
  const vertexArray = gl.createVertexArray();
  gl.bindVertexArray(vertexArray);
  gl.bindBuffer(gl.ARRAY_BUFFER, vertices);
  for (let index = 0; index < 5; index++) {
    gl.enableVertexAttribArray(index);
    gl.vertexAttribPointer(index, 4, gl.FLOAT, false, 80, index * 16);
  }
  // (WebGL2 always draws from the first copy: the rows are read from further
  // on instead.)
  const readFrom = (first, count, stride, from) => {
    for (let index = 0; index < count; index++) {
      gl.vertexAttribPointer(first + index, 4, gl.FLOAT, false, stride, from * stride + index * 16);
    }
  };
  const quadArray = gl.createVertexArray();
  gl.bindVertexArray(quadArray);
  gl.bindBuffer(gl.ARRAY_BUFFER, quads);
  for (let index = 0; index < 4; index++) {
    gl.enableVertexAttribArray(index);
    gl.vertexAttribDivisor(index, 1);
  }
  readFrom(0, 4, GRAPHICS_QUAD, 0);
  gl.bindVertexArray(vertexArray);
  // Shapes: the ones kept, those of the frame alone, and the parts of models
  // that follow joints, each made with the first copies.
  let stores = null;
  const shapeStore = (stride, follows) => {
    const store = {
      known: noShapes(),
      array: gl.createVertexArray(),
      corners: gl.createBuffer(),
      indices: gl.createBuffer(),
    };
    gl.bindVertexArray(store.array);
    gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, store.indices);
    gl.bindBuffer(gl.ARRAY_BUFFER, store.corners);
    const attributes = [[0, 3, 0], [1, 3, 12], [2, 2, 24]];
    if (follows) attributes.push([10, 4, 32], [11, 4, 48]);
    for (const [index, size, offset] of attributes) {
      gl.enableVertexAttribArray(index);
      gl.vertexAttribPointer(index, size, gl.FLOAT, false, stride, offset);
    }
    gl.bindBuffer(gl.ARRAY_BUFFER, rows);
    for (let index = 3; index < 10; index++) {
      gl.enableVertexAttribArray(index);
      gl.vertexAttribDivisor(index, 1);
    }
    readFrom(3, 7, GRAPHICS_COPY, 0);
    gl.bindVertexArray(vertexArray);
    return store;
  };
  // (An array keeps the indices bound to it: filled with none bound.)
  const fillStore = (store, wanted) => {
    const missing = missingShapes(wanted, store.known);
    if (missing?.lost) return false;
    for (const part of missing ? ["corners", "indices"] : []) {
      const { first, grows, room, data } = missing[part];
      const target = part === "corners" ? gl.ARRAY_BUFFER : gl.ELEMENT_ARRAY_BUFFER;
      if (part === "indices") gl.bindVertexArray(store.array);
      else gl.bindBuffer(target, store.corners);
      if (grows) gl.bufferData(target, room * 4, gl.STATIC_DRAW);
      if (data.length > 0) gl.bufferSubData(target, first * 4, data);
    }
    gl.bindVertexArray(vertexArray);
    return true;
  };
  const fillLoose = (store, { corners, indices }) => {
    if (indices.length === 0) return;
    gl.bindBuffer(gl.ARRAY_BUFFER, store.corners);
    gl.bufferData(gl.ARRAY_BUFFER, corners, gl.DYNAMIC_DRAW);
    gl.bindVertexArray(store.array);
    gl.bufferData(gl.ELEMENT_ARRAY_BUFFER, indices, gl.DYNAMIC_DRAW);
    gl.bindVertexArray(vertexArray);
  };
  // Where the joints are: a texture, made again when it is too short.
  let joints = null;
  let jointRows = 0;
  const fillJoints = (data) => {
    if (data.length === 0) return;
    const across = 1536;
    const needed = Math.ceil(data.length / 4 / across);
    gl.activeTexture(gl.TEXTURE3);
    if (needed > jointRows) {
      if (joints) gl.deleteTexture(joints);
      jointRows = Math.max(needed, 2 * jointRows);
      joints = gl.createTexture();
      gl.bindTexture(gl.TEXTURE_2D, joints);
      gl.texStorage2D(gl.TEXTURE_2D, 1, gl.RGBA32F, across, jointRows);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
    }
    const whole = Math.floor(data.length / 4 / across);
    const rest = data.length / 4 - whole * across;
    if (whole > 0) gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, across, whole, gl.RGBA, gl.FLOAT, data);
    if (rest > 0) {
      gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, whole, rest, 1, gl.RGBA, gl.FLOAT, data, whole * across * 4);
    }
    gl.activeTexture(gl.TEXTURE0);
  };
  // Draws a segment, its program in use.
  const drawPart = (part) => {
    if (part.draw === "vertices") {
      gl.drawArrays(gl.TRIANGLES, part.first, part.count);
    } else if (part.draw === "quads") {
      gl.bindVertexArray(quadArray);
      gl.bindBuffer(gl.ARRAY_BUFFER, quads);
      readFrom(0, 4, GRAPHICS_QUAD, part.copyFirst);
      gl.drawArraysInstanced(gl.TRIANGLES, 0, part.count, part.copies);
      gl.bindVertexArray(vertexArray);
    } else {
      gl.bindVertexArray(stores[part.store].array);
      gl.bindBuffer(gl.ARRAY_BUFFER, rows);
      readFrom(3, 7, GRAPHICS_COPY, part.copyFirst);
      gl.drawElementsInstanced(gl.TRIANGLES, part.count, gl.UNSIGNED_INT, part.first * 4, part.copies);
      gl.bindVertexArray(vertexArray);
    }
  };
  const uniforms = gl.createBuffer();
  // Each view is bound where it lies in the block of all views when the GPU
  // allows that offset (most do); otherwise it is copied alone.
  const aligned = (GRAPHICS_VIEW_FLOATS * 4) % gl.getParameter(gl.UNIFORM_BUFFER_OFFSET_ALIGNMENT) === 0;
  let views = new Float32Array(0);
  // The atlas (on unit 0), as the WebGPU one.
  let atlas = null;
  let atlasLayers = 0;
  const growAtlas = (layers) => {
    if (atlas) gl.deleteTexture(atlas);
    atlasLayers = layers;
    atlas = gl.createTexture();
    gl.bindTexture(gl.TEXTURE_2D_ARRAY, atlas);
    gl.texStorage3D(gl.TEXTURE_2D_ARRAY, 1, gl.RGBA8, GRAPHICS_ATLAS, GRAPHICS_ATLAS, layers);
    gl.texParameteri(gl.TEXTURE_2D_ARRAY, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D_ARRAY, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D_ARRAY, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D_ARRAY, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
  };
  const upload = ({ layer, top, rows, pixels }) => {
    if (layer >= atlasLayers) return;
    gl.texSubImage3D(
      gl.TEXTURE_2D_ARRAY, 0, 0, top, layer, GRAPHICS_ATLAS, rows, 1, gl.RGBA, gl.UNSIGNED_BYTE, pixels,
    );
  };
  gl.activeTexture(gl.TEXTURE0);
  // The shadow map (on unit 2): one texel until a scene has shadows, then
  // its real size, drawn into through a framebuffer.
  const shadowMap = (side) => {
    const map = gl.createTexture();
    gl.activeTexture(gl.TEXTURE2);
    gl.bindTexture(gl.TEXTURE_2D, map);
    gl.texStorage2D(gl.TEXTURE_2D, 1, gl.DEPTH_COMPONENT32F, side, side);
    // (Depth compared, then smoothed, as WebGPU does.)
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_COMPARE_MODE, gl.COMPARE_REF_TO_TEXTURE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_COMPARE_FUNC, gl.LEQUAL);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
    gl.activeTexture(gl.TEXTURE0);
    return map;
  };
  let shadows = { map: shadowMap(1), framebuffer: null, held: 0 };
  const startShadows = () => {
    gl.deleteTexture(shadows.map);
    shadows = { map: shadowMap(GRAPHICS_SHADOW_MAP), framebuffer: gl.createFramebuffer(), held: 0 };
    gl.bindFramebuffer(gl.FRAMEBUFFER, shadows.framebuffer);
    gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.DEPTH_ATTACHMENT, gl.TEXTURE_2D, shadows.map, 0);
    gl.drawBuffers([gl.NONE]);
    gl.readBuffer(gl.NONE);
  };
  gl.enable(gl.BLEND);
  gl.enable(gl.DEPTH_TEST);
  gl.frontFace(gl.CCW);
  gl.cullFace(gl.BACK);
  // A canvas of fixed size: a texture (on unit 1) and its depth, drawn into
  // through a framebuffer, then shown by the blit program.
  let shown = null;
  if (art) {
    const framebuffer = gl.createFramebuffer();
    const blit = linked(GRAPHICS_GL_BLIT_VERTEX, GRAPHICS_GL_BLIT_FRAGMENT);
    gl.useProgram(blit);
    gl.uniform1i(gl.getUniformLocation(blit, "art"), 1);
    shown = {
      framebuffer,
      blit,
      size: [0, 0],
      // The canvas's texture and depth, at its size now (again when it
      // grows).
      sized(width, height) {
        if (width === this.size[0] && height === this.size[1]) return;
        this.size = [width, height];
        if (this.texture) gl.deleteTexture(this.texture);
        if (this.depth) gl.deleteRenderbuffer(this.depth);
        this.texture = gl.createTexture();
        gl.activeTexture(gl.TEXTURE1);
        gl.bindTexture(gl.TEXTURE_2D, this.texture);
        gl.texStorage2D(gl.TEXTURE_2D, 1, gl.RGBA8, width, height);
        gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
        gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
        gl.activeTexture(gl.TEXTURE0);
        this.depth = gl.createRenderbuffer();
        gl.bindRenderbuffer(gl.RENDERBUFFER, this.depth);
        gl.renderbufferStorage(gl.RENDERBUFFER, gl.DEPTH_COMPONENT24, width, height);
        gl.bindFramebuffer(gl.FRAMEBUFFER, framebuffer);
        gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, this.texture, 0);
        gl.framebufferRenderbuffer(gl.FRAMEBUFFER, gl.DEPTH_ATTACHMENT, gl.RENDERBUFFER, this.depth);
        gl.bindFramebuffer(gl.FRAMEBUFFER, null);
      },
    };
    shown.sized(art.width, art.height);
  }
  let pixels = [1, 1];

  const resize = (pixelWidth, pixelHeight) => {
    pixels = [pixelWidth, pixelHeight];
    gl.viewport(0, 0, pixelWidth, pixelHeight);
  };
  // As the WebGPU one.
  const draw = (frame) => {
    const { vertices: data, clear, views: blocks, place } = frame;
    if (frame.copies.length > 0) {
      stores ??= {
        shapes: shapeStore(GRAPHICS_CORNER, false),
        loose: shapeStore(GRAPHICS_CORNER, false),
        skins: shapeStore(GRAPHICS_SKIN, true),
      };
      if (!fillStore(stores.shapes, frame.shapes) || !fillStore(stores.skins, frame.skins)) return false;
      fillLoose(stores.loose, frame.loose);
      fillJoints(frame.joints);
      gl.bindBuffer(gl.ARRAY_BUFFER, rows);
      gl.bufferData(gl.ARRAY_BUFFER, frame.copies, gl.DYNAMIC_DRAW);
    }
    if (atlasLayers < Math.max(frame.atlas.layers, 1)) {
      growAtlas(Math.max(frame.atlas.layers, 1));
      frame.atlas.all().forEach(upload);
    } else {
      frame.atlas.changed.forEach(upload);
    }
    if (frame.quads.length > 0) {
      gl.bindBuffer(gl.ARRAY_BUFFER, quads);
      gl.bufferData(gl.ARRAY_BUFFER, frame.quads, gl.DYNAMIC_DRAW);
    }
    if (shown && place[4] >= 1 && place[5] >= 1) shown.sized(place[4], place[5]);
    const [across, down] = shown ? shown.size : pixels;
    // Drawing goes to the canvas, or to the texture of a canvas of fixed size.
    const target = () => {
      gl.bindFramebuffer(gl.FRAMEBUFFER, shown ? shown.framebuffer : null);
      gl.viewport(0, 0, across, down);
    };
    const parts = [...graphicsSegments(frame, across, down)];
    if (!shadows.framebuffer && parts.some((part) => part.shadows)) startShadows();
    target();
    gl.bindBuffer(gl.ARRAY_BUFFER, vertices);
    if (data.length > 0) gl.bufferData(gl.ARRAY_BUFFER, data, gl.DYNAMIC_DRAW);
    gl.bindBuffer(gl.UNIFORM_BUFFER, uniforms);
    if (aligned) {
      if (blocks.length > 0) gl.bufferData(gl.UNIFORM_BUFFER, blocks, gl.DYNAMIC_DRAW);
    } else {
      views = Float32Array.from(blocks);
    }
    let shownView = -1;
    const lit = (view) => {
      if (view === shownView) return;
      const at = view * GRAPHICS_VIEW_FLOATS;
      if (aligned) {
        gl.bindBufferRange(gl.UNIFORM_BUFFER, 0, uniforms, at * 4, GRAPHICS_VIEW_READ * 4);
      } else {
        gl.bufferData(gl.UNIFORM_BUFFER, views.subarray(at, at + GRAPHICS_VIEW_READ), gl.DYNAMIC_DRAW);
        gl.bindBufferBase(gl.UNIFORM_BUFFER, 0, uniforms);
      }
      shownView = view;
    };
    const starts = passStarts(parts);
    parts.forEach((part, index) => {
      if (starts.includes(index)) {
        gl.disable(gl.SCISSOR_TEST);
        gl.depthMask(true);
        gl.clearDepth(1);
        // (The map there is stays while nothing that casts moves.)
        if (part.shadows && (frame.shadowMap === 0 || frame.shadowMap !== shadows.held)) {
          shadows.held = frame.shadowMap;
          gl.bindFramebuffer(gl.FRAMEBUFFER, shadows.framebuffer);
          gl.viewport(0, 0, GRAPHICS_SHADOW_MAP, GRAPHICS_SHADOW_MAP);
          gl.clear(gl.DEPTH_BUFFER_BIT);
          gl.disable(gl.CULL_FACE);
          gl.depthFunc(gl.LESS);
          lit(part.view);
          if (part.shadowCount > 0) {
            useProgram("vertices", "cast");
            gl.drawArrays(gl.TRIANGLES, part.shadowFirst, part.shadowCount);
          }
          for (const each of castingCopies(parts, index)) {
            useProgram(each.draw, "cast");
            drawPart(each);
          }
          target();
        }
        const first = index === starts[0];
        if (first) gl.clearColor(clear[0] * clear[3], clear[1] * clear[3], clear[2] * clear[3], clear[3]);
        gl.clear(first ? gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT : gl.DEPTH_BUFFER_BIT);
        gl.enable(gl.SCISSOR_TEST);
      }
      if (part.count === 0 || !part.seen || blocks.length === 0) return;
      const { depth, writes, glows, culls } = graphicsKind(part.kind);
      gl[culls ? "enable" : "disable"](gl.CULL_FACE);
      gl.depthFunc(depth ? gl.LESS : gl.ALWAYS);
      gl.depthMask(writes);
      gl.blendFuncSeparate(gl.SRC_ALPHA, glows ? gl.ONE : gl.ONE_MINUS_SRC_ALPHA, gl.ONE, gl.ONE_MINUS_SRC_ALPHA);
      // (WebGL's pixels start at the bottom.)
      const [left, top, width, height] = part.box;
      gl.scissor(left, down - top - height, width, height);
      lit(part.view);
      useProgram(part.draw, depth ? "lit" : "flat");
      drawPart(part);
    });
    gl.disable(gl.SCISSOR_TEST);
    // No later frame reads the depth: a phone's GPU need not write it down.
    gl.invalidateFramebuffer(gl.FRAMEBUFFER, [shown ? gl.DEPTH_ATTACHMENT : gl.DEPTH]);
    if (shown) {
      gl.bindFramebuffer(gl.FRAMEBUFFER, null);
      gl.viewport(0, 0, pixels[0], pixels[1]);
      gl.clearColor(art.border[0], art.border[1], art.border[2], 1);
      gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT);
      const [left, top, width, height] = place;
      if (width >= 1 && height >= 1) {
        // WebGL's viewport starts at the bottom.
        gl.viewport(left, pixels[1] - top - height, width, height);
        gl.disable(gl.CULL_FACE);
        gl.depthFunc(gl.ALWAYS);
        gl.depthMask(false);
        gl.useProgram(shown.blit);
        gl.drawArrays(gl.TRIANGLES, 0, 3);
      }
      gl.viewport(0, 0, pixels[0], pixels[1]);
    }
    return true;
  };
  // (The longest side it can draw.)
  const most = Math.min(
    gl.getParameter(gl.MAX_TEXTURE_SIZE),
    gl.getParameter(gl.MAX_RENDERBUFFER_SIZE),
    ...gl.getParameter(gl.MAX_VIEWPORT_DIMS),
  );
  return { resize, draw, upload, most };
}

// What the runtime made of the frame, read from its memory (copied when
// `copy`, to draw later): its vertices, quads, segments, clear color, views,
// copies of shapes, its own shapes and joints, and the atlas's rows changed
// since the last frame read. The shapes kept are never copied: `live` gives
// those there are now, as `all` gives the whole atlas.
function readFrame(exports, memory, segmentCount, copy) {
  const buffer = memory().buffer;
  const vertexCount = exports.destrier_graphics_vertex_count();
  const viewCount = exports.destrier_graphics_view_count();
  const view = (Kind, pointer, length) => {
    const found = new Kind(buffer, pointer, length);
    return copy ? found.slice() : found;
  };
  // A part of the frame, by its number (see `destrier_graphics_part`).
  const length = (part) => exports.destrier_graphics_part_length(part);
  const live = (Kind, part) => new Kind(memory().buffer, exports.destrier_graphics_part(part), length(part));
  const own = (Kind, part) => (copy ? live(Kind, part).slice() : live(Kind, part));
  const store = (corners, indices, generation) => ({
    generation: generation(),
    corners: length(corners),
    indices: length(indices),
    live: () => ({
      generation: generation(),
      corners: live(Float32Array, corners),
      indices: live(Uint32Array, indices),
    }),
  });
  // Rows of a layer of the atlas, as they are now.
  const rowsOf = (layer, top, rows) => ({
    layer,
    top,
    rows,
    pixels: new Uint8Array(
      memory().buffer,
      exports.destrier_graphics_atlas(layer) + top * GRAPHICS_ATLAS * 4,
      rows * GRAPHICS_ATLAS * 4,
    ),
  });
  const layers = exports.destrier_graphics_atlas_layers();
  const changed = [];
  for (let layer = 0; layer < layers; layer++) {
    const between = exports.destrier_graphics_atlas_changed(layer);
    if (between === 0) continue;
    const top = Math.floor(between / 65536);
    const found = rowsOf(layer, top, (between % 65536) - top);
    changed.push(copy ? { ...found, pixels: found.pixels.slice() } : found);
  }
  return {
    vertices: view(Float32Array, exports.destrier_graphics_vertices(), vertexCount * 20),
    quads: own(Float32Array, 0),
    segments: view(Int32Array, exports.destrier_graphics_segments(), segmentCount * GRAPHICS_SEGMENT),
    segmentCount,
    copies: view(
      Float32Array,
      exports.destrier_graphics_copies(),
      (exports.destrier_graphics_copy_count() * GRAPHICS_COPY) / 4,
    ),
    loose: { corners: own(Float32Array, 1), indices: own(Uint32Array, 2) },
    joints: own(Float32Array, 3),
    shapes: store(4, 5, () => exports.destrier_graphics_shape_generation()),
    // (Kept for good.)
    skins: store(6, 7, () => 0),
    shadowMap: exports.destrier_graphics_shadow_map(),
    atlas: {
      layers,
      changed,
      all() {
        const count = exports.destrier_graphics_atlas_layers();
        return Array.from({ length: count }, (_, layer) => rowsOf(layer, 0, exports.destrier_graphics_atlas_rows(layer)))
          .filter(({ rows }) => rows > 0);
      },
    },
    clear: view(Float32Array, exports.destrier_graphics_clear(), 4),
    views: view(Float32Array, exports.destrier_graphics_views(), viewCount * GRAPHICS_VIEW_FLOATS),
    // Where an app's canvas of fixed size goes (left, top, width, height in
    // device pixels), then its size now in art pixels (it grows with
    // `canvas_grow`).
    place: exports.destrier_graphics_canvas_place
      ? Array.from(new Float64Array(buffer, exports.destrier_graphics_canvas_place(), 6))
      : [0, 0, 0, 0, 0, 0],
  };
}

// ----- A canvas's device pixels --------------------------------------------------
//
// A canvas's backing store must be exactly the device pixels the page shows
// it on, or the browser resamples (blurs) the whole canvas when it composites
// the page: on a phone whose pixel ratio is not whole (2.625, 2.75), a canvas
// 412 CSS pixels wide covers 1081.5 device pixels, which no rounding of
// `412 * 2.625` matches (issue #270). Where the browser has it (Chrome,
// Edge, Firefox), a ResizeObserver's `devicePixelContentBoxSize` tells the
// device pixels it actually gives the canvas; elsewhere (Safari, whose
// ratios are whole) the CSS size times the ratio, rounded.

function canvasPixels(canvas) {
  if (canvas.__devicePixels) return canvas.__devicePixels;
  const ratio = window.devicePixelRatio || 1;
  const box = canvas.getBoundingClientRect();
  return [
    Math.max(1, Math.round((box.width || canvas.clientWidth || 1) * ratio)),
    Math.max(1, Math.round((box.height || canvas.clientHeight || 1) * ratio)),
  ];
}

// Watches `canvas`'s device pixels, calling `changed` when they change after
// the first time; resolves once they are known (or after a short wait, if the
// browser does not tell them, as in a hidden tab).
function watchPixels(canvas, changed) {
  if (typeof ResizeObserver === "undefined") return Promise.resolve();
  return new Promise((resolve) => {
    let known = false;
    const observer = new ResizeObserver((entries) => {
      const entry = entries[entries.length - 1];
      const size = entry.devicePixelContentBoxSize?.[0];
      const css = entry.contentBoxSize?.[0];
      const ratio = window.devicePixelRatio || 1;
      const before = canvas.__devicePixels;
      // Taken when it agrees with the CSS size times the ratio, to within
      // the rounding: a browser emulating a phone's ratio (Chrome's device
      // mode) tells the device pixels of the screen it runs on instead.
      const agrees = (pixels, length) => !length || Math.abs(pixels - length * ratio) < 2;
      if (size && size.inlineSize > 0 && size.blockSize > 0 &&
        agrees(size.inlineSize, css?.inlineSize) && agrees(size.blockSize, css?.blockSize)) {
        canvas.__devicePixels = [size.inlineSize, size.blockSize];
      } else {
        delete canvas.__devicePixels;
      }
      if (!known) {
        known = true;
        resolve();
      } else if (!before || before[0] !== canvas.__devicePixels?.[0] || before[1] !== canvas.__devicePixels?.[1]) {
        changed();
      }
    });
    try {
      observer.observe(canvas, { box: "device-pixel-content-box" });
    } catch {
      // A browser without that box: rounded sizes, told by "resize".
      observer.disconnect();
      resolve();
      return;
    }
    setTimeout(() => {
      known = true;
      resolve();
    }, 100);
  });
}

// ----- Drawings in pages -----------------------------------------------------
//
// A graphics `canvas` is an element with `on:draw`: after each view, the
// page asks the program for its frame (`draw <id>`, answered with its number
// of segments) and draws it with a drawer of its own, made when the element
// first shows (WebGPU, else WebGL2). Its clicks go to the program as the
// logical point clicked. The atlas is the program's, one for all drawings:
// the rows a frame changes are copied to every drawer, and a new drawer
// starts with all of it.

const drawings = new Set();

async function startDrawing(canvas, memory, exports) {
  const state = { drawer: null, frame: null, size: "" };
  canvas.__drawing = state;
  try {
    state.drawer = (await webGpuDrawer(canvas)) || webGl2Drawer(canvas);
  } catch (problem) {
    console.error(`this browser cannot draw: ${problem.message || problem}`);
  }
  if (!state.drawer) {
    if (state.drawer === null) console.error("this browser cannot draw: it has neither WebGPU nor WebGL2");
    return;
  }
  state.memory = memory;
  state.exports = exports;
  watchPixels(canvas, () => showDrawing(canvas));
  showDrawing(canvas);
}

function showDrawing(canvas) {
  const state = canvas.__drawing;
  if (!state || !state.drawer || !state.frame) return;
  const ratio = window.devicePixelRatio || 1;
  const [across, down] = sizeOf(canvas);
  const width = across || 300;
  const height = down || 150;
  let [pixelWidth, pixelHeight] = canvas.__devicePixels || [
    Math.max(1, Math.round((canvas.clientWidth || width) * ratio)),
    Math.max(1, Math.round((canvas.clientHeight || height) * ratio)),
  ];
  // A side longer than the GPU can draw: both have fewer pixels, which the
  // browser stretches, rather than nothing being drawn.
  const share = (state.drawer.most || Infinity) / Math.max(pixelWidth, pixelHeight);
  if (share < 1) {
    pixelWidth = Math.max(1, Math.floor(pixelWidth * share));
    pixelHeight = Math.max(1, Math.floor(pixelHeight * share));
  }
  if (`${pixelWidth}x${pixelHeight}` !== state.size) {
    state.size = `${pixelWidth}x${pixelHeight}`;
    canvas.width = pixelWidth;
    canvas.height = pixelHeight;
    state.drawer.resize(pixelWidth, pixelHeight);
  }
  if (!state.drawer.draw(state.frame)) {
    // Kept for so long that its shapes are gone: made again.
    state.frame = null;
    queueMicrotask(() => canvas.__again?.());
  }
}

// Whether `canvas` shows at all (not in something hidden).
function hasBox(canvas) {
  return typeof canvas.getClientRects !== "function" || canvas.getClientRects().length > 0;
}

// The size of the box a fitted drawing fills, without its padding.
function roomOf(canvas) {
  const style = getComputedStyle(canvas);
  const pixels = (length) => parseFloat(length) || 0;
  return [
    Math.max(0, canvas.clientWidth - pixels(style.paddingLeft) - pixels(style.paddingRight)),
    Math.max(0, canvas.clientHeight - pixels(style.paddingTop) - pixels(style.paddingBottom)),
  ];
}

// Tells when a drawing gets a box or another size: one that was hidden is
// then drawn, and a fitted one again for its new size.
let drawingSizes = null;
let themeWatched = false;

// The colors of `theme()` (token_names of library/ui.dst, in its order)
// where a widgets app's drawing is, as hex: the page's style sheet knows
// whether the theme is dark, and the accent color there.
const THEME_COLORS = ["primary", "on-primary", "surface", "on-surface", "muted", "outline", "error", "accent", "card"];

function themeOf(canvas) {
  if (!(canvas.getAttribute("class") ?? "").split(" ").includes("ui-drawing")) return "";
  const style = getComputedStyle(canvas);
  return THEME_COLORS.map((name) => ` ${style.getPropertyValue(`--ui-${name}`).trim()}`).join("");
}

function drawDrawings(exports, memory, ask) {
  if (!exports.destrier_graphics_vertices) return;
  if (!drawingSizes && typeof ResizeObserver !== "undefined") {
    drawingSizes = new ResizeObserver((entries) => {
      for (const { target } of entries) target.__redraw?.();
    });
  }
  if (!themeWatched) {
    themeWatched = true;
    // The system's theme changed, and perhaps the colors drawn.
    window.matchMedia?.("(prefers-color-scheme: dark)").addEventListener?.("change", () => {
      for (const canvas of [...drawings]) canvas.__again?.();
    });
  }
  for (const canvas of [...drawings]) {
    if (!canvas.isConnected) {
      drawings.delete(canvas);
      drawingSizes?.unobserve(canvas);
      canvas.__redraw = undefined;
      if (canvas.__destrier && canvas.__destrier.number) ask(`hear -1 ${canvas.__destrier.number}\ngone`);
      continue;
    }
    if (drawingSizes && !canvas.__redraw) {
      canvas.__redraw = () => {
        const room = canvas.hasAttribute("data-fitted") ? roomOf(canvas).join(" ") : "";
        if (canvas.__waiting || room !== canvas.__room) drawOne(canvas, exports, memory, ask);
      };
      drawingSizes.observe(canvas);
    }
    canvas.__again = () => drawOne(canvas, exports, memory, ask);
    canvas.__again();
  }
}

// Asks the program for `canvas`'s frame and draws it, unless the canvas does
// not show, or shows that frame already.
function drawOne(canvas, exports, memory, ask) {
  const id = canvas.__destrier && canvas.__destrier.draw;
  if (id === undefined || !canvas.isConnected) return;
  canvas.__waiting = !hasBox(canvas);
  if (canvas.__waiting) return;
  const fitted = canvas.getAttribute("data-fitted");
  let width = 0;
  let height = 0;
  if (fitted !== null) {
    [width, height] = roomOf(canvas);
    canvas.__room = `${width} ${height}`;
    if (width === 0) return;
  }
  exports.destrier_graphics_known(canvas.__drawing?.frame ? canvas.__shown : 0, window.devicePixelRatio || 1);
  const [count, tall] = ask(`draw ${id} ${width} ${height}${themeOf(canvas)}`).split(" ").map(Number);
  if (fitted !== null) {
    canvas.__fitted = [width, tall > 0 ? tall : height];
    const wanted = `${tall}px`;
    if (fitted === "height" && canvas.style.height !== wanted) {
      canvas.style.height = wanted;
      canvas.__room = roomOf(canvas).join(" ");
    }
  }
  if (!(count >= 0)) return;
  canvas.__shown = exports.destrier_graphics_drawn();
  const frame = readFrame(exports, memory, count, true);
  for (const other of frame.atlas.changed.length > 0 ? drawings : []) {
    if (other !== canvas && other.__drawing?.drawer) {
      frame.atlas.changed.forEach(other.__drawing.drawer.upload);
    }
  }
  if (!canvas.__drawing) startDrawing(canvas, memory, exports);
  canvas.__drawing.frame = frame;
  showDrawing(canvas);
}

// A drawing's own size, in its scene's pixels (none for one of a page that
// has not drawn it yet).
function sizeOf(canvas) {
  return canvas.__fitted ??
    [Number(canvas.getAttribute("data-width")), Number(canvas.getAttribute("data-height"))];
}

// SDL's numbers of the standard mapping's buttons (index by index; 6 and 7
// are the triggers, told as axes 4 and 5).
const PAD_BUTTONS = [0, 1, 2, 3, 9, 10, -1, -1, 4, 6, 7, 8, 11, 12, 13, 14, 5];

// The gamepads (`on_gamepad`): the browser tells of them only by their
// state, read each frame while one is connected, and told as "pad" events
// as runtime/graphics.c does. `rumble` reaches them through `padRumble`.
const gamepadState = { known: [], rumble: null };

function watchGamepads(send, redraw) {
  if (typeof navigator === "undefined" || typeof navigator.getGamepads !== "function") return;
  let watching = false;
  const look = () => {
    const found = Array.from(navigator.getGamepads() || []);
    let any = false;
    let changed = false;
    for (let slot = 0; slot < Math.max(found.length, gamepadState.known.length); slot++) {
      const pad = found[slot];
      const known = gamepadState.known[slot];
      if (!pad || !pad.connected) {
        if (known) {
          gamepadState.known[slot] = null;
          send(`pad\ndisconnected\n${slot}`);
          changed = true;
        }
        continue;
      }
      any = true;
      if (!known) {
        // At rest at first: only what is already moved or pressed is told.
        gamepadState.known[slot] = { buttons: [], axes: [0, 0, 0, 0, 0, 0] };
        send(`pad\nconnected\n${slot}\n${pad.id.replace(/[\r\n]/g, " ")}`);
        changed = true;
      }
      const state = gamepadState.known[slot];
      pad.buttons.forEach((button, index) => {
        const sdl = PAD_BUTTONS[index] ?? 100 + index;
        if (index === 6 || index === 7) {
          const value = Math.round(button.value * 1000) / 1000;
          if (state.axes[index - 2] !== value) {
            state.axes[index - 2] = value;
            send(`pad\naxis\n${slot}\n${index - 2}\n${value}`);
            changed = true;
          }
          return;
        }
        if (Boolean(state.buttons[index]) !== button.pressed) {
          state.buttons[index] = button.pressed;
          send(`pad\nbutton\n${slot}\n${sdl}\n${button.pressed ? 1 : 0}`);
          changed = true;
        }
      });
      pad.axes.slice(0, 4).forEach((given, index) => {
        const value = Math.round(given * 1000) / 1000;
        if (state.axes[index] !== value) {
          state.axes[index] = value;
          send(`pad\naxis\n${slot}\n${index}\n${value}`);
          changed = true;
        }
      });
    }
    if (changed) redraw();
    if (any) requestAnimationFrame(look);
    else watching = false;
  };
  const start = () => {
    if (watching) return;
    watching = true;
    requestAnimationFrame(look);
  };
  window.addEventListener("gamepadconnected", start);
  window.addEventListener("gamepaddisconnected", start);
  gamepadState.rumble = (slot, strength, milliseconds) => {
    const pad = (navigator.getGamepads() || [])[slot];
    pad?.vibrationActuator?.playEffect?.("dual-rumble", {
      duration: milliseconds,
      strongMagnitude: strength,
      weakMagnitude: strength,
    }).catch?.(() => {});
  };
  start();
}

async function runApp(program, memory, root, settings) {
  const { instance } = program;
  const exports = instance.exports;
  const [title, , , frames, , artWidth, artHeight, , red, green, blue, , pads, most, timed] = settings.split("\n");
  // A canvas of fixed size (pixel art), or none.
  const art = Number(artWidth) > 0 && Number(artHeight) > 0
    ? { width: Number(artWidth), height: Number(artHeight), border: [Number(red), Number(green), Number(blue)] }
    : null;
  const page = root.ownerDocument || document;
  if (title) page.title = title;
  page.body.style.margin = "0";
  const canvas = page.createElement("canvas");
  canvas.style.display = "block";
  canvas.style.width = "100vw";
  canvas.style.height = "100vh";
  canvas.style.touchAction = "none";
  // Pixel art stays sharp should the browser still resample the canvas.
  if (art) canvas.style.imageRendering = "pixelated";
  canvas.tabIndex = 0;
  root.appendChild(canvas);
  let drawer;
  try {
    drawer = (await webGpuDrawer(canvas, art)) || webGl2Drawer(canvas, art);
  } catch (problem) {
    showProblem(root, `this browser cannot draw the app: ${problem.message || problem}`);
    return;
  }
  if (!drawer) {
    showProblem(root, "this browser cannot draw the app: it has neither WebGPU nor WebGL2");
    return;
  }
  let size = { width: 0, height: 0, pixelWidth: 0, pixelHeight: 0 };
  // The canvas's size in CSS pixels, unrounded (points are read against
  // it), and in device pixels.
  const resize = () => {
    const box = canvas.getBoundingClientRect();
    const width = box.width || canvas.clientWidth || 1;
    const height = box.height || canvas.clientHeight || 1;
    let [pixelWidth, pixelHeight] = canvasPixels(canvas);
    // Fewer than the device has, for an app that limits them: the browser
    // then stretches the canvas.
    if (!art && Number(most) > 0) {
      const share = Math.min(1, (Number(most) * width) / pixelWidth);
      pixelWidth = Math.max(1, Math.ceil(pixelWidth * share));
      pixelHeight = Math.max(1, Math.ceil(pixelHeight * share));
    }
    if (pixelWidth === size.pixelWidth && pixelHeight === size.pixelHeight &&
      width === size.width && height === size.height) return false;
    size = { width, height, pixelWidth, pixelHeight };
    canvas.width = pixelWidth;
    canvas.height = pixelHeight;
    drawer.resize(pixelWidth, pixelHeight);
    // Before the "start" or "resize" event: an app's canvas of fixed size
    // is placed in these device pixels.
    exports.destrier_graphics_set_pixels(pixelWidth, pixelHeight);
    return true;
  };
  const resized = () => {
    if (resize()) {
      send(`resize\n${size.width}\n${size.height}${safeInsets()}`);
      requestAnimationFrame(show);
    }
  };
  await watchPixels(canvas, () => resized());
  resize();
  const draw = (segmentCount) => drawer.draw(readFrame(exports, memory, segmentCount, false));

  let stopped = false;
  let pending = false;
  // For `App.frame_times`: how long the program worked since the last frame.
  let worked = 0;
  // The files of the next "share" request.
  let sharing = [];
  const send = (event) => {
    if (stopped) return;
    const began = timed === "1" ? performance.now() : 0;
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
    if (timed === "1") worked += performance.now() - began;
    serve();
    // (-2: the frame is the one there is already.)
    if (segmentCount < 0) return;
    const titled = cText(memory, exports.destrier_graphics_title());
    if (titled) page.title = titled;
    pending = segmentCount;
  };
  // The repeating timers of `App.every`, by milliseconds: each ticks a
  // period after its last tick was due, or a period from now when it fell
  // behind (no burst after the page was hidden).
  const periods = new Map();
  const setPeriods = (wanted) => {
    for (const [period, timer] of periods) {
      if (!wanted.includes(period)) {
        clearTimeout(timer.handle);
        periods.delete(period);
      }
    }
    for (const period of wanted) {
      if (periods.has(period)) continue;
      const timer = { due: performance.now() + period, handle: 0 };
      const tick = () => {
        if (periods.get(period) !== timer) return;
        const now = performance.now();
        timer.due = timer.due + period > now ? timer.due + period : now + period;
        timer.handle = setTimeout(tick, timer.due - now);
        send(`tick\n${period}`);
        requestAnimationFrame(show);
      };
      timer.handle = setTimeout(tick, period);
      periods.set(period, timer);
    }
  };
  // The requests of `save`, `load` and `remove` (see `graphics_requests_text`
  // in runtime/graphics.c): kept in local storage, as a page's are; what
  // `load` reads comes back as an event.
  const serve = () => {
    const length = exports.destrier_graphics_requests_length();
    if (length === 0) return;
    const bytes = new Uint8Array(memory().buffer, exports.destrier_graphics_requests_text(), length).slice();
    exports.destrier_graphics_requests_done();
    let at = 0;
    while (at < bytes.length) {
      const end = bytes.indexOf(10, at);
      if (end < 0) break;
      const [kind, number, keyLength, valueLength] = decoder.decode(bytes.subarray(at, end)).split(" ");
      const keyEnd = end + 1 + Number(keyLength);
      const key = decoder.decode(bytes.subarray(end + 1, keyEnd));
      const value = decoder.decode(bytes.subarray(keyEnd, keyEnd + Number(valueLength)));
      at = keyEnd + Number(valueLength);
      if (kind === "save") {
        const problem = saveLocal(key, value);
        if (number !== "0") {
          queueMicrotask(() => {
            send(`saved\n${number}\n${problem === "" ? 1 : `0\n${problem}`}`);
            requestAnimationFrame(show);
          });
        }
      } else if (kind === "remove") {
        removeLocal(key);
      } else if (kind === "after") {
        setTimeout(() => {
          send(`timer\n${number}`);
          requestAnimationFrame(show);
        }, Number(key));
      } else if (kind === "every") {
        setPeriods(key === "" ? [] : key.split(",").map(Number));
      } else if (kind === "clock") {
        queueMicrotask(() => {
          send(`clock\n${number}\n${Date.now()}000000`);
          requestAnimationFrame(show);
        });
      } else if (kind === "fetch") {
        // "METHOD URL", then a header a line; the body.
        const [asked, ...lines] = key.split("\n");
        const space = asked.indexOf(" ");
        const headers = {};
        for (const line of lines) {
          const colon = line.indexOf(":");
          if (colon > 0) headers[line.slice(0, colon).trim()] = line.slice(colon + 1).trim();
        }
        const method = asked.slice(0, space);
        const answer = (text) => {
          send(`fetched\n${number}\n${text}`);
          requestAnimationFrame(show);
        };
        fetch(asked.slice(space + 1), {
          method,
          headers,
          body: method === "GET" || method === "HEAD" ? undefined : value,
        }).then(
          (response) => response.text().then((body) => answer(`${response.status}\n${body}`)),
          (problem) => answer(`0\n${problem}`),
        );
      } else if (kind === "socket_open") {
        // The URL; the protocols asked for, a line each.
        socketOpen(key, value === "" ? [] : value.split("\n"), (text) => {
          send(`socket\n${number}\n${text}`);
          requestAnimationFrame(show);
        });
      } else if (kind === "socket_send") {
        socketSend(key, value);
      } else if (kind === "socket_close") {
        // The code, then the reason.
        const line = value.indexOf("\n");
        socketClose(key, Number(line < 0 ? value : value.slice(0, line)), line < 0 ? "" : value.slice(line + 1));
      } else if (kind === "open") {
        window.open(key, "_blank", "noopener");
      } else if (kind === "download") {
        const answer = (text) => {
          send(`downloaded\n${number}\n${text}`);
          requestAnimationFrame(show);
        };
        fetch(key.slice(4).trim()).then(
          (response) => response.arrayBuffer().then((buffer) => {
            let binary = "";
            const bytes = new Uint8Array(buffer);
            for (let at = 0; at < bytes.length; at += 0x8000) {
              binary += String.fromCharCode(...bytes.subarray(at, at + 0x8000));
            }
            answer(`${response.status}\n${btoa(binary)}`);
          }),
          () => answer("0\n"),
        );
      } else if (kind === "rumble") {
        const [slot, strength, milliseconds] = key.split(" ").map(Number);
        gamepadState.rumble?.(slot, Math.min(1, Math.max(0, strength)), milliseconds);
      } else if (kind === "copy") {
        copyText(key).then((copied) => {
          if (number === 0) return;
          send(`copied\n${number}\n${copied ? 1 : 0}`);
          requestAnimationFrame(show);
        });
      } else if (kind === "open_files") {
        // The extensions by ","; the value "1" for many.
        pickFiles(key === "" ? [] : key.split(","), value === "1").then((lines) => {
          send(`opened_files\n${number}\n${lines}`);
          requestAnimationFrame(show);
        });
      } else if (kind === "save_file") {
        const saved = downloadFile(key, value);
        queueMicrotask(() => {
          send(`saved_file\n${number}\n${saved ? 1 : 0}`);
          requestAnimationFrame(show);
        });
      } else if (kind === "paste") {
        const answer = (text) => {
          send(`pasted\n${number}\n${text}`);
          requestAnimationFrame(show);
        };
        const reading = navigator.clipboard?.readText?.();
        if (reading) reading.then(answer, () => answer(""));
        else queueMicrotask(() => answer(""));
      } else if (kind === "work") {
        workBeside(program, Number(number), key === "1", () => {
          send(`worked\n${number}`);
          requestAnimationFrame(show);
        });
      } else if (kind === "fullscreen" || kind === "pointer_lock") {
        const asked = kind === "fullscreen" ? fillScreen(key === "1") : lockPointer(canvas, key === "1");
        asked.then((done) => {
          send(`${kind}\n${number}\n${done ? 1 : 0}`);
          requestAnimationFrame(show);
        });
      } else if (kind === "preferences") {
        queueMicrotask(() => {
          send(`preferences\n${number}\n${preferencesText()}`);
          requestAnimationFrame(show);
        });
      } else if (kind === "persist" || kind === "persisted") {
        storageKept(kind === "persist").then((kept) => {
          send(`persisted\n${number}\n${kept ? 1 : 0}`);
          requestAnimationFrame(show);
        });
      } else if (kind === "notify") {
        // "nanoseconds\ntitle\nbody".
        const [nanoseconds, title, ...body] = value.split("\n");
        notice(key, Number(BigInt(nanoseconds) / 1000000n), title, body.join("\n"));
      } else if (kind === "unnotify") {
        unnotice(key);
      } else if (kind === "haptic") {
        haptic(key);
      } else if (kind === "share_file") {
        // "name\nkind", the bytes in base64: shared by the next "share".
        const [name, type] = key.split("\n");
        sharing.push({ name, kind: type, bytes: value });
      } else if (kind === "share") {
        share(value, key, sharing).then((what) => {
          if (number === 0) return;
          send(`shared\n${number}\n${what}`);
          requestAnimationFrame(show);
        });
        sharing = [];
      } else if (kind === "share_files") {
        queueMicrotask(() => {
          send(`share_files\n${number}\n${sharesFiles() ? 1 : 0}`);
          requestAnimationFrame(show);
        });
      } else if (kind === "save_secret") {
        saveLocal(SECRET + key, value);
      } else if (kind === "remove_secret") {
        removeLocal(SECRET + key);
      } else if (kind === "position" || kind === "photo") {
        const answer = (text) => {
          send(`${kind}\n${number}\n${text}`);
          requestAnimationFrame(show);
        };
        if (kind === "position") locate(key === "1", answer);
        else choosePhoto(key === "camera", answer);
      } else if (kind === "record") {
        recordSound((text) => {
          send(`recorded\n${number}\n${text}`);
          requestAnimationFrame(show);
        });
      } else if (kind === "stop_recording") {
        stopRecording();
      } else if (kind === "ask_push") {
        pushToken(key).then((text) => {
          send(`push_token\n${number}\n${text}`);
          requestAnimationFrame(show);
        });
      } else if (kind === "load_secret") {
        const found = loadLocal(SECRET + key);
        queueMicrotask(() => {
          send(found === null ? `loaded\n${number}\n0` : `loaded\n${number}\n1\n${found}`);
          requestAnimationFrame(show);
        });
      } else if (kind === "notifications" || kind === "ask_notifications") {
        noticesAllowed(kind === "ask_notifications").then((allowed) => {
          send(`notifications\n${number}\n${allowed ? 1 : 0}`);
          requestAnimationFrame(show);
        });
      } else if (kind === "load") {
        const found = loadLocal(key);
        queueMicrotask(() => {
          send(found === null ? `loaded\n${number}\n0` : `loaded\n${number}\n1\n${found}`);
          requestAnimationFrame(show);
        });
      }
    }
  };
  const show = () => {
    const began = timed === "1" ? performance.now() : 0;
    if (pending !== false && !stopped) {
      draw(pending);
      pending = false;
    }
    if (timed === "1" && !stopped) {
      const now = performance.now();
      exports.destrier_graphics_timed(now, worked + now - began);
      worked = 0;
    }
  };

  // The canvas fills the screen, under a phone's notch and bars too: the
  // app is told the safe area (`Size.safe`).
  const viewport = document.querySelector?.('meta[name="viewport"]');
  if (viewport && !viewport.content.includes("viewport-fit")) {
    viewport.content += ", viewport-fit=cover";
  }
  send(`start\n${size.width}\n${size.height}${safeInsets()}`);
  show();
  window.addEventListener("keydown", (happened) => {
    // Every press, repeats too, with the keys held; then the text it types.
    send(`key_press\n${pressLines(happened)}`);
    if (happened.key.length === 1 && !happened.ctrlKey && !happened.metaKey) {
      send(`text\n${happened.key}`);
    }
    if (happened.repeat) {
      requestAnimationFrame(show);
      return;
    }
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
  const lastPointers = new Map();
  const pointer = (kind) => (happened) => {
    const box = canvas.getBoundingClientRect();
    send(pointerLines(kind, happened, box, box.width || 1, box.height || 1, lastPointers));
    requestAnimationFrame(show);
  };
  const pressed = pointer("pointer_down");
  canvas.addEventListener("pointerdown", (happened) => {
    // A drag (a scroll area's) goes on outside the canvas until let go.
    if (happened.pointerId !== undefined) canvas.setPointerCapture?.(happened.pointerId);
    pressed(happened);
  });
  canvas.addEventListener("pointerup", pointer("pointer_up"));
  // The browser took the touch (or it ended oddly): let go there.
  canvas.addEventListener("pointercancel", pointer("pointer_up"));
  canvas.addEventListener("pointermove", pointer("pointer_move"));
  // In pixels (lines and pages turned into pixels); positive y scrolls down.
  canvas.addEventListener("wheel", (happened) => {
    happened.preventDefault();
    const box = canvas.getBoundingClientRect();
    const scale = happened.deltaMode === 1 ? 16 : happened.deltaMode === 2 ? size.height : 1;
    const x = happened.clientX - box.left;
    const y = happened.clientY - box.top;
    send(`wheel\n${happened.deltaX * scale}\n${happened.deltaY * scale}\n${x}\n${y}`);
    requestAnimationFrame(show);
  }, { passive: false });
  watchScreen((event) => {
    send(event);
    requestAnimationFrame(show);
  });
  if (pads === "1") watchGamepads(send, () => requestAnimationFrame(show));
  // Files dropped on the canvas (`on_drop`): "drop x y", then a line each.
  const carriesFiles = (happened) =>
    happened.dataTransfer && Array.from(happened.dataTransfer.types || []).includes("Files");
  canvas.addEventListener("dragover", (happened) => {
    if (!carriesFiles(happened)) return;
    happened.preventDefault();
    happened.dataTransfer.dropEffect = "copy";
  });
  canvas.addEventListener("drop", (happened) => {
    if (!carriesFiles(happened)) return;
    happened.preventDefault();
    const box = canvas.getBoundingClientRect();
    const x = happened.clientX - box.left;
    const y = happened.clientY - box.top;
    droppedFiles(happened).then((lines) => {
      send(`drop\n${x}\n${y}\n${lines}`);
      requestAnimationFrame(show);
    });
  });
  window.addEventListener("resize", () => resized());
  // Hidden: the tab left or the phone locked; shown again. Leaving the page
  // is hidden too (pagehide: the last moment to save on a phone).
  let hidden = false;
  let last = performance.now();
  const visibility = (shown) => {
    if (shown === !hidden) return;
    hidden = !shown;
    // The next frame's seconds start now, not when the page was hidden.
    if (shown) last = performance.now();
    send(shown ? "shown" : "hidden");
    requestAnimationFrame(show);
  };
  page.addEventListener("visibilitychange", () => visibility(page.visibilityState !== "hidden"));
  window.addEventListener("pagehide", () => visibility(false));
  window.addEventListener("pageshow", () => visibility(true));
  if (frames === "1") {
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

// ----- Sound (the `sound` module) --------------------------------------------

// Plays what the program's mixer (runtime/sound.c) gives, once the person
// has clicked or pressed a key (browsers allow sound only then). A copy of
// the program mixes on the sound's own thread (an AudioWorklet), so that a
// long `update` is never heard. Until that copy is ready, and in a browser
// without worklets, the page mixes: pieces of samples are asked for a little
// ahead of Web Audio's clock and queued one after the other, and nothing is
// asked while no sound plays.
const SOUND_PIECE = 2048;
const SOUND_AHEAD = 0.15;

function startSound(program, memory, page, sound) {
  const { exports } = program.instance;
  if (!exports.destrier_sound_mix) return;
  const Context = globalThis.AudioContext || globalThis.webkitAudioContext;
  if (!Context) return;
  let context = null;
  let queued = 0;
  // The worklet, once it mixes, and the commands of this turn for it.
  let worklet = null;
  let commands = [];
  // The next piece goes at `queued`: after a silence, a little from now, and
  // the mixer's clock (which `after` counts on) moves on by the silence.
  const catchUp = () => {
    if (queued >= context.currentTime + 0.02) return;
    const next = context.currentTime + 0.05;
    if (queued > 0) exports.destrier_sound_skip(next - queued);
    queued = next;
  };
  const pump = () => {
    if (!context || worklet || context.state !== "running") return;
    if (exports.destrier_sound_playing() === 0 && queued <= context.currentTime) return;
    catchUp();
    while (queued < context.currentTime + SOUND_AHEAD) {
      const pointer = exports.destrier_sound_mix(SOUND_PIECE);
      const samples = new Float32Array(memory().buffer, pointer, SOUND_PIECE * 2);
      const buffer = context.createBuffer(2, SOUND_PIECE, context.sampleRate);
      const left = buffer.getChannelData(0);
      const right = buffer.getChannelData(1);
      for (let at = 0; at < SOUND_PIECE; at++) {
        left[at] = samples[2 * at];
        right[at] = samples[2 * at + 1];
      }
      const source = context.createBufferSource();
      source.buffer = buffer;
      source.connect(context.destination);
      source.start(queued);
      queued += SOUND_PIECE / context.sampleRate;
    }
  };
  sound.given = (numbers, file, fileLength, name, nameLength) => {
    const asked = new DataView(memory().buffer, numbers, 80);
    if (asked.getFloat64(0, true) === 5) {
      // `sound_role`: Safari on an iPhone mutes a page's sounds with the
      // ring switch, unless it says that they are what the page is for.
      const session = globalThis.navigator?.audioSession;
      if (session) session.type = asked.getFloat64(24, true) === 1 ? "playback" : "ambient";
      return 1;
    }
    if (!worklet) {
      if (context && context.state === "running") catchUp();
      return 0;
    }
    const all = new Uint8Array(memory().buffer);
    const size = Math.max(0, fileLength);
    const bytes = new Uint8Array(80 + size + nameLength);
    bytes.set(all.subarray(numbers, numbers + 80));
    bytes.set(all.subarray(file, file + size), 80);
    bytes.set(all.subarray(name, name + nameLength), 80 + size);
    // The commands of one update start together.
    if (commands.length === 0) {
      queueMicrotask(() => {
        const given = commands;
        commands = [];
        worklet?.port.postMessage(given, given.map((each) => each.bytes.buffer));
      });
    }
    commands.push({ bytes, fileLength, nameLength });
    return 1;
  };
  const startWorklet = async () => {
    if (!context.audioWorklet || typeof AudioWorkletNode === "undefined") return;
    await context.audioWorklet.addModule(import.meta.url);
    const node = new AudioWorkletNode(context, "destrier-sound", {
      numberOfInputs: 0,
      outputChannelCount: [2],
      processorOptions: { module: program.module },
    });
    node.port.onmessage = () => {
      const kept = memoryKept(program.instance);
      node.port.postMessage({ kept, from: Math.max(queued, context.currentTime) }, [kept]);
      worklet = node;
      exports.destrier_sound_clear();
    };
    node.onprocessorerror = () => {
      node.disconnect();
      worklet = null;
    };
    node.connect(context.destination);
  };
  const begin = () => {
    if (!context) {
      try {
        context = new Context();
      } catch (problem) {
        console.error(`this browser cannot play sound: ${problem.message || problem}`);
        return;
      }
      exports.destrier_sound_rate(context.sampleRate);
      setInterval(pump, 25);
      startWorklet().catch(() => {});
    }
    if (context.state === "suspended" && page?.visibilityState !== "hidden") context.resume().then(pump, () => {});
    pump();
  };
  // Sounds wait while the page is hidden.
  page?.addEventListener?.("visibilitychange", () => {
    if (!context) return;
    if (page.visibilityState === "hidden") context.suspend();
    else context.resume().then(pump, () => {});
  });
  const target = (page && page.defaultView) || globalThis;
  for (const name of ["pointerdown", "keydown", "touchstart"]) {
    target.addEventListener(name, begin, { capture: true });
  }
}

// Time zones for the program (`Zone.local()`, `Zone.named`): a page has
// no zone files, so the browser's own database (`Intl`) gives the zone's
// name and the moments its offset changes, from 1970 to 2100, found week
// by week and then to the second.
const zoneCache = new Map();

function zoneOffsets(name) {
  let format;
  try {
    format = new Intl.DateTimeFormat("en-US", {
      timeZone: name,
      hourCycle: "h23",
      year: "numeric",
      month: "numeric",
      day: "numeric",
      hour: "numeric",
      minute: "numeric",
      second: "numeric",
    });
  } catch {
    return null;
  }
  // Seconds east of UTC at `seconds` since 1970.
  return (seconds) => {
    const parts = {};
    for (const { type, value } of format.formatToParts(new Date(seconds * 1000))) {
      parts[type] = Number(value);
    }
    const wall = Date.UTC(parts.year, parts.month - 1, parts.day, parts.hour % 24, parts.minute, parts.second);
    return Math.round(wall / 1000 - seconds);
  };
}

// [n, t1 .. tn, o0 .. on]: the offset is o0 before t1 and oi from ti on.
export function zoneChanges(name) {
  if (zoneCache.has(name)) return zoneCache.get(name);
  const offset = zoneOffsets(name);
  let changes = null;
  if (offset) {
    const start = Date.UTC(1970, 0, 1) / 1000;
    const end = Date.UTC(2100, 0, 1) / 1000;
    const week = 7 * 86400;
    const moments = [];
    const offsets = [offset(start)];
    let before = offsets[0];
    for (let at = start + week; at <= end; at += week) {
      const now = offset(at);
      if (now === before) continue;
      let low = at - week;
      let high = at;
      while (high - low > 1) {
        const middle = Math.floor((low + high) / 2);
        if (offset(middle) === before) low = middle;
        else high = middle;
      }
      moments.push(high);
      offsets.push(now);
      before = now;
    }
    changes = [moments.length, ...moments, ...offsets];
  }
  zoneCache.set(name, changes);
  return changes;
}

export function localZone() {
  try {
    return new Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC";
  } catch {
    return "UTC";
  }
}

// Text a drawing's font does not have, and emoji, drawn by the browser:
// `text_drawn` gives how many bytes its picture takes and writes its
// advance, left, top, width and height; `text_copy` writes its pixels.
function textImports(memory) {
  let context = null;
  let pixels = null;
  return {
    text_drawn(pointer, length, size, backward, into) {
      const text = decoder.decode(new Uint8Array(memory().buffer, pointer, length));
      const told = new Float64Array(memory().buffer, into, 5);
      pixels = null;
      if (typeof document === "undefined") {
        told[0] = size / 2;
        return 0;
      }
      context ??= document.createElement("canvas").getContext("2d", { willReadFrequently: true });
      const ready = () => {
        context.font = `${size}px system-ui, sans-serif`;
        context.direction = backward ? "rtl" : "ltr";
        context.textAlign = "left";
        context.fillStyle = "#fff";
      };
      ready();
      const box = context.measureText(text);
      const left = Math.floor(-box.actualBoundingBoxLeft) - 1;
      const top = Math.floor(-box.actualBoundingBoxAscent) - 1;
      const width = Math.ceil(box.actualBoundingBoxRight) + 1 - left;
      const height = Math.ceil(box.actualBoundingBoxDescent) + 1 - top;
      told[0] = box.width;
      if (!(width > 2 && height > 2 && width <= 2048 && height <= 2048)) return 0;
      context.canvas.width = width;
      context.canvas.height = height;
      ready();
      context.fillText(text, -left, -top);
      pixels = context.getImageData(0, 0, width, height).data;
      told.set([left, top, width, height], 1);
      return pixels.length;
    },
    text_copy(into) {
      new Uint8Array(memory().buffer, into, pixels.length).set(pixels);
    },
  };
}

function zoneImports(memory) {
  let found = [];
  return {
    local_zone(into, room) {
      const bytes = encoder.encode(localZone());
      if (bytes.length > room) return -1;
      new Uint8Array(memory().buffer, into, bytes.length).set(bytes);
      return bytes.length;
    },
    zone_changes(pointer, length) {
      const name = decoder.decode(new Uint8Array(memory().buffer, pointer, length));
      found = zoneChanges(name) || [];
      return found.length > 0 ? found.length : -1;
    },
    zone_copy(into) {
      new Float64Array(memory().buffer, into, found.length).set(found);
    },
  };
}

// What the program asks of the script: WASI's calls, and its own.
function programImports(memory, soundGiven) {
  const out = (fd, line) => (fd === 1 ? console.log(line) : console.error(line));
  return {
    wasi_snapshot_preview1: wasi(memory, out),
    destrier: {
      panic(pointer, length) {
        throw new Panic(decoder.decode(new Uint8Array(memory().buffer, pointer, length)));
      },
      sound_given: soundGiven,
      ...zoneImports(memory),
      ...textImports(memory),
    },
  };
}

// ----- Copies of the program: work and sound on other threads ----------------
//
// A page's program has one thread. Another copy of it can run elsewhere: the
// same module, started with a copy of the page's memory, so that every value
// and function is where it was. This script is what runs there too: in a
// Web Worker named "destrier-work" it works out what `work` asks for, in an
// AudioWorklet it mixes the sound.

// The program's memory as it is now. (Between two events: none of the
// program's functions is running.)
const memoryKept = (instance) => instance.exports.memory.buffer.slice(0);

// Makes `instance` a copy of the program that memory came from.
function memoryTaken(instance, kept) {
  const { memory } = instance.exports;
  const missing = kept.byteLength - memory.buffer.byteLength;
  if (missing > 0) memory.grow(missing / 65536);
  new Uint8Array(memory.buffer).set(new Uint8Array(kept));
}

function programCopy(module) {
  let instance;
  const memory = () => instance.exports.memory;
  instance = new WebAssembly.Instance(module, programImports(memory, () => 1));
  return instance;
}

const workers = { idle: [], count: 0, waiting: [], refused: false };

// Works out the program's work `number` in a Web Worker (at most one for each
// core; more wait) and gives the program what came of it, then calls `done`,
// which has it send the message. Without a worker, or when it fails there (a
// panic: it then shows as any other), the program works it out in `done`.
function workBeside(program, number, apart, done) {
  if (!apart || typeof Worker === "undefined" || workers.refused) {
    setTimeout(done, 0);
    return;
  }
  workers.waiting.push({ program, number, done });
  workNext();
}

function workNext() {
  while (workers.waiting.length > 0) {
    let worker = workers.idle.pop();
    if (!worker) {
      if (workers.count >= Math.max(1, globalThis.navigator?.hardwareConcurrency || 2)) return;
      try {
        worker = new Worker(import.meta.url, { type: "module", name: "destrier-work" });
      } catch {
        workers.refused = true;
        for (const { done } of workers.waiting.splice(0)) setTimeout(done, 0);
        return;
      }
      workers.count++;
    }
    const { program, number, done } = workers.waiting.shift();
    worker.onmessage = ({ data }) => {
      worker.onmessage = worker.onerror = null;
      workers.idle.push(worker);
      if (data.bytes) {
        const { exports } = program.instance;
        const pointer = exports.destrier_page_buffer(data.bytes.length);
        new Uint8Array(exports.memory.buffer, pointer, data.bytes.length).set(data.bytes);
        exports.destrier_work_answer(number, pointer, data.bytes.length);
      }
      done();
      workNext();
    };
    // The worker did not start (a page's security policy may refuse it).
    worker.onerror = (problem) => {
      problem.preventDefault?.();
      worker.onmessage = worker.onerror = null;
      worker.terminate();
      workers.count--;
      workers.refused = true;
      done();
      for (const { done: next } of workers.waiting.splice(0)) setTimeout(next, 0);
    };
    const kept = memoryKept(program.instance);
    worker.postMessage({ module: program.module, kept, number }, [kept]);
  }
}

if (typeof document === "undefined" && globalThis.name === "destrier-work") {
  globalThis.onmessage = ({ data: { module, kept, number } }) => {
    let bytes = null;
    try {
      const instance = programCopy(module);
      memoryTaken(instance, kept);
      const { exports } = instance;
      const pointer = exports.destrier_work_run(number);
      if (pointer) bytes = new Uint8Array(exports.memory.buffer, pointer, exports.destrier_work_length()).slice();
    } catch {
      // The page finds the same problem, and shows it.
    }
    globalThis.postMessage({ bytes }, bytes ? [bytes.buffer] : []);
  };
}

// The mixer in the sound's own thread. It starts silent; the page then
// hands it its memory, whose sounds go on from the time `from` of the
// context's clock, and each command given after that.
if (typeof registerProcessor === "function") {
  registerProcessor("destrier-sound", class extends AudioWorkletProcessor {
    constructor({ processorOptions }) {
      super();
      this.instance = programCopy(processorOptions.module);
      this.from = Infinity;
      this.port.onmessage = ({ data }) => {
        if (data.kept) {
          memoryTaken(this.instance, data.kept);
          this.from = data.from;
          return;
        }
        const { exports } = this.instance;
        for (const { bytes, fileLength, nameLength } of data) {
          const pointer = exports.destrier_page_buffer(bytes.length);
          new Uint8Array(exports.memory.buffer, pointer, bytes.length).set(bytes);
          exports.destrier_sound_do(pointer, fileLength, nameLength);
        }
      };
      this.port.postMessage("ready");
    }

    process(inputs, [[left, right]]) {
      const start = Math.max(0, Math.round((this.from - currentTime) * sampleRate));
      const frames = left.length - start;
      if (!(frames > 0)) return true;
      const { exports } = this.instance;
      const pointer = exports.destrier_sound_mix(frames);
      const samples = new Float32Array(exports.memory.buffer, pointer, frames * 2);
      for (let at = 0; at < frames; at++) {
        left[start + at] = samples[2 * at];
        right[start + at] = samples[2 * at + 1];
      }
      return true;
    }
  });
}

// ----- What was done before the program ran ---------------------------------------------
//
// A page's ready-made HTML can be typed in and clicked before its program is
// here. What was typed goes in the program's own fields, telling it as typing
// does, and the clicks (kept by runtime/early.js, written in the page) are
// made again on its own buttons.

// Where `element` is in `root`, and what it is, to find the one the program
// makes in its place.
function placeOf(root, element) {
  const steps = [];
  for (let node = element; node !== root; node = node.parentNode) {
    if (!node?.parentNode) return null;
    steps.unshift(elementsOf(node.parentNode).indexOf(node));
  }
  return { steps, like: likeness(element) };
}

function elementsOf(node) {
  return Array.from(node.childNodes).filter((child) => child.localName);
}

function likeness(element) {
  return JSON.stringify([element.localName, ...["id", "name", "type"].map((name) => element.getAttribute(name))]);
}

function elementAt(root, { steps, like }) {
  let node = root;
  for (const step of steps) node = node && elementsOf(node)[step];
  return node && node !== root && likeness(node) === like ? node : null;
}

// What someone changed in a field: null when it is as the page was sent.
function changeOf(field) {
  const type = (field.getAttribute("type") || "").toLowerCase();
  if (field.localName === "select") {
    const all = options(field);
    const sent = all.map((option) => option.defaultSelected);
    // With none marked, a list that shows one choice shows its first.
    if (!field.multiple && !sent.includes(true)) sent[0] = true;
    if (all.every((option, index) => option.selected === sent[index])) return null;
    return { chosen: all.map((option) => option.selected) };
  }
  if (type === "checkbox" || type === "radio") {
    return field.checked === field.defaultChecked ? null : { checked: field.checked };
  }
  if (["file", "hidden", "button", "submit", "reset", "image"].includes(type)) return null;
  // (A browser writes values its own way, "3" for a slider sent with "3.0",
  // so the value is compared with that of a copy nobody touched.)
  const sent = field.cloneNode();
  sent.value = field.defaultValue;
  return field.value === sent.value ? null : { value: field.value };
}

function changeField(field, { chosen, checked, value }) {
  if (checked !== undefined) {
    // (A click is what tells the program.)
    if (field.checked !== checked) field.click();
    return;
  }
  if (chosen) options(field).forEach((option, index) => (option.selected = chosen[index] === true));
  else field.value = value;
  for (const name of ["input", "change"]) field.dispatchEvent(new Event(name, { bubbles: true }));
}

// Reads what was done to the ready-made page in `root`, before it goes.
// Gives a function that does it again, once the program's view is there.
function earlyWork(root) {
  const early = globalThis.destrierEarly;
  early?.stop();
  globalThis.destrierEarly = undefined;
  if (typeof root.querySelectorAll !== "function") return () => {};
  const fields = [];
  for (const field of root.querySelectorAll("input, select, textarea")) {
    const change = changeOf(field);
    const place = change && placeOf(root, field);
    if (place) fields.push({ place, change });
  }
  const happened = [];
  for (const { type, target } of early?.happened ?? []) {
    const place = placeOf(root, target);
    if (place) happened.push({ type, place, text: target.textContent });
  }
  const active = document.activeElement;
  const focused = active && active !== root && root.contains?.(active) ? placeOf(root, active) : null;
  // (Fields such as an email's have no selection to read.)
  const selection = focused && active.selectionStart != null ? [active.selectionStart, active.selectionEnd] : null;
  return () => {
    for (const { place, change } of fields) {
      const field = elementAt(root, place);
      if (field && !field.disabled) changeField(field, change);
    }
    const field = focused && elementAt(root, focused);
    if (field) {
      field.focus({ preventScroll: true });
      if (selection) field.setSelectionRange?.(...selection);
    }
    for (const { type, place, text } of happened) {
      // Not on a button that says something else by now: the program's view
      // may differ from the page that was sent.
      const element = elementAt(root, place);
      if (!element || (type === "click" && element.textContent !== text)) continue;
      if (type === "submit") element.requestSubmit();
      else if (element.click) element.click();
      else element.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }));
    }
  };
}

// Loads the program from `url` and runs it in `root` (an element, emptied).
// Gives a function that sends an event by hand (for tests).
export async function run(url, root) {
  siteUrl = new URL(".", new URL(url, globalThis.location?.href)).href;
  let instance;
  const memory = () => instance.exports.memory;
  // Where the program's sound commands go (`startSound`).
  const sound = { given: null };
  const imports = programImports(memory, (...command) => (sound.given ? sound.given(...command) : 0));
  const response = fetch(url);
  const compiled =
    WebAssembly.instantiateStreaming && typeof Response !== "undefined"
      ? await WebAssembly.instantiateStreaming(response, imports).catch(async () =>
          WebAssembly.instantiate(await (await fetch(url)).arrayBuffer(), imports),
        )
      : await WebAssembly.instantiate(await (await response).arrayBuffer(), imports);
  instance = compiled.instance;
  const program = { module: compiled.module, instance };
  startSound(program, memory, root.ownerDocument, sound);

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
  const doAgain = earlyWork(root);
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
  // The program's answer to `event`.
  const ask = (event) => {
    const exports = instance.exports;
    const data = encoder.encode(event);
    const pointer = exports.destrier_page_buffer(data.length);
    new Uint8Array(memory().buffer, pointer, data.length).set(data);
    const at = exports.destrier_page_event(pointer, data.length);
    const length = exports.destrier_page_answer_length();
    return decoder.decode(new Uint8Array(memory().buffer, at, length));
  };
  const answer = (event) => {
    let text;
    try {
      text = ask(event);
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
    // (No view: it is the one shown, only its drawings are drawn again.)
    if (reply.view !== null) {
      patch(root, root.firstChild, shown, reply.view, send);
      shown = reply.view;
      fitCanvas(root);
      // (Some browsers leave the focus on a button turned off, and tell no
      // key pressed there.)
      const left = lastOnBoard?.element;
      if (left?.disabled && left === document.activeElement) left.blur?.();
      focusDialog(root);
    }
    if (drawings.size > 0) {
      try {
        drawDrawings(instance.exports, memory, ask);
      } catch (problem) {
        const message = problem instanceof Panic ? `panic: ${problem.message}` : String(problem);
        console.error(message);
        showProblem(root, message);
      }
      frameDrawings(send);
    }
    for (const command of reply.run) perform(command, send, replay, program);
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
    await runApp(program, memory, root, settings);
    return send;
  }
  followLinks(root, send);
  watchScreen(send);
  if (typeof document.addEventListener === "function") {
    closeMenus(root);
    keepTabInDialogs(root);
    moveLists(root);
    moveOnBoards(root);
    listenForDrawingKeys(root, send);
  }
  // Files dropped beside the page's drop zones (`on_drop`) are not opened
  // by the browser in place of the page: they go to the view's outermost
  // element when it takes them (a widgets app's `on_drop`), as keys do.
  if (typeof document.addEventListener === "function") {
    for (const name of ["dragover", "drop"]) {
      document.addEventListener(name, (happened) => {
        if (!happened.dataTransfer || !Array.from(happened.dataTransfer.types || []).includes("Files")) return;
        happened.preventDefault();
        const first = root.firstElementChild;
        if (name !== "drop" || !first || !first.__destrier || first.__destrier.drop === undefined) return;
        const id = first.__destrier.drop;
        droppedFiles(happened).then((lines) => send(`event ${id}\n${lines}`));
      });
    }
  }
  // Keys pressed when nothing has the focus go to the view's outermost
  // element, when it listens for them (`on_key`). A menu item's shortcut
  // clicks it, wherever the focus is.
  if (typeof document.addEventListener === "function") document.addEventListener("keydown", (happened) => {
    if (chooseShortcut(root, happened)) return;
    if (happened.target !== document.body && happened.target !== document.documentElement) return;
    const first = root.firstElementChild;
    if (!first || !first.__destrier || first.__destrier.keydown === undefined) return;
    if (first.hasAttribute("data-key-presses")) {
      pressForApp(first, happened, send);
      return;
    }
    const key = keyName(happened);
    if (keysStopped(first, key)) happened.preventDefault();
    send(`event ${first.__destrier.keydown}\n${key}`);
  });
  // (The origin of a file's page is "null".)
  const origin = location.origin === "null" ? "" : location.origin ?? "";
  send(`start\n${programUrl(new URL(location.href))}\n${origin}`);
  watchPush((text) => send(`push\n${text}`));
  if (location.hash.length > 1) scrollFor(new URL(location.href));
  // The replayed answers arrive as microtasks of this task; after them,
  // fetches go to the network.
  if (replay.size === 0) {
    doAgain();
  } else {
    setTimeout(() => {
      replay.clear();
      doAgain();
    }, 0);
  }
  return send;
}
