// Reloads the page once the app can show something newer. An app adds it to its
// pages only while `frosh dev` runs it.
(() => {
  // An image with a name can be `document.hidden`, for one.
  const read = (name) => Reflect.get(Document.prototype, name, document);
  const { version } = read("currentScript").dataset;
  const reloadedFor = `frosh-live-reload:${location.href}`;
  let events;
  let retry;
  let delay = 100;

  const connect = () => {
    clearTimeout(retry);
    events?.close();
    // A browser keeps six connections to an HTTP/1.1 server and this one stays
    // open, so background tabs must not hold on to theirs.
    if (read("hidden")) return;
    events = new EventSource("/_frosh/live-reload");
    events.onmessage = ({ data }) => {
      delay = 100;
      // A page out of a cache still has the version it was stored with.
      if (data === version || sessionStorage.getItem(reloadedFor) === data) return;
      sessionStorage.setItem(reloadedFor, data);
      location.reload();
    };
    // While the server restarts, some browsers give up at the first refusal.
    events.onerror = () => {
      events.close();
      retry = setTimeout(connect, delay);
      delay = Math.min(delay * 1.5, 2000);
    };
  };

  read("addEventListener").call(document, "visibilitychange", connect);
  connect();
})();
