(() => {
  const send = window.__zodeIpc;
  if (!send) return;
  delete window.__zodeIpc;
  // Only the main frame is listened to.
  if (window !== window.top) return;
  // Taken before any script of the page, which could replace it and read what
  // is posted.
  const text = String;
  Object.defineProperty(window, "ipc", {
    value: Object.freeze({
      postMessage: (message) => {
        const posted = text(message);
        // No reader takes more.
        if (posted.length <= 256 * 1024) send(posted);
      },
    }),
  });
})();
