// What happens to a page's ready-made HTML before its program runs: clicks
// and forms sent, kept for destrier.js (`earlyWork`) to do them again. It is
// written in the page itself, before anything is loaded.
(() => {
  const happened = [];
  const note = (event) => {
    const target = event.target;
    if (!document.getElementById("app")?.contains(target)) return;
    if (event.type === "submit") {
      // A form with an address of its own is sent there, as without a program.
      if (target.hasAttribute("action")) return;
      event.preventDefault();
      const last = happened[happened.length - 1];
      // (The click on its button is kept, and sends it again.)
      if (last?.type === "click" && event.submitter?.contains(last.target)) return;
    } else if (target.closest("a[href], label, select, textarea, input:not([type=button], [type=submit], [type=image])")) {
      // Links work by themselves, and fields are read as they are.
      return;
    }
    happened.push({ type: event.type, target });
  };
  const names = ["click", "submit"];
  for (const name of names) addEventListener(name, note, true);
  globalThis.destrierEarly = {
    happened,
    stop() {
      for (const name of names) removeEventListener(name, note, true);
    },
  };
})();
