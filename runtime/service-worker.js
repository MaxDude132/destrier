// The service worker of a page built by `dst build --target web`, or served
// by its server: a script the browser keeps and runs apart from the page.
// It shows the page without a network (`[web] offline = true` in
// destrier.toml), and the notifications the server's `push` module sends.
// `src/offline.rs` writes `VERSION`, `FILES` and `SHELL` before it.

const site = self.registration.scope;
const FILES_KEPT = `destrier files ${VERSION} ${site}`;
const PAGES_KEPT = `destrier pages ${site}`;
const files = new Set(FILES.map((file) => new URL(file, site).href));

self.addEventListener("install", (event) => {
  self.skipWaiting();
  if (FILES.length === 0) return;
  // From the network, not from what the browser kept of an older build.
  const fresh = [...files].map((file) => new Request(file, { cache: "reload" }));
  event.waitUntil(caches.open(FILES_KEPT).then((kept) => kept.addAll(fresh)));
});

self.addEventListener("activate", (event) => {
  const keep = FILES.length === 0 ? [] : [FILES_KEPT, PAGES_KEPT];
  event.waitUntil(
    (async () => {
      for (const name of await caches.keys()) {
        if (name.startsWith("destrier ") && name.endsWith(` ${site}`) && !keep.includes(name)) {
          await caches.delete(name);
        }
      }
      await self.clients.claim();
    })(),
  );
});

if (FILES.length > 0) {
  self.addEventListener("fetch", (event) => {
    const { request } = event;
    if (request.method !== "GET") return;
    if (request.mode === "navigate" && request.url.startsWith(site)) {
      event.respondWith(visit(request));
    } else if (files.has(request.url)) {
      event.respondWith(file(request));
    }
    // Anything else (what the page fetches) goes to the network as usual.
  });
}

async function file(request) {
  const kept = await caches.open(FILES_KEPT);
  return (await kept.match(request.url)) ?? fetch(request);
}

// A page of the site: from the network, kept for when there is none; then
// as it was last seen, or the page without content, which shows its URL's
// view by itself.
async function visit(request) {
  try {
    const answer = await fetch(request);
    const kind = answer.headers.get("content-type") ?? "";
    const control = answer.headers.get("cache-control") ?? "";
    if (answer.ok && kind.startsWith("text/html") && !/no-store|private/.test(control)) {
      const kept = await caches.open(PAGES_KEPT);
      await kept.put(request.url, answer.clone()).catch(() => {});
    }
    return answer;
  } catch {
    const kept = await caches.open(PAGES_KEPT);
    return (
      (await kept.match(request.url)) ??
      new Response(SHELL.replaceAll("\u0001", site), {
        headers: { "content-type": "text/html; charset=utf-8" },
      })
    );
  }
}

// ----- Notifications ----------------------------------------------------------

async function windows() {
  const all = await self.clients.matchAll({ type: "window", includeUncontrolled: true });
  return all.filter((client) => client.url.startsWith(site));
}

self.addEventListener("push", (event) => {
  const text = event.data?.text() ?? "{}";
  let sent = {};
  try {
    sent = JSON.parse(text);
  } catch {
    // (Not from the `push` module.)
    sent = { body: text };
  }
  event.waitUntil(
    (async () => {
      // With the page in front, it shows what came as it wants (`on_push`).
      const front = (await windows()).filter((client) => client.visibilityState === "visible");
      if (front.length > 0) {
        for (const client of front) client.postMessage({ destrier: "push", opened: false, text });
        return;
      }
      if (sent.badge !== undefined) await self.navigator.setAppBadge?.(sent.badge).catch(() => {});
      const options = { body: sent.body ?? "", data: text, silent: sent.sound === false };
      if (ICON !== "") options.icon = new URL(ICON, site).href;
      if (sent.group) Object.assign(options, { tag: sent.group, renotify: !options.silent });
      await self.registration.showNotification(sent.title || TITLE, options);
    })(),
  );
});

self.addEventListener("notificationclick", (event) => {
  event.notification.close();
  event.waitUntil(
    (async () => {
      let [client] = await windows();
      if (client) await client.focus().catch(() => {});
      else client = await self.clients.openWindow(site);
      client?.postMessage({ destrier: "push", opened: true, text: event.notification.data });
    })(),
  );
});
