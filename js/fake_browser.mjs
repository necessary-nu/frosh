// One tab's session history, as client navigation sees it: through the
// Navigation API, or through click, submit and popstate events without it.
import { attributeOf, readDom } from "./own_markup.js";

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

/** The comments below `root`, as `document.createTreeWalker` finds them. */
export function createTreeWalker(root) {
  const below = (node) => (readDom(node, "childNodes") ?? node.childNodes ?? []).flatMap((child) => [child, ...below(child)]);
  const comments = below(root).filter((node) => node.nodeType === 8);
  return {
    currentNode: root,
    nextNode() {
      const [node] = comments.splice(0, 1);
      if (node) this.currentNode = node;
      return node ?? null;
    },
  };
}

/** Gives `node` members that it inherits, as elements in a browser have all of theirs. */
export function inherit(members, node = {}) {
  const prototype = Object.create(Object.getPrototypeOf(node), Object.getOwnPropertyDescriptors(members));
  return Object.setPrototypeOf(node, prototype);
}

export const element = (tagName, attrs = {}, childNodes = []) =>
  inherit({
    nodeType: 1,
    tagName,
    childNodes,
    parentElement: null,
    getAttribute: (name) => attrs[name] ?? null,
    setAttribute() {},
    removeAttribute() {},
    querySelectorAll: () => [],
    closest(selector) {
      const tags = selector.toUpperCase().split(/\W+/);
      return tags.includes(tagName) && (!selector.includes("[href]") || attrs.href) ? this : null;
    },
  });

/** A document with `members`, and nothing to find in it unless they say so. */
export function fakeDocument(members) {
  let focused = null;
  const empty = {
    nodeType: 9,
    createTreeWalker,
    getElementById: () => null,
    querySelector: () => null,
    querySelectorAll: () => [],
    get activeElement() {
      return focused;
    },
    set activeElement(el) {
      focused = el;
    },
  };
  return inherit(members, inherit(empty));
}

/** The same document with an image for every member, named after it. */
export function withNamedImages(doc) {
  const twin = Object.create(Object.getPrototypeOf(doc));
  for (let from = doc; from !== Object.prototype; from = Object.getPrototypeOf(from)) {
    for (const name of Object.getOwnPropertyNames(from)) {
      Object.defineProperty(twin, name, { value: element("IMG", { name }), configurable: true });
    }
  }
  return twin;
}

/**
 * A browser on /cart, a page with client navigation and a region named "main".
 * Its document has none of what a swap needs, so one that should not happen fails.
 */
export function openPage(navigationApi, respond) {
  const markers = ["frosh-partial:main:replace", "/frosh-partial"];
  const body = element("BODY", { "f-client-nav": "true" }, markers.map((data) => ({ nodeType: 8, data })));
  const listeners = [];
  const doc = fakeDocument({
    body,
    documentElement: element("HTML"),
    childNodes: [body],
    addEventListener: (type, run) => listeners.push([type, run]),
    dispatch: (type, event) => listeners.filter(([on]) => on === type).forEach(([, run]) => run(event)),
  });
  return createBrowser(doc, { url: "/cart", navigationApi, respond });
}

export function createBrowser(doc, { url, respond, onScroll, navigationApi = true, ...hooks }) {
  const entries = [{ url: new URL(url, ORIGIN).href, state: null, historyState: null }];
  let index = 0;
  let ongoing = null;
  let formData = null;
  const requests = [];
  const pageLoads = [];
  const errors = [];
  const focus = () => {
    doc.activeElement = doc.body;
  };
  inherit({ focus }, doc.body);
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
    const controller = (ongoing = new AbortController());
    const { signal } = controller;
    const target = { url: init.destination.url, navigationType: init.navigationType };
    let options = null;
    // The browser scrolls once the handler is done, unless that did it before.
    let hasScrolled = false;
    const scroll = () => {
      if (hasScrolled) throw new DOMException("Already scrolled", "InvalidStateError");
      hasScrolled = true;
      onScroll?.("by the browser");
    };
    for (const listener of listeners.get("navigate")) {
      listener({
        canIntercept: true,
        hashChange: false,
        downloadRequest: null,
        formData: null,
        sourceElement: null,
        signal,
        scroll,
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
      if (!hasScrolled) scroll();
    } catch (err) {
      if (!signal.aborted) errors.push(err);
      controller.abort(err);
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
        const from = current().url;
        const url = absolute(to);
        if (url.includes("#") && isHashChange(from, url)) {
          commit({ url, state: current().state, historyState: null }, "push");
          return arrive(from);
        }
        const destination = { url, sameDocument: false };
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
        const url = to === undefined ? current().url : absolute(to);
        void navigate({ navigationType: "replace", destination: { url, sameDocument: true } }, (at) => {
          Object.assign(current(), { url: at, historyState: state });
        });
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
    async click(link, init = {}) {
      const prevented = dispatch("click", { target: link, ...init }) || init.defaultPrevented;
      const href = link.getAttribute("href");
      const opensHere = !(init.button || init.metaKey || init.ctrlKey || init.shiftKey || init.altKey);
      if (!prevented && opensHere && href !== null) {
        const downloadRequest = link.getAttribute("download");
        await follow(new URL(absolute(href)), { sourceElement: link, downloadRequest });
      }
      await settle();
    },
    async submit(form, { submitter = null, data = new FormData(), defaultPrevented = false } = {}) {
      formData = data;
      const attr = (name) => submitter?.getAttribute(`form${name}`) ?? attributeOf(form, name);
      const opensHere = attr("method")?.toLowerCase() !== "dialog" && !defaultPrevented;
      if (!dispatch("submit", { target: form, submitter, defaultPrevented }) && opensHere) {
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
