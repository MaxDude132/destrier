// A page's `Worker` on Node's threads, for page.mjs and app.mjs: the script it
// runs finds its name, `postMessage` and `onmessage` where a browser's does.
import { Worker as Thread, isMainThread, parentPort, workerData } from "node:worker_threads";

export const workersMade = [];

export class PageWorker {
  constructor(url, { name }) {
    workersMade.push(name);
    this.thread = new Thread(new URL(import.meta.url), { workerData: { pageWorker: name, url: String(url) } });
    this.thread.on("message", (data) => this.onmessage?.({ data }));
    this.thread.on("error", (error) => this.onerror?.(error));
    this.thread.unref();
  }

  postMessage(data, moved) {
    this.thread.postMessage(data, moved);
  }

  terminate() {
    this.thread.terminate();
  }
}

if (!isMainThread && workerData?.pageWorker) {
  globalThis.name = workerData.pageWorker;
  globalThis.postMessage = (data, moved) => parentPort.postMessage(data, moved);
  await import(workerData.url);
  parentPort.on("message", (data) => globalThis.onmessage({ data }));
}
