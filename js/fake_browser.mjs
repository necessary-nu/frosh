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

/** The body of an answer to a `Frosh-Partial` request, as the server writes it. */
export const partialResponse = (...parts) =>
  parts.map((part) => `${part}<!--frosh-part-0123456789abcdef-->`).join("");

export function createBrowser(doc, { url, respond, onScroll, navigationApi = true, ...hooks }) {
  const entries = [{ url: new URL(url, ORIGIN).href, state: null, historyState: null }];
  let index = 0;
  let ongoing = null;
  let formData = null;
  const requests = [];
  const pageLoads = [];
  const errors = [];
  doc.getElementById ??= () => null;
  doc.querySelector ??= () => null;
  doc.body.focus ??= () => {
    doc.activeElement = doc.body;
  };
  const listeners = new Map(
    ["navigate", "popstate", "hashchange"].map((type) => [type, new Set()]),
  );
  const current = () => entries[index];
  const absolute = (raw) => new URL(raw, current().url).href;
  const relative = (href) => href.replace(ORIGIN, "");
  const isHashChange = (from, to) => from !== to && from.split("#")[0] === to.split("#")[0];
  const arrive = (from) => {
    for (const listener of listeners.get("popstate")) listener({ state: current().historyState });
    if (!isHashChange(from, current().url)) return;
    for (const listener of listeners.get("hashchange")) listener({});
  };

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
        scroll: () => onScroll?.("by the browser"),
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
    FormData: function FormData() {
      return formData;
    },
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
    scrollX: 0,
    scrollY: 0,
    scrollTo({ left, top }) {
      env.scrollX = left;
      env.scrollY = top;
      onScroll?.(top);
    },
    async fetch(target, init) {
      const url = absolute(target);
      requests.push(`${init.method} ${relative(url)}`);
      const resp = await respond(relative(url), init);
      if (!resp.url) Object.defineProperty(resp, "url", { value: url });
      return resp;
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

  // What the browser does with a link or form that no listener took over.
  const follow = async (url, init) => {
    const from = current().url;
    if (url.hash && isHashChange(from, url.href)) {
      // The Navigation API carries the state on to a fragment, history does not.
      commit({ url: url.href, state: current().state, historyState: null }, "push");
      return arrive(from);
    }
    const destination = { url: url.href, sameDocument: false, getState: () => undefined };
    const navigationType = !init.formData && url.href === from ? "replace" : "push";
    await navigate({ navigationType, destination, ...init }, (at, target) => {
      if (target) commit({ url: at, state: target.state, historyState: null }, target.navigationType);
      else pageLoads.push(relative(at));
    });
  };

  return {
    env,
    requests,
    pageLoads,
    errors,
    address: () => relative(current().url),
    entryCount: () => entries.length,
    async click(link) {
      const prevented = dispatch("click", { target: link });
      const href = link.getAttribute("href");
      if (!prevented && href !== null) await follow(new URL(absolute(href)), { sourceElement: link });
      await settle();
    },
    async submit(form, { submitter = null, data = new FormData() } = {}) {
      formData = data;
      const attr = (name) => submitter?.getAttribute(`form${name}`) ?? form.getAttribute(name);
      if (!dispatch("submit", { target: form, submitter })) {
        const url = new URL(absolute(attr("action") ?? ""));
        const isPost = attr("method")?.toLowerCase() === "post";
        if (!isPost) url.search = String(new URLSearchParams(data)).replaceAll("%0A", "%0D%0A");
        await follow(url, { sourceElement: submitter ?? form, formData: isPost ? data : null });
      }
      await settle();
    },
    async traverse(delta) {
      const to = index + delta;
      const { url: destUrl, state } = entries[to];
      const destination = { url: destUrl, sameDocument: true, getState: () => state };
      const from = current().url;
      const hashChange = isHashChange(from, destUrl);
      await navigate({ navigationType: "traverse", destination, hashChange }, () => {
        index = to;
      });
      arrive(from);
      await settle();
    },
  };
}
