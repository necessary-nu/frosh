const PARTIAL_OPEN_RE = /<!--frosh-partial:([^:>]+):(replace|append|prepend)-->/g;
const PARTIAL_CLOSE = "<!--/frosh-partial-->";

function createIndicator() {
  let active = false;
  const listeners = new Set();
  return {
    get value() {
      return active;
    },
    set value(next) {
      const boolVal = Boolean(next);
      if (active === boolVal) return;
      active = boolVal;
      for (const fn of listeners) fn(active);
    },
    subscribe(fn) {
      listeners.add(fn);
      return () => listeners.delete(fn);
    },
  };
}

// [spec:frosh:req:partials.indicator-and-active-links]
export const _froshIndicator = createIndicator();

function closestBoolAttr(el, attr) {
  for (let cur = el; cur; cur = cur.parentElement || null) {
    if (typeof cur.getAttribute === "function") {
      const val = cur.getAttribute(attr);
      if (val !== null && val !== undefined) return val !== "false";
    }
  }
  return false;
}

export const isClientNavEnabled = (el) => closestBoolAttr(el, "f-client-nav");
export const isViewTransitionEnabled = (el) => closestBoolAttr(el, "f-view-transition");

export function normalizePathname(raw) {
  let input = String(raw || "");
  if (input.startsWith("http://") || input.startsWith("https://")) {
    try {
      input = new URL(input).pathname;
    } catch {
      // fall through to manual parsing
    }
  }
  const withoutQuery = input.split("#")[0].split("?")[0];
  if (!withoutQuery || withoutQuery === "/") return "/";
  const trimmed = withoutQuery.replace(/\/+$/, "");
  return trimmed ? (trimmed.startsWith("/") ? trimmed : `/${trimmed}`) : "/";
}

const NON_LOCAL_HREF_RE = /^(?:#|\/\/|\/\\|\\|[a-z][a-z0-9+.-]*:)/i;
const isLocalHref = (href) => {
  if (typeof href !== "string") return false;
  const trimmed = href.trim();
  return Boolean(trimmed) && !NON_LOCAL_HREF_RE.test(trimmed);
};

function isSameOriginUrl(raw, env) {
  if (typeof raw !== "string") return false;
  const trimmed = raw.trim();
  if (!trimmed || trimmed.startsWith("//") || trimmed.startsWith("/\\") || trimmed.startsWith("\\")) {
    return false;
  }
  if (!NON_LOCAL_HREF_RE.test(trimmed)) return true;
  const origin = env?.location?.origin;
  if (origin && /^https?:\/\//i.test(trimmed)) {
    try {
      return new URL(trimmed).origin === origin;
    } catch {
      return false;
    }
  }
  return false;
}

// [spec:frosh:req:partials.indicator-and-active-links]
// [spec:frosh:req:partials.ancestor-aria-current]
export function updateActiveLinks(doc, currentUrlPath) {
  const current = normalizePathname(currentUrlPath);
  const links = doc.querySelectorAll("a[href]");
  for (const link of links) {
    const href = link.getAttribute("href");
    if (!isLocalHref(href)) continue;
    const target = normalizePathname(href);
    link.removeAttribute("data-current");
    link.removeAttribute("data-ancestor");
    link.removeAttribute("aria-current");
    if (target === current) {
      link.setAttribute("data-current", "true");
      link.setAttribute("aria-current", "page");
    } else if (
      target === "/" ? current !== "/" : current.startsWith(`${target}/`)
    ) {
      link.setAttribute("data-ancestor", "true");
      link.setAttribute("aria-current", "true");
    }
  }
}

export function computeHeadKey(el) {
  const tag = (el.tagName || "").toLowerCase();
  if (tag === "title") return "title";
  const key = el.getAttribute("data-frosh-key") || el.getAttribute("key");
  if (key) return `key:${key}`;
  const id = el.getAttribute("id");
  if (id) return `id:${id}`;
  if (tag === "meta") {
    const name = el.getAttribute("name");
    if (name) return `meta:name:${name.toLowerCase()}`;
    const prop = el.getAttribute("property");
    if (prop) return `meta:property:${prop.toLowerCase()}`;
    const pragma = el.getAttribute("http-equiv")?.toLowerCase();
    // Every policy in the page applies, so one does not stand in for another.
    if (pragma && pragma !== "content-security-policy") return `meta:http-equiv:${pragma}`;
  }
  if (tag === "link") {
    const rel = el.getAttribute("rel");
    if (rel && rel.toLowerCase() === "canonical") return "link:canonical";
  }
  return null;
}

// [spec:frosh:req:partials.swap-modes-and-head+3]
export function parsePartialResponse(html) {
  let headDelta = "";
  let state = null;
  let stateJson = null;

  const headMatch = html.match(
    /<template data-frosh-head-delta="true">([\s\S]*?)<\/template>/,
  );
  if (headMatch) headDelta = headMatch[1];

  const stateMatch = html.match(
    /<script id="__FROSH_STATE__" type="application\/json">([\s\S]*?)<\/script>/,
  );
  if (stateMatch) {
    try {
      state = JSON.parse(stateMatch[1]);
      stateJson = stateMatch[1];
    } catch {
      // a response whose state is unreadable has no islands to boot
    }
  }

  const regions = [];
  PARTIAL_OPEN_RE.lastIndex = 0;
  let match;
  while ((match = PARTIAL_OPEN_RE.exec(html)) !== null) {
    const name = match[1];
    const mode = match[2];
    const innerStart = match.index + match[0].length;
    let depth = 1;
    let scan = innerStart;
    let closeIdx = -1;
    while (depth > 0 && scan < html.length) {
      const nextOpen = html.indexOf("<!--frosh-partial:", scan);
      const nextClose = html.indexOf(PARTIAL_CLOSE, scan);
      if (nextClose === -1) break;
      if (nextOpen !== -1 && nextOpen < nextClose) {
        depth += 1;
        const endComment = html.indexOf("-->", nextOpen);
        scan = endComment === -1 ? html.length : endComment + 3;
      } else {
        depth -= 1;
        if (depth === 0) closeIdx = nextClose;
        scan = nextClose + PARTIAL_CLOSE.length;
      }
    }
    if (closeIdx !== -1) {
      regions.push({
        name,
        mode,
        html: html.slice(innerStart, closeIdx),
      });
      PARTIAL_OPEN_RE.lastIndex = closeIdx + PARTIAL_CLOSE.length;
    }
  }

  // Parsing rounds integers beyond 2^53, so WASM needs the text itself.
  return { headDelta, regions, state, stateJson };
}

// A nonce belongs to one response, and the browser hides it once it is in the page.
function isSameElement(a, b) {
  const [left, right] = [a, b].map((el) => {
    const copy = el.cloneNode(true);
    copy.removeAttribute("nonce");
    return copy;
  });
  return left.isEqualNode(right);
}

function applyHeadDelta(doc, headDeltaHtml, parseFragment, isFragment) {
  if (!doc.head) return;
  const parseElements = (html) => parseFragment(doc, html).filter((node) => node.nodeType === 1);
  const incoming = parseElements(headDeltaHtml);
  const shellTitle = globalThis.__froshShellTitle;
  if (!isFragment && shellTitle && !incoming.some((el) => computeHeadKey(el) === "title")) {
    incoming.push(...parseElements(shellTitle));
  }

  const present = [...doc.head.children];
  // A page's own elements come after the shell's, so the last one is the page's.
  const presentByKey = new Map(present.map((el) => [computeHeadKey(el), el]));
  for (const el of incoming) {
    const key = computeHeadKey(el);
    const existing = key
      ? presentByKey.get(key)
      : present.find((other) => computeHeadKey(other) === null && isSameElement(other, el));
    // Putting an equal stylesheet or script back would load it again.
    if (existing && isSameElement(existing, el)) continue;
    if (existing) doc.head.replaceChild(el, existing);
    else doc.head.appendChild(el);
    if (key) presentByKey.set(key, el);
    else present.push(el);
  }
}

const ANY_ISLAND = "[data-frosh-island], [data-frosh-js-island]";

function isAnyIsland(el) {
  return Boolean(el.getAttribute("data-frosh-island") || el.getAttribute("data-frosh-js-island"));
}

function collectIslands(nodes) {
  const islands = [];
  for (const node of nodes) {
    if (node.nodeType !== 1) continue;
    if (isAnyIsland(node)) islands.push(node);
    islands.push(...node.querySelectorAll(ANY_ISLAND));
  }
  return islands;
}

function isMounted(island) {
  return (
    island.getAttribute("data-frosh-hydrated") === "1" ||
    island.getAttribute("data-frosh-js-hydrated") === "1"
  );
}

// A key tells instances of one component apart. Two components may share one.
function islandIdentity(island) {
  const key = island.getAttribute("data-frosh-key");
  if (!key) return null;
  return JSON.stringify([
    island.getAttribute("data-frosh-island"),
    island.getAttribute("data-frosh-js-island"),
    island.getAttribute("data-frosh-js-export") ?? "default",
    key,
  ]);
}

function isWithin(node, containers) {
  for (let cur = node; cur; cur = cur.parentNode) {
    if (containers.has(cur)) return true;
  }
  return false;
}

// [spec:frosh:req:partials.island-reconciliation+1]
export function reconcileIslands(oldNodes, incomingNodes, hooks = {}) {
  const oldIslands = collectIslands(oldNodes);
  const liveByIdentity = new Map();
  for (const island of oldIslands) {
    const identity = isMounted(island) ? islandIdentity(island) : null;
    if (identity && !liveByIdentity.has(identity)) liveByIdentity.set(identity, island);
  }

  const replacements = new Map();
  for (const island of collectIslands(incomingNodes)) {
    const identity = islandIdentity(island);
    const live = liveByIdentity.get(identity);
    if (!live || isWithin(island, replacements)) continue;
    liveByIdentity.delete(identity);
    replacements.set(island, live);
    island.parentNode?.replaceChild(live, island);
  }

  const preserved = new Set(replacements.values());
  for (const oldIsland of oldIslands) {
    if (isWithin(oldIsland, preserved)) continue;
    if (typeof oldIsland.__froshCleanup === "function") {
      try {
        oldIsland.__froshCleanup();
      } catch {
        // isolate cleanup errors during swap
      }
      oldIsland.__froshCleanup = null;
    }
    if (typeof hooks.unmountIsland === "function") {
      hooks.unmountIsland(oldIsland);
    }
  }

  return {
    incomingNodes: incomingNodes.map((node) => replacements.get(node) ?? node),
    preserved,
  };
}

function findPartialRanges(doc) {
  const ranges = new Map();
  const stack = [];
  const handleComment = (node) => {
    const data = node.data || node.nodeValue || "";
    if (data.startsWith("frosh-partial:")) {
      const [name, mode] = data.slice("frosh-partial:".length).split(":");
      stack.push({ name, mode, start: node });
    } else if (data === "/frosh-partial" && stack.length > 0) {
      const entry = stack.pop();
      ranges.set(entry.name, {
        name: entry.name,
        mode: entry.mode,
        start: entry.start,
        end: node,
      });
    }
  };

  const root = doc.body || doc;
  if (typeof doc.createTreeWalker === "function") {
    const walker = doc.createTreeWalker(root, 128);
    let cur;
    while ((cur = walker.nextNode()) !== null) {
      handleComment(cur);
    }
    return ranges;
  }

  const visit = (node) => {
    if (node.nodeType === 8) {
      handleComment(node);
    }
    const children = node.childNodes;
    if (children) {
      for (let i = 0; i < children.length; i += 1) visit(children[i]);
    }
  };
  visit(root);
  return ranges;
}

function nodesBetween(startComment, endComment) {
  const list = [];
  let cur = startComment.nextSibling;
  while (cur && cur !== endComment) {
    list.push(cur);
    cur = cur.nextSibling;
  }
  return list;
}

function defaultParseFragment(doc, html) {
  const tpl = doc.createElement("template");
  tpl.innerHTML = html;
  return [...tpl.content.childNodes];
}

function containsWasmIsland(node) {
  if (!node || node.nodeType !== 1) return false;
  if (typeof node.getAttribute === "function" && node.getAttribute("data-frosh-island") !== null) {
    return true;
  }
  if (typeof node.querySelector === "function") {
    return node.querySelector("[data-frosh-island]") !== null;
  }
  if (typeof node.querySelectorAll === "function") {
    return node.querySelectorAll("[data-frosh-island]").length > 0;
  }
  return false;
}

function defaultBootWasmIslands(nodes, _state, stateJson) {
  if (typeof globalThis.__froshHydrateRoot !== "function") return;
  const targets = nodes.filter((node) => node.isConnected && containsWasmIsland(node));
  if (targets.length === 0) return;

  const byParent = new Map();
  for (const node of targets) {
    const parent = node.parentNode && node.parentNode.nodeType === 1 ? node.parentNode : null;
    const group = byParent.get(parent);
    if (group) group.push(node);
    else byParent.set(parent, [node]);
  }

  for (const [parent, group] of byParent) {
    if (parent && group.length > 1) {
      globalThis.__froshHydrateRoot(parent, stateJson);
    } else {
      for (const node of group) {
        globalThis.__froshHydrateRoot(node, stateJson);
      }
    }
  }
}

// Every response numbers its islands from 0, and the first hydration pairs all
// islands in the document with the state of the page load. An island swapped
// in before that goes without its id until then. So does a JS island in its
// slot, which hydration replaces with a copy from the slot's template.
function withholdIslandIds(nodes) {
  const withheld = [];
  for (const island of collectIslands(nodes)) {
    const isWasm = island.getAttribute("data-frosh-island") !== null;
    if (!isWasm && !island.parentElement?.closest("[data-frosh-island]")) continue;
    const attr = isWasm ? "data-frosh-id" : "data-frosh-js-id";
    const id = island.getAttribute(attr);
    if (id === null) continue;
    withheld.push([island, attr, id]);
    island.removeAttribute(attr);
  }
  return () => {
    for (const [island, attr, id] of withheld) island.setAttribute(attr, id);
  };
}

function awaitsWasm() {
  return (
    typeof globalThis.__froshHydrateRoot !== "function" &&
    Boolean(globalThis.__froshWasm || globalThis.__froshLoadWasm)
  );
}

let lastDeferredBoot = Promise.resolve();

function bootOnceWasmLoads(boot) {
  const loading = globalThis.__froshWasm ?? globalThis.__froshLoadWasm();
  lastDeferredBoot = lastDeferredBoot
    .catch(() => {})
    .then(() => loading)
    .finally(boot);
}

function replaceSlotTemplates(doc, html, parseFragment) {
  const slotMatches = html.match(/<template data-frosh-slot="\d+">[\s\S]*?<\/template>/g);
  if (!slotMatches || !doc.body) return;
  const existingSlots = new Map();
  for (const existing of doc.body.children) {
    if (existing.tagName?.toLowerCase() === "template") {
      const id = existing.getAttribute("data-frosh-slot");
      if (id !== null) existingSlots.set(id, existing);
    }
  }
  for (const tplHtml of slotMatches) {
    const nodes = parseFragment(doc, tplHtml);
    for (const n of nodes) {
      const slotId = n.nodeType === 1 ? n.getAttribute("data-frosh-slot") : null;
      if (slotId !== null) {
        const prev = existingSlots.get(slotId);
        if (prev && prev.parentNode === doc.body) {
          doc.body.removeChild(prev);
        }
        existingSlots.set(slotId, n);
      }
      doc.body.appendChild(n);
    }
  }
}

// [spec:frosh:req:partials.swap-modes-and-head+3]
export function applyPartialResponse(doc, html, options = {}, { isFragment = false } = {}) {
  const parseFragment = options.parseFragment || defaultParseFragment;
  const parsed = parsePartialResponse(html);
  applyHeadDelta(doc, parsed.headDelta, parseFragment, isFragment);

  const ranges = findPartialRanges(doc);
  const bootedContainers = [];

  for (const region of parsed.regions) {
    const range = ranges.get(region.name);
    if (!range || !range.start.parentNode) continue;
    const parent = range.start.parentNode;
    const incomingNodes = parseFragment(doc, region.html);

    if (region.mode === "replace") {
      const existingNodes = nodesBetween(range.start, range.end);
      const { incomingNodes: reconciled } = reconcileIslands(
        existingNodes,
        incomingNodes,
        options,
      );
      for (const oldNode of existingNodes) {
        if (oldNode.parentNode === parent) parent.removeChild(oldNode);
      }
      for (const node of reconciled) {
        parent.insertBefore(node, range.end);
      }
      bootedContainers.push(...reconciled);
    } else if (region.mode === "append") {
      for (const node of incomingNodes) {
        parent.insertBefore(node, range.end);
      }
      bootedContainers.push(...incomingNodes);
    } else if (region.mode === "prepend") {
      const anchor = range.start.nextSibling;
      for (const node of incomingNodes) {
        parent.insertBefore(node, anchor);
      }
      bootedContainers.push(...incomingNodes);
    }
  }

  const { state, stateJson } = parsed;
  ensureSignalHub(options.env).replace(state?.signals || {}, stateJson ?? "{}");
  const bootJs = () => {
    if (!state?.js_islands?.length) return;
    void hydrateJsIslands(bootedContainers, state, options.jsManifest || null, options);
  };
  const bootWasm = () => {
    replaceSlotTemplates(doc, html, parseFragment);
    if (!state?.islands?.length) return;
    (options.bootIslands || defaultBootWasmIslands)(bootedContainers, state, stateJson);
    // Hydration fills slots in microtasks of its own, one per level of nesting.
    setTimeout(bootJs, 0);
  };

  if (state?.islands?.length && !options.bootIslands && awaitsWasm()) {
    const restoreIds = withholdIslandIds(bootedContainers);
    bootOnceWasmLoads(() => {
      restoreIds();
      bootWasm();
    });
  } else {
    bootWasm();
  }
  bootJs();
  return parsed;
}

// The body a browser would send for `formData`: urlencoded, unless the form
// asks for multipart. A server that parses the one does not parse the other.
function formBody(formData, form, submitter) {
  const enctype = submitter?.getAttribute?.("formenctype") || form?.getAttribute?.("enctype") || "";
  if (enctype.toLowerCase() === "multipart/form-data") return formData;
  const pairs = new URLSearchParams();
  for (const [name, value] of formData) {
    pairs.append(name, typeof value === "string" ? value : value.name);
  }
  return pairs;
}

function hasRegionFor(doc, html) {
  const ranges = findPartialRanges(doc);
  return parsePartialResponse(html).regions.some((region) => ranges.has(region.name));
}

// Put `address` on the current history entry. The Navigation API announces
// this too, and `settlingAddress` tells its listener not to swap for it.
let settlingAddress = false;
function settleAddress(env, address) {
  if (typeof env.history?.replaceState !== "function") return;
  settlingAddress = true;
  try {
    env.history.replaceState({ frosh: true }, "", address);
  } finally {
    settlingAddress = false;
  }
}

// Show an answer that cannot be swapped in, an error or one with no region
// for this page, as the browser would have: load where a GET ended, and put a POST's own answer on screen,
// because loading it again would send the form twice.
function leavePage(env, { method, address, html, isHtml, skipHistory }) {
  if (method === "GET") {
    if (!skipHistory) {
      env.location?.assign?.(address);
      return;
    }
    // The browser is on the new entry already. A reload loads it even when
    // its address differs from the old one's by a fragment alone.
    settleAddress(env, address);
    env.location?.reload?.();
    return;
  }
  const doc = env.document;
  if (!doc?.body || typeof env.DOMParser !== "function") return;
  const page = new env.DOMParser().parseFromString(isHtml ? html : "", "text/html");
  if (!isHtml) {
    const pre = page.createElement("pre");
    pre.textContent = html;
    page.body.appendChild(pre);
  }
  doc.replaceChild(doc.adoptNode(page.documentElement), doc.documentElement);
}

// [spec:frosh:req:partials.f-partial-and-transitions]
// [spec:frosh:req:partials.landing]
export async function performPartialNavigation(env, requestSpec) {
  const { document: doc, fetch: fetchFn, history } = env;
  const fetchUrl = requestSpec.partialUrl || requestSpec.targetUrl;
  const targetUrl = requestSpec.targetUrl;
  if (!isSameOriginUrl(fetchUrl, env) || !isSameOriginUrl(targetUrl, env)) {
    return null;
  }
  const method = (requestSpec.method || "GET").toUpperCase();
  const useTransition = Boolean(requestSpec.viewTransition);

  _froshIndicator.value = true;
  if (doc.documentElement) {
    doc.documentElement.setAttribute("data-frosh-loading", "true");
  }

  try {
    const headers = { ...(requestSpec.headers || {}), "Frosh-Partial": "true" };
    const fetchInit = { method, headers };
    if (requestSpec.signal) fetchInit.signal = requestSpec.signal;
    if (requestSpec.body !== undefined && method !== "GET" && method !== "HEAD") {
      fetchInit.body = requestSpec.body;
    }
    let resp;
    try {
      resp = await fetchFn.call(env, fetchUrl, fetchInit);
    } catch (error) {
      // A redirect to another origin that fetch may not follow ends here too:
      // the browser itself can.
      if (method !== "GET" || requestSpec.signal?.aborted) throw error;
      leavePage(env, { method, address: targetUrl, skipHistory: requestSpec.skipHistory });
      return null;
    }
    if (!resp) return resp;
    // Where a redirect led is the page's address, and what a GET falls back to.
    const redirectedTo = resp.redirected && !requestSpec.partialUrl ? resp.url : "";
    const address = redirectedTo || targetUrl;
    if (resp.url && env?.location?.origin && !isSameOriginUrl(resp.url, env)) {
      if (method === "GET") {
        leavePage(env, { method, address: targetUrl, skipHistory: requestSpec.skipHistory });
      }
      return resp;
    }
    const isHtml = /^text\/html\b/i.test(resp.headers?.get?.("content-type") ?? "text/html");
    const html = await resp.text();
    if (requestSpec.signal?.aborted) return resp;
    if (resp.ok === false || !isHtml || !hasRegionFor(doc, html)) {
      leavePage(env, {
        method: redirectedTo ? "GET" : method,
        address,
        html,
        isHtml,
        skipHistory: requestSpec.skipHistory,
      });
      return resp;
    }

    const commitSwap = () => {
      applyPartialResponse(doc, html, env, { isFragment: Boolean(requestSpec.partialUrl) });
      if (!requestSpec.skipHistory && history && typeof history.pushState === "function") {
        history.pushState({ frosh: true }, "", address);
      } else if (redirectedTo) {
        settleAddress(env, address);
      }
      updateActiveLinks(doc, address);
    };

    if (useTransition && typeof doc.startViewTransition === "function") {
      await doc.startViewTransition(commitSwap);
    } else {
      commitSwap();
    }
    return resp;
  } finally {
    _froshIndicator.value = false;
    if (doc.documentElement) {
      doc.documentElement.removeAttribute("data-frosh-loading");
    }
  }
}

// A traversal has no source element to read `f-client-nav` from, so the
// history entry decides it: frosh swaps back to an entry it made, or to the
// entry of a page load that opted into client navigation anywhere. An entry
// other code pushed stays that code's to restore.
function isFroshEntry(state) {
  return Boolean(state) && typeof state === "object" && state.frosh === true;
}

function withFroshMark(state) {
  if (state === null || state === undefined) return { frosh: true };
  if (typeof state === "object" && !Array.isArray(state)) return { ...state, frosh: true };
  return null;
}

function opensClientNav(doc) {
  if (isClientNavEnabled(doc.body)) return true;
  const optedIn =
    typeof doc.querySelectorAll === "function" ? doc.querySelectorAll("[f-client-nav]") : [];
  for (const el of optedIn) {
    if (isClientNavEnabled(el)) return true;
  }
  return false;
}

// [spec:frosh:req:partials.client-nav]
export function installClientNav(env = globalThis) {
  const doc = env.document;
  if (!doc) return () => {};

  const cleanups = [];
  const clientNavOnLoad = opensClientNav(doc);

  if (env.navigation && typeof env.navigation.addEventListener === "function") {
    const nav = env.navigation;
    const markCurrentEntry = () => {
      const state = withFroshMark(nav.currentEntry?.getState?.());
      if (state && typeof nav.updateCurrentEntry === "function") {
        nav.updateCurrentEntry({ state });
      }
    };
    if (clientNavOnLoad) markCurrentEntry();
    const onNavigate = (event) => {
      if (settlingAddress) return;
      if (!event.canIntercept || event.hashChange || event.downloadRequest) return;
      if (event.navigationType === "reload") return;
      if (event.navigationType === "traverse") {
        if (!isFroshEntry(event.destination?.getState?.())) return;
        const targetUrl = event.destination.url;
        event.intercept({
          handler: () =>
            performPartialNavigation(env, {
              targetUrl,
              method: "GET",
              skipHistory: true,
              signal: event.signal,
              viewTransition: isViewTransitionEnabled(doc.body),
            }),
        });
        return;
      }
      const sourceEl = event.sourceElement || doc.body;
      if (!isClientNavEnabled(sourceEl)) return;
      const targetUrl = event.destination?.url || "";
      const partialUrl =
        typeof sourceEl?.getAttribute === "function"
          ? sourceEl.getAttribute("f-partial")
          : null;
      if (partialUrl && !isSameOriginUrl(partialUrl, env)) return;
      if (!isSameOriginUrl(targetUrl, env)) return;
      const viewTransition = isViewTransitionEnabled(sourceEl);
      const form = sourceEl?.form || sourceEl;
      event.intercept({
        async handler() {
          markCurrentEntry();
          await performPartialNavigation(env, {
            targetUrl,
            partialUrl: partialUrl || undefined,
            method: event.formData ? "POST" : "GET",
            body: event.formData ? formBody(event.formData, form, sourceEl) : undefined,
            viewTransition,
            skipHistory: true,
            signal: event.signal,
          });
        },
      });
    };
    nav.addEventListener("navigate", onNavigate);
    cleanups.push(() => nav.removeEventListener("navigate", onNavigate));
    return () => cleanups.forEach((fn) => fn());
  }

  const history = env.history;
  if (clientNavOnLoad && history && typeof history.replaceState === "function") {
    const state = withFroshMark(history.state);
    if (state) history.replaceState(state, "");
  }

  const onClick = (event) => {
    if (event.defaultPrevented || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) {
      return;
    }
    if (event.button) return;
    const link = event.target?.closest ? event.target.closest("a[href]") : null;
    if (!link || !isClientNavEnabled(link)) return;
    const href = link.getAttribute("href");
    const partialUrl = link.getAttribute("f-partial") || undefined;
    if (!isLocalHref(href) || link.getAttribute("target") === "_blank") return;
    if (link.getAttribute("download") !== null && link.getAttribute("download") !== undefined) return;
    if (partialUrl && !isLocalHref(partialUrl)) return;
    event.preventDefault();
    performPartialNavigation(env, {
      targetUrl: href,
      partialUrl,
      method: "GET",
      viewTransition: isViewTransitionEnabled(link),
    });
  };

  const onSubmit = (event) => {
    const form = event.target;
    if (event.defaultPrevented || !form || !isClientNavEnabled(form)) return;
    const action = form.getAttribute("action") || env.location?.pathname || "/";
    const partialUrl = form.getAttribute("f-partial") || undefined;
    if (!isLocalHref(action) || (partialUrl && !isLocalHref(partialUrl))) return;
    event.preventDefault();
    const method = (form.getAttribute("method") || "GET").toUpperCase();
    const sent = formBody(new env.FormData(form, event.submitter), form, event.submitter);
    const body = method === "GET" ? undefined : sent;
    const targetUrl = method === "GET" ? `${action.split("?")[0]}?${sent}` : action;
    performPartialNavigation(env, {
      targetUrl,
      partialUrl,
      method,
      body,
      viewTransition: isViewTransitionEnabled(form),
    });
  };

  const onPopState = (event) => {
    if (!isFroshEntry(event?.state)) return;
    const targetUrl = `${env.location?.pathname || "/"}${env.location?.search || ""}`;
    performPartialNavigation(env, {
      targetUrl,
      method: "GET",
      skipHistory: true,
      viewTransition: isViewTransitionEnabled(doc.body),
    });
  };

  doc.addEventListener("click", onClick);
  doc.addEventListener("submit", onSubmit);
  env.addEventListener?.("popstate", onPopState);
  cleanups.push(
    () => doc.removeEventListener("click", onClick),
    () => doc.removeEventListener("submit", onSubmit),
    () => env.removeEventListener?.("popstate", onPopState),
  );
  return () => cleanups.forEach((fn) => fn());
}

function createSignalHub(env = globalThis) {
  // WASM leaves the signals it changed here while no hub exists yet.
  const values = env.__froshSignalValues ?? new Map();
  const listeners = new Map();

  const notifyLocal = (id, value) => {
    const subs = listeners.get(id);
    if (!subs) return;
    for (const fn of [...subs]) {
      try {
        fn(value);
      } catch (err) {
        // The write may come from a navigation, which has islands left to boot.
        console.error(err);
      }
    }
  };

  // A page may start WASM long after its first JS island. It takes the page
  // states held here, which are kept as text because parsing one would round
  // large integers.
  const holdForWasm = (ids, stateText) => {
    const held = (env.__froshHeldSignals ??= new Map());
    for (const id of ids) {
      held.delete(id);
      held.set(id, stateText);
    }
  };

  const hub = {
    seed(signalsObj) {
      if (!signalsObj || typeof signalsObj !== "object") return;
      for (const [id, val] of Object.entries(signalsObj)) {
        if (!values.has(id)) {
          values.set(id, val);
        }
      }
    },
    get(id) {
      return values.get(id);
    },
    set(id, value) {
      values.set(id, value);
      notifyLocal(id, value);
      if (typeof env.__froshWasmWriteSignal === "function") {
        env.__froshWasmWriteSignal(id, JSON.stringify(value));
      } else {
        holdForWasm([id], JSON.stringify({ signals: { [id]: value } }));
      }
    },
    // [spec:frosh:req:partials.signal-values]
    replace(signals, stateText) {
      const changed = Object.entries(signals).filter(
        ([id, value]) => JSON.stringify(values.get(id)) !== JSON.stringify(value),
      );
      for (const [id, value] of changed) values.set(id, value);
      if (typeof env.__froshWasmReplaceSignals === "function") {
        env.__froshWasmReplaceSignals(stateText);
      } else {
        holdForWasm(Object.keys(signals), stateText);
      }
      // A listener may write a signal, and WASM must take that as the newer value.
      for (const [id, value] of changed) notifyLocal(id, value);
    },
    notifyFromWasm(id, value) {
      values.set(id, value);
      notifyLocal(id, value);
    },
    subscribe(id, fn) {
      if (!listeners.has(id)) listeners.set(id, new Set());
      const subs = listeners.get(id);
      subs.add(fn);
      return () => subs.delete(fn);
    },
    ref(signalRefOrId) {
      const id =
        typeof signalRefOrId === "string"
          ? signalRefOrId
          : signalRefOrId && typeof signalRefOrId.$frosh_signal === "string"
            ? signalRefOrId.$frosh_signal
            : null;
      if (!id) return null;
      return {
        id,
        get: () => hub.get(id),
        set: (value) => hub.set(id, value),
        subscribe: (fn) => hub.subscribe(id, fn),
      };
    },
    resolveProps(value) {
      if (Array.isArray(value)) return value.map((item) => hub.resolveProps(item));
      if (!value || typeof value !== "object") return value;
      if (typeof value.$frosh_signal === "string") return hub.ref(value);
      const out = {};
      for (const [k, v] of Object.entries(value)) {
        if (k === "__proto__" || k === "constructor" || k === "prototype") continue;
        out[k] = hub.resolveProps(v);
      }
      return out;
    },
  };
  return hub;
}

// [spec:frosh:req:islands.js-island]
export function ensureSignalHub(env = globalThis) {
  if (!env.__froshSignals) {
    env.__froshSignals = createSignalHub(env);
  }
  return env.__froshSignals;
}

const jsModuleCache = new Map();

function readDocumentFroshState(root) {
  if (!root || typeof root.getElementById !== "function") return null;
  const script = root.getElementById("__FROSH_STATE__");
  if (!script) return null;
  const raw = script.textContent || "";
  if (!raw.trim()) return null;
  try {
    return JSON.parse(raw);
  } catch {
    return null;
  }
}

const DIRECT_MODULE_URL_RE = /^(?:\/(?!\/|\\)|\.\.?\/)/;

function resolveJsIslandUrl(moduleName, manifest, env) {
  if (typeof moduleName !== "string" || !moduleName) return null;
  if (manifest && Object.hasOwn(manifest, moduleName) && typeof manifest[moduleName] === "string") {
    return manifest[moduleName];
  }
  const globalManifest = env?.__froshJsManifest;
  if (
    globalManifest &&
    Object.hasOwn(globalManifest, moduleName) &&
    typeof globalManifest[moduleName] === "string"
  ) {
    return globalManifest[moduleName];
  }
  return DIRECT_MODULE_URL_RE.test(moduleName) ? moduleName : null;
}

function collectJsIslandElements(root) {
  const roots = Array.isArray(root) ? root : [root];
  const found = [];
  for (const item of roots) {
    if (!item) continue;
    if (
      item.nodeType === 1 &&
      item.getAttribute("data-frosh-js-island") &&
      item.getAttribute("data-frosh-js-id") !== null
    ) {
      found.push(item);
    }
    if (typeof item.querySelectorAll === "function") {
      found.push(...item.querySelectorAll("[data-frosh-js-island][data-frosh-js-id]"));
    }
  }
  return found;
}

function loadJsIslandModule(url, importer, useCache, inflight) {
  if (inflight.has(url)) return inflight.get(url);
  let modPromise = useCache ? jsModuleCache.get(url) : null;
  if (!modPromise) {
    modPromise = Promise.resolve().then(() => importer(url));
    if (useCache) {
      jsModuleCache.set(url, modPromise);
      modPromise.catch(() => {
        if (jsModuleCache.get(url) === modPromise) jsModuleCache.delete(url);
      });
    }
  }
  inflight.set(url, modPromise);
  return modPromise;
}

// [spec:frosh:req:islands.js-island]
export async function hydrateJsIslands(root, state = null, manifest = null, options = {}) {
  const env = options.env || globalThis;
  const effectiveState = state || readDocumentFroshState(root) || {};
  const hub = ensureSignalHub(env);
  if (effectiveState.signals) hub.seed(effectiveState.signals);

  const instances = Array.isArray(effectiveState.js_islands) ? effectiveState.js_islands : [];
  if (instances.length === 0) return 0;

  const byId = new Map(instances.map((item) => [Number(item.id), item]));
  const importer = options.importer || ((url) => import(url));
  const useCache = !options.importer;
  const pending = [];
  const inflight = new Map();

  for (const el of collectJsIslandElements(root)) {
    const hydrateState = el.getAttribute("data-frosh-js-hydrated");
    if (hydrateState === "1" || hydrateState === "pending") continue;
    const instance = byId.get(Number(el.getAttribute("data-frosh-js-id")));
    if (!instance) continue;
    const url = resolveJsIslandUrl(instance.module, manifest, env);
    if (!url) continue;
    el.setAttribute("data-frosh-js-hydrated", "pending");
    pending.push({ el, instance, modPromise: loadJsIslandModule(url, importer, useCache, inflight) });
  }
  if (pending.length === 0) return 0;

  const modules = await Promise.all(
    pending.map(({ el, modPromise }) =>
      modPromise.catch((err) => {
        el.removeAttribute("data-frosh-js-hydrated");
        throw err;
      }),
    ),
  );

  let mountedCount = 0;
  for (let i = 0; i < pending.length; i += 1) {
    const { el, instance } = pending[i];
    if (el.isConnected === false) continue;
    const mod = modules[i];
    const exportName = instance.export || el.getAttribute("data-frosh-js-export") || "default";
    const ownMount = Object.hasOwn(mod, "mount") ? mod.mount : undefined;
    const ownNamed = Object.hasOwn(mod, exportName) ? mod[exportName] : undefined;
    const ownDefault = Object.hasOwn(mod, "default") ? mod.default : undefined;
    const entryFn =
      [ownMount, ownNamed, ownDefault].find((fn) => typeof fn === "function") || null;
    if (!entryFn) {
      el.removeAttribute("data-frosh-js-hydrated");
      continue;
    }
    const ctx = {
      id: instance.id,
      module: instance.module,
      exportName,
      hasSsr: el.getAttribute("data-frosh-js-ssr") === "true",
      signals: hub,
      signal: (refOrId) => hub.ref(refOrId),
      resolveSignals: (props) => hub.resolveProps(props),
    };
    const cleanup = await entryFn(el, instance.props || {}, ctx);
    // A swap that dropped the element while it was mounting found no cleanup to run.
    if (el.isConnected === false) {
      if (typeof cleanup === "function") cleanup();
      continue;
    }
    if (typeof cleanup === "function") el.__froshCleanup = cleanup;
    el.setAttribute("data-frosh-js-hydrated", "1");
    mountedCount += 1;
  }
  return mountedCount;
}
