// One tab's session history, as client navigation sees it: through the
// Navigation API, or through click, submit and popstate events without it.
const ORIGIN = "https://app.example";

export function htmlResponse(html, { url, ...init } = {}) {
  const resp = new Response(html, {
    headers: { "content-type": "text/html; charset=utf-8" },
    ...init,
  });
  if (url) {
    Object.defineProperty(resp, "url", { value: new URL(url, ORIGIN).href });
    Object.defineProperty(resp, "redirected", { value: true });
  }
  return resp;
}

export function createBrowser(doc, { url, respond, navigationApi = true, ...hooks }) {
  const entries = [{ url: new URL(url, ORIGIN).href, state: null, historyState: null }];
  let index = 0;
  let ongoing = null;
  const requests = [];
  const pageLoads = [];
  const errors = [];
  const listeners = new Map([["navigate", new Set()], ["popstate", new Set()]]);
  const current = () => entries[index];
  const absolute = (raw) => new URL(raw, current().url).href;
  const relative = (href) => href.replace(ORIGIN, "");

  const commit = (entry, navigationType) => {
    if (navigationType === "push") {
      entries.splice(index + 1);
      entries.push(entry);
      index += 1;
    } else {
      entries[index] = entry;
    }
  };

  // Answers whether a listener intercepted the navigation, once it is over.
  const navigate = async (init, onCommit) => {
    if (!navigationApi) return onCommit(init.destination.url) ?? false;
    ongoing?.abort(new DOMException("A newer navigation started", "AbortError"));
    const { signal } = (ongoing = new AbortController());
    const target = { url: init.destination.url, navigationType: init.navigationType };
    let options = null;
    for (const listener of listeners.get("navigate")) {
      listener({
        canIntercept: true,
        hashChange: false,
        downloadRequest: null,
        formData: null,
        sourceElement: null,
        signal,
        ...init,
        intercept: (given) => {
          options = given;
        },
      });
    }
    if (!options) {
      onCommit(target.url);
      return false;
    }
    try {
      await options.precommitHandler?.({
        redirect: (to, { state, history } = {}) => {
          target.url = absolute(to);
          target.state = state;
          target.navigationType = history ?? target.navigationType;
        },
      });
      signal.throwIfAborted();
      onCommit(target.url, target);
      await options.handler?.();
    } catch (err) {
      if (!signal.aborted) errors.push(err);
    }
    return true;
  };

  const env = {
    document: doc,
    ...hooks,
    location: {
      origin: ORIGIN,
      get href() {
        return current().url;
      },
      assign(to) {
        const destination = { url: absolute(to), sameDocument: false };
        void navigate({ navigationType: "push", destination }, (at) => {
          pageLoads.push(relative(at));
        });
      },
      reload() {
        const destination = { url: current().url, sameDocument: false };
        void navigate({ navigationType: "reload", destination }, () => {
          pageLoads.push("reload");
        });
      },
    },
    history: {
      get state() {
        return current().historyState;
      },
      pushState(state, _title, to) {
        const destination = { url: absolute(to), sameDocument: true };
        void navigate({ navigationType: "push", destination }, (at) => {
          commit({ url: at, state: null, historyState: state }, "push");
        });
      },
      replaceState(state, _title, to) {
        const { url: from } = current();
        current().historyState = state;
        current().url = to === undefined ? from : absolute(to);
      },
    },
    async fetch(target, init) {
      requests.push(`${init.method} ${relative(absolute(target))}`);
      return respond(relative(absolute(target)), init);
    },
    addEventListener: (type, listener) => listeners.get(type)?.add(listener),
    removeEventListener: (type, listener) => listeners.get(type)?.delete(listener),
  };
  if (navigationApi) {
    env.NavigationPrecommitController = function NavigationPrecommitController() {};
    env.navigation = {
      get currentEntry() {
        const entry = current();
        return { url: entry.url, getState: () => entry.state };
      },
      updateCurrentEntry({ state }) {
        current().state = state;
      },
      addEventListener: env.addEventListener,
      removeEventListener: env.removeEventListener,
    };
  }

  const settle = () => new Promise((resolve) => setTimeout(resolve, 0));
  const dispatch = (type, event) => {
    let prevented = false;
    doc.dispatch(type, { ...event, preventDefault: () => (prevented = true) });
    return prevented;
  };

  return {
    env,
    requests,
    pageLoads,
    errors,
    address: () => relative(current().url),
    async click(link) {
      const prevented = dispatch("click", { target: link });
      if (!prevented) {
        const destination = { url: absolute(link.getAttribute("href")), sameDocument: false };
        await navigate({ navigationType: "push", destination, sourceElement: link }, (at, target) => {
          if (target) commit({ url: at, state: target.state, historyState: null }, target.navigationType);
          else pageLoads.push(relative(at));
        });
      }
      await settle();
    },
    async submit(form, { method = "GET", data = new FormData() } = {}) {
      const prevented = dispatch("submit", { target: form, submitter: null });
      if (!prevented) {
        const destination = { url: absolute(form.getAttribute("action")), sameDocument: false };
        const init = {
          navigationType: "push",
          destination,
          sourceElement: form,
          formData: method === "POST" ? data : null,
        };
        await navigate(init, (at, target) => {
          if (target) commit({ url: at, state: target.state, historyState: null }, target.navigationType);
          else pageLoads.push(relative(at));
        });
      }
      await settle();
    },
    async traverse(delta) {
      const to = index + delta;
      const { url: destUrl, state } = entries[to];
      const destination = { url: destUrl, sameDocument: true, getState: () => state };
      await navigate({ navigationType: "traverse", destination }, () => {
        index = to;
      });
      for (const listener of listeners.get("popstate")) listener({ state: current().historyState });
      await settle();
    },
  };
}
