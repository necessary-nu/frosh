// Served joined to own_markup.js, page_head.js and client_nav.js as one script,
// without these imports.
import { attributeOf, callDom, commentsIn, isOwn, markOwn, markPage, readDom } from "./own_markup.js";
import { applyHeadDelta } from "./page_head.js";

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

// [spec:frosh:req:partials.indicator-and-active-links+2]
export const _froshIndicator = createIndicator();

function closestBoolAttr(el, attr) {
  for (let cur = el; cur; cur = readDom(cur, "parentElement")) {
    const val = attributeOf(cur, attr);
    if (val !== null) return val !== "false";
  }
  return false;
}

export const isClientNavEnabled = (el) => closestBoolAttr(el, "f-client-nav");
export const isViewTransitionEnabled = (el) => closestBoolAttr(el, "f-view-transition");

// Two spellings of one path compare equal. `comparable_path` in active_links.rs
// spells them the same way.
function comparablePath(pathname) {
  const spelled = pathname.replace(/%[0-9a-f]{2}|[%[\]^|]/gi, (found) => {
    const code = found.length > 1 ? parseInt(found.slice(1), 16) : found.charCodeAt(0);
    const char = String.fromCharCode(code);
    const escaped = `%${code.toString(16).toUpperCase().padStart(2, "0")}`;
    return /[\w.~-]/.test(char) ? char : escaped;
  });
  return spelled.replace(/\/+$/, "") || "/";
}

const NAMES_SITE_OR_PLACE_RE = /^\s*(?:$|#|[/\\]{2}|[a-z][a-z0-9+.-]*:)/i;

// The path a link on `page` leads to, or null if it names a site or a place on
// the page. `link_path` in active_links.rs answers the same.
function linkPath(href, page) {
  if (NAMES_SITE_OR_PLACE_RE.test(href)) return null;
  try {
    const url = new URL(href, page);
    return url.origin === page.origin ? comparablePath(url.pathname) : null;
  } catch {
    return null;
  }
}

// [spec:frosh:req:partials.indicator-and-active-links+2]
// [spec:frosh:req:partials.ancestor-aria-current]
export function updateActiveLinks(doc, pageUrl) {
  const page = new URL(pageUrl, "http://page.invalid");
  const current = comparablePath(page.pathname);
  const links = callDom(doc, "querySelectorAll", "a[href]");
  for (const link of links) {
    const target = linkPath(link.getAttribute("href"), page);
    if (target === null) continue;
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

export const PART_END_RE = /(<!--frosh-part-[0-9a-f]{16}-->)\s*$/;

function contentOf(part, start, end) {
  const isWhole = part.startsWith(start) && part.endsWith(end);
  return isWhole ? part.slice(start.length, -end.length) : null;
}

// A region can hold HTML an app renders for its users, with the text of any
// marker in an attribute. The server ends each of its own parts with a number
// that such HTML cannot know, so nothing in here has to read HTML.
// [spec:frosh:req:partials.response-parts]
// [spec:frosh:req:security.user-html]
export function parsePartialResponse(html) {
  const parsed = { headDelta: "", regions: [], slots: "", state: null, stateJson: null };
  const partEnd = PART_END_RE.exec(html)?.[1];
  if (!partEnd) return parsed;
  for (const part of html.split(partEnd)) {
    const headDelta = contentOf(part, '<template data-frosh-head-delta="true">', "</template>");
    const state = contentOf(part, '<script id="__FROSH_STATE__" type="application/json">', "</script>");
    const [regionStart, name, mode] =
      /^<!--frosh-partial:([^>]+):(replace|append|prepend)-->/.exec(part) ?? [];
    if (headDelta !== null) {
      parsed.headDelta = headDelta;
    } else if (regionStart) {
      const region = contentOf(part, regionStart, "<!--/frosh-partial-->");
      if (region !== null) parsed.regions.push({ name, mode, html: region });
    } else if (part.startsWith('<template data-frosh-slot="')) {
      parsed.slots = part;
    } else if (state !== null) {
      try {
        parsed.state = JSON.parse(state);
        // Parsing rounds integers beyond 2^53, so WASM needs the text itself.
        parsed.stateJson = state;
      } catch {
        // a response whose state is unreadable has no islands to boot
      }
    }
  }
  return parsed;
}

const ANY_ISLAND = "[data-frosh-island], [data-frosh-js-island]";

function isAnyIsland(el) {
  return Boolean(attributeOf(el, "data-frosh-island") || attributeOf(el, "data-frosh-js-island"));
}

function collectIslands(nodes) {
  const islands = [];
  for (const node of nodes) {
    if (readDom(node, "nodeType") !== 1) continue;
    if (isAnyIsland(node)) islands.push(node);
    islands.push(...callDom(node, "querySelectorAll", ANY_ISLAND));
  }
  return islands.filter(isOwn);
}

const HYDRATION = [
  ["data-frosh-id", "data-frosh-hydrated"],
  ["data-frosh-js-id", "data-frosh-js-hydrated"],
];

function isMounted(island) {
  return HYDRATION.some(([, mark]) => ["1", "kept"].includes(attributeOf(island, mark)));
}

// The elements of islands that have yet to hydrate. The delta leaves them out,
// because only the page knows which of its islands stay.
function readAwaitedHeads(doc) {
  return [...callDom(doc, "querySelectorAll", "template[data-frosh-client-head]")]
    .filter((template) => isOwn(template) && !isMounted(template.closest(ANY_ISLAND)))
    .flatMap((template) => [...template.content.children]);
}

// A key tells instances of one component apart. Two components may share one.
function islandIdentity(island) {
  const key = attributeOf(island, "data-frosh-key");
  if (!key) return null;
  return JSON.stringify([
    attributeOf(island, "data-frosh-island"),
    attributeOf(island, "data-frosh-js-island"),
    attributeOf(island, "data-frosh-js-export") ?? "default",
    key,
  ]);
}

function isWithin(node, containers) {
  for (let cur = node; cur; cur = readDom(cur, "parentNode")) {
    if (containers.has(cur)) return true;
  }
  return false;
}

// What unmounts each island, and the mount id of a Rust one, by the element around
// it. They are in a map, because the fields of a form can hide any property that it
// has. frosh-client and the script that puts a streamed boundary in its place use
// the same one.
// [spec:frosh:req:partials.form-field-names+2]
const mountedIslands = () => (globalThis.__froshIslands ??= new WeakMap());

export function unmountIslands(nodes, kept = new Set()) {
  for (const island of collectIslands(nodes)) {
    if (isWithin(island, kept)) continue;
    const mounted = mountedIslands().get(island);
    mountedIslands().delete(island);
    try {
      mounted?.cleanup();
    } catch {
      // isolate cleanup errors during swap
    }
  }
}

// The live island for each incoming one that it stands in for.
function matchIslands(oldNodes, incomingNodes) {
  const liveByIdentity = new Map();
  for (const island of collectIslands(oldNodes)) {
    const identity = isMounted(island) ? islandIdentity(island) : null;
    if (identity && !liveByIdentity.has(identity)) liveByIdentity.set(identity, island);
  }
  const matches = new Map();
  for (const island of collectIslands(incomingNodes)) {
    const identity = islandIdentity(island);
    const live = liveByIdentity.get(identity);
    if (!live || isWithin(island, matches)) continue;
    liveByIdentity.delete(identity);
    matches.set(island, live);
  }
  return matches;
}

// Leaving the page would cost an island its focus, scroll positions and frames.
function takePlaceOf(incoming, live) {
  const parent = readDom(incoming, "parentNode");
  const areConnected = readDom(live, "isConnected") && readDom(parent, "isConnected");
  if (typeof readDom(parent, "moveBefore") === "function" && areConnected) {
    callDom(parent, "moveBefore", live, incoming);
  } else {
    const focused = readDom(live, "ownerDocument")?.activeElement;
    callDom(parent, "insertBefore", live, incoming);
    if (focused && callDom(live, "contains", focused)) callDom(focused, "focus", { preventScroll: true });
  }
  callDom(parent, "removeChild", incoming);
}

// Puts `incomingNodes` before `end` in place of `oldNodes`, and answers what
// stands there now. An island that stays gets the id of its new props, which
// hydration gives it.
// [spec:frosh:req:partials.island-reconciliation+2]
// [spec:frosh:req:partials.kept-island-props]
export function replaceNodes(parent, oldNodes, incomingNodes, end) {
  const matches = matchIslands(oldNodes, incomingNodes);
  for (const node of incomingNodes) callDom(parent, "insertBefore", node, end);
  for (const [incoming, live] of matches) {
    takePlaceOf(incoming, live);
    for (const [id, mark] of HYDRATION) {
      if (attributeOf(incoming, id) === null) continue;
      callDom(live, "setAttribute", id, attributeOf(incoming, id));
      callDom(live, "setAttribute", mark, "kept");
    }
  }
  const kept = new Set(matches.values());
  unmountIslands(oldNodes, kept);
  for (const node of oldNodes) {
    if (readDom(node, "parentNode") === parent && !kept.has(node)) callDom(parent, "removeChild", node);
  }
  return incomingNodes.map((node) => matches.get(node) ?? node);
}

// [spec:frosh:syn:partials.marker-format+1]
export function findPartialRanges(doc) {
  const ranges = new Map();
  const stack = [];
  for (const node of commentsIn(doc, readDom(doc, "body")).filter(isOwn)) {
    const { data } = node;
    if (data.startsWith("frosh-partial:")) {
      const modeAt = data.lastIndexOf(":");
      const name = data.slice("frosh-partial:".length, modeAt);
      stack.push({ name, mode: data.slice(modeAt + 1), start: node });
    } else if (data === "/frosh-partial" && stack.length > 0) {
      const entry = stack.pop();
      ranges.set(entry.name, {
        name: entry.name,
        mode: entry.mode,
        start: entry.start,
        end: node,
      });
    }
  }
  return ranges;
}

function nodesBetween(startComment, endComment) {
  const list = [];
  let cur = startComment.nextSibling;
  while (cur && cur !== endComment) {
    list.push(cur);
    cur = readDom(cur, "nextSibling");
  }
  return list;
}

function defaultParseFragment(doc, html) {
  const tpl = callDom(doc, "createElement", "template");
  tpl.innerHTML = html;
  return [...tpl.content.childNodes];
}

function containsWasmIsland(node) {
  if (readDom(node, "nodeType") !== 1) return false;
  return (
    attributeOf(node, "data-frosh-island") !== null ||
    callDom(node, "querySelectorAll", "[data-frosh-island]").length > 0
  );
}

function defaultBootWasmIslands(nodes, _state, stateJson) {
  if (typeof globalThis.__froshHydrateRoot !== "function") return;
  const targets = nodes.filter((node) => readDom(node, "isConnected") && containsWasmIsland(node));
  if (targets.length === 0) return;

  const byParent = new Map();
  for (const node of targets) {
    const parent = readDom(node, "parentElement");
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
// in before that goes without its id until then.
function withholdIslandIds(nodes) {
  const withheld = [];
  for (const island of collectIslands(nodes)) {
    const id = attributeOf(island, "data-frosh-id");
    if (id === null) continue;
    withheld.push([island, id]);
    callDom(island, "removeAttribute", "data-frosh-id");
  }
  return () => {
    for (const [island, id] of withheld) callDom(island, "setAttribute", "data-frosh-id", id);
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

function replaceSlotTemplates(doc, slots, parseFragment) {
  const body = readDom(doc, "body");
  if (!slots || !body) return;
  const existingSlots = new Map();
  for (const existing of body.children) {
    if (readDom(existing, "localName") === "template") {
      const id = existing.getAttribute("data-frosh-slot");
      if (id !== null && isOwn(existing)) existingSlots.set(id, existing);
    }
  }
  for (const node of parseFragment(doc, slots)) {
    const slotId = node.nodeType === 1 ? node.getAttribute("data-frosh-slot") : null;
    if (slotId === null) continue;
    const prev = existingSlots.get(slotId);
    if (prev && prev.parentNode === body) {
      body.removeChild(prev);
    }
    body.appendChild(node);
  }
}

// [spec:frosh:req:partials.swap-modes-and-head+3]
export function applyPartialResponse(doc, html, options = {}, { isFragment = false, policy = "" } = {}) {
  markPage(doc);
  const parseFragment = (doc, html) => {
    const nodes = (options.parseFragment || defaultParseFragment)(doc, html);
    if (nodes.length > 0) markOwn(doc, readDom(nodes[0], "parentNode"));
    return nodes;
  };
  const parsed = parsePartialResponse(html);
  const ranges = findPartialRanges(doc);
  const bootedContainers = [];

  for (const region of parsed.regions) {
    const range = ranges.get(region.name);
    if (!range || !range.start.parentNode) continue;
    const parent = range.start.parentNode;
    const incomingNodes = parseFragment(doc, region.html);

    if (region.mode === "replace") {
      const existingNodes = nodesBetween(range.start, range.end);
      bootedContainers.push(...replaceNodes(parent, existingNodes, incomingNodes, range.end));
    } else if (region.mode === "append") {
      for (const node of incomingNodes) callDom(parent, "insertBefore", node, range.end);
      bootedContainers.push(...incomingNodes);
    } else if (region.mode === "prepend") {
      const anchor = range.start.nextSibling;
      for (const node of incomingNodes) callDom(parent, "insertBefore", node, anchor);
      bootedContainers.push(...incomingNodes);
    }
  }

  // Which islands go and come is known only now.
  const awaited = readAwaitedHeads(doc);
  applyHeadDelta(doc, parsed, { awaited, parseFragment, isFragment, policy });

  // A Rust island that shows a slot of this response in place of an old one
  // calls this.
  (options.env || globalThis).__froshReplaceNodes = replaceNodes;
  const { state, stateJson } = parsed;
  ensureSignalHub(options.env).replace(state?.signals || {}, stateJson ?? "{}");
  const bootWasm = () => {
    replaceSlotTemplates(doc, parsed.slots, parseFragment);
    if (!state?.islands?.length) return;
    (options.bootIslands || defaultBootWasmIslands)(bootedContainers, state, stateJson);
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
  if (state?.js_islands?.length) {
    void hydrateJsIslands(bootedContainers, state, options.jsManifest || null, options);
  }
  return parsed;
}

const REF_KEY_RE = /^\$+frosh_(?:signal|slot)$/;

// JSON cannot make these, so data that looks like one is not taken for one.
class SignalRef {}
class SlotRef {}

// In page state and in messages from WASM, `$frosh_signal` is always a signal
// and `$frosh_slot` a slot. Other data with such a key has one more `$` on it.
// Never read a value twice: the second pass would take that data for a signal.
// [spec:frosh:req:islands.signal-references+1]
function fromWire(value) {
  if (Array.isArray(value)) return value.map(fromWire);
  if (!value || typeof value !== "object") return value;
  if (Object.hasOwn(value, "$frosh_signal")) {
    const ref = Object.assign(new SignalRef(), value);
    if ("initial" in ref) ref.initial = fromWire(ref.initial);
    return ref;
  }
  if (Object.hasOwn(value, "$frosh_slot")) return Object.assign(new SlotRef(), value);
  const fields = [];
  for (const [key, field] of Object.entries(value)) {
    fields.push([REF_KEY_RE.test(key) ? key.slice(1) : key, fromWire(field)]);
  }
  return Object.fromEntries(fields);
}

function toWire(value) {
  const wire = JSON.stringify(value, (_key, item) => {
    const isObject = item && typeof item === "object" && !Array.isArray(item);
    if (!isObject || item instanceof SignalRef || item instanceof SlotRef) return item;
    const fields = Object.entries(item);
    for (const field of fields) {
      if (REF_KEY_RE.test(field[0])) field[0] = `$${field[0]}`;
    }
    return Object.fromEntries(fields);
  });
  return wire ?? "null";
}

const refIds = (value) => {
  if (!value || typeof value !== "object") return [];
  const nested = Object.values(value).flatMap(refIds);
  return value instanceof SignalRef ? [value.$frosh_signal, ...nested] : nested;
};

// This and is_unnamed in frosh-core must match the ids that IslandSignal::new makes.
const UNNAMED_ID_RE = /^sig_(?:[0-9a-f]{16}|c_\d+)$/;

function createSignalHub(env = globalThis) {
  const values = new Map();
  const listeners = new Map();
  const idsByIsland = new Map();
  // WASM leaves the signals it changed here while no hub exists yet.
  for (const [id, value] of env.__froshSignalValues ?? []) values.set(id, fromWire(value));
  delete env.__froshSignalValues;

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

  // No later response can ask for an unnamed signal of this page again. If a
  // closed slot still needs one, WASM sends its value when the slot opens.
  // [spec:frosh:req:islands.signal-lifetime+2]
  const dropUnusedSignals = (sentIds) => {
    const used = new Set(sentIds);
    for (const id of values.keys()) {
      if (!UNNAMED_ID_RE.test(id) || listeners.get(id)?.size) used.add(id);
    }
    for (const [island, ids] of idsByIsland) {
      if (!readDom(island, "isConnected")) idsByIsland.delete(island);
      else ids.forEach((id) => used.add(id));
    }
    // The loop also visits the ids that it adds.
    for (const id of used) refIds(values.get(id)).forEach((nested) => used.add(nested));
    // Rust islands may still need what is held for them while WASM is loading.
    const held = env.__froshWasm ? null : env.__froshHeldSignals;
    for (const signals of [values, listeners, held ?? new Map()]) {
      for (const id of signals.keys()) {
        if (UNNAMED_ID_RE.test(id) && !used.has(id)) signals.delete(id);
      }
    }
  };

  const hub = {
    seed(signalsObj) {
      if (!signalsObj || typeof signalsObj !== "object") return;
      for (const [id, val] of Object.entries(signalsObj)) {
        if (!values.has(id)) {
          values.set(id, fromWire(val));
        }
      }
    },
    get: (id) => values.get(id),
    set(id, value) {
      const wire = toWire(value);
      values.set(id, value);
      notifyLocal(id, value);
      if (typeof env.__froshWasmWriteSignal === "function") {
        env.__froshWasmWriteSignal(id, wire);
      } else {
        holdForWasm([id], `{"signals":{${JSON.stringify(id)}:${wire}}}`);
      }
    },
    // [spec:frosh:req:partials.signal-values]
    replace(signals, stateText) {
      const changed = [];
      for (const [id, value] of Object.entries(signals)) {
        if (values.has(id) && toWire(values.get(id)) === JSON.stringify(value)) continue;
        values.set(id, fromWire(value));
        changed.push(id);
      }
      dropUnusedSignals(Object.keys(signals));
      if (typeof env.__froshWasmReplaceSignals === "function") {
        env.__froshWasmReplaceSignals(stateText);
      } else {
        holdForWasm(Object.keys(signals), stateText);
      }
      // A listener may write a signal, and WASM must take that as the newer value.
      for (const id of changed) notifyLocal(id, values.get(id));
    },
    notifyFromWasm(id, value) {
      values.set(id, fromWire(value));
      notifyLocal(id, values.get(id));
    },
    subscribe(id, fn) {
      if (!listeners.has(id)) listeners.set(id, new Set());
      const subs = listeners.get(id);
      subs.add(fn);
      return () => subs.delete(fn);
    },
    ref(signalRefOrId) {
      const isRef = signalRefOrId instanceof SignalRef;
      const id = isRef ? signalRefOrId.$frosh_signal : signalRefOrId;
      if (!id || typeof id !== "string") return null;
      if (isRef && !values.has(id) && "initial" in signalRefOrId) {
        values.set(id, signalRefOrId.initial);
      }
      return {
        id,
        get: hub.get.bind(hub, id),
        set: hub.set.bind(hub, id),
        subscribe: hub.subscribe.bind(hub, id),
      };
    },
    readProps: (island, wire) => {
      const props = fromWire(wire);
      idsByIsland.set(island, refIds(props));
      return props;
    },
    resolveProps(value) {
      if (Array.isArray(value)) return value.map(hub.resolveProps);
      if (!value || typeof value !== "object") return value;
      if (value instanceof SignalRef) return hub.ref(value);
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
// What each mounted JS island shows, and how it takes other props.
const jsMounts = new WeakMap();

// [spec:frosh:req:security.user-html]
function readDocumentFroshState(root) {
  if (!root || typeof readDom(root, "querySelector") !== "function") return null;
  const script = callDom(root, "querySelector", 'script[id="__FROSH_STATE__"]');
  if (!script) return null;
  const raw = script.textContent || "";
  if (!raw.trim()) return null;
  try {
    return JSON.parse(raw);
  } catch {
    return null;
  }
}

// [spec:frosh:req:security.user-html]
// Resolved as the browser will, because it skips the tab in `/<tab>/host/x.js`.
function isOwnModulePath(moduleName) {
  const base = "https://own.invalid";
  return (
    /^\.{0,2}\//.test(moduleName) &&
    URL.canParse(moduleName, base) &&
    new URL(moduleName, base).origin === base
  );
}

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
  return isOwnModulePath(moduleName) ? moduleName : null;
}

function collectJsIslandElements(root) {
  const roots = Array.isArray(root) ? root : [root];
  const found = [];
  for (const item of roots) {
    if (!item) continue;
    if (
      readDom(item, "nodeType") === 1 &&
      attributeOf(item, "data-frosh-js-island") &&
      attributeOf(item, "data-frosh-js-id") !== null
    ) {
      found.push(item);
    }
    if (typeof readDom(item, "querySelectorAll") === "function") {
      found.push(...callDom(item, "querySelectorAll", "[data-frosh-js-island][data-frosh-js-id]"));
    }
  }
  return found.filter(isOwn);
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
  if (root && readDom(root, "nodeType") === 9) markPage(root);
  const effectiveState = state || readDocumentFroshState(root) || {};
  const hub = ensureSignalHub(env);
  if (effectiveState.signals) hub.seed(effectiveState.signals);
  // A Rust island that opens a slot calls this for the JS islands in it.
  env.__froshHydrateJsRoot = (el, state) => hydrateJsIslands(el, state, manifest, options);

  const instances = Array.isArray(effectiveState.js_islands) ? effectiveState.js_islands : [];
  if (instances.length === 0) return 0;

  const byId = new Map(instances.map((item) => [Number(item.id), item]));
  const importer = options.importer || ((url) => import(url));
  const useCache = !options.importer;
  const mounts = [];
  const inflight = new Map();

  for (const el of collectJsIslandElements(root)) {
    const mark = attributeOf(el, "data-frosh-js-hydrated");
    if (mark === "1" || mark === "pending") continue;
    const instance = byId.get(Number(attributeOf(el, "data-frosh-js-id")));
    if (!instance || instance.module !== attributeOf(el, "data-frosh-js-island")) continue;
    if (mark === "kept") {
      // A later response must not take the id for one of its own.
      callDom(el, "setAttribute", "data-frosh-js-hydrated", "1");
      mounts.push(
        updateJsIsland(el, instance, hub).catch((err) => {
          console.error(`frosh: JS island \`${instance.module}\` (${instance.id}) failed to take its new props:`, err);
        }),
      );
      continue;
    }
    callDom(el, "setAttribute", "data-frosh-js-hydrated", "pending");
    const url = resolveJsIslandUrl(instance.module, manifest, env);
    const modPromise = url
      ? loadJsIslandModule(url, importer, useCache, inflight)
      : Promise.reject(new Error("no module of that name"));
    mounts.push(
      mountJsIsland(el, instance, modPromise, hub).then(
        (isMounted) => (isMounted ? 1 : 0),
        (err) => {
          callDom(el, "removeAttribute", "data-frosh-js-hydrated");
          console.error(`frosh: JS island \`${instance.module}\` (${instance.id}) failed to mount:`, err);
          return 0;
        },
      ),
    );
  }
  const mounted = await Promise.all(mounts);
  return mounted.reduce((total, count) => total + (count ?? 0), 0);
}

// A module without `update` keeps the props it was mounted with, and so the
// signals in them.
// [spec:frosh:req:partials.kept-island-props]
async function updateJsIsland(el, instance, hub) {
  const mount = jsMounts.get(el);
  const wire = JSON.stringify(instance.props || {});
  if (!mount?.update || mount.wire === wire) return;
  mount.wire = wire;
  await mount.update(hub.readProps(el, instance.props || {}));
}

// Answers whether the island is mounted.
async function mountJsIsland(el, instance, modPromise, hub) {
  const props = hub.readProps(el, instance.props || {});
  const mod = await modPromise;
  // A swap or a closing slot may have dropped the element in the meantime.
  if (!readDom(el, "isConnected")) return false;
  const exportName = instance.export || attributeOf(el, "data-frosh-js-export") || "default";
  const ownMount = Object.hasOwn(mod, "mount") ? mod.mount : undefined;
  const ownNamed = Object.hasOwn(mod, exportName) ? mod[exportName] : undefined;
  const ownDefault = Object.hasOwn(mod, "default") ? mod.default : undefined;
  const entryFn = [ownMount, ownNamed, ownDefault].find((fn) => typeof fn === "function");
  if (!entryFn) throw new Error(`it exports no function named mount or ${exportName}`);
  const ctx = {
    id: instance.id,
    module: instance.module,
    exportName,
    hasSsr: attributeOf(el, "data-frosh-js-ssr") === "true",
    signals: hub,
    signal: hub.ref,
    resolveSignals: hub.resolveProps,
  };
  const mounted = await entryFn(el, props, ctx);
  // Any other object is a chart or map that the module happens to return.
  const isHandle =
    typeof mounted?.update === "function" && typeof mounted?.unmount === "function";
  const cleanup = isHandle ? () => mounted.unmount() : mounted;
  // What dropped the element while it was mounting found no cleanup to run.
  if (!readDom(el, "isConnected")) {
    if (typeof cleanup === "function") cleanup();
    return false;
  }
  if (typeof cleanup === "function") mountedIslands().set(el, { cleanup });
  jsMounts.set(el, {
    wire: JSON.stringify(instance.props || {}),
    update: isHandle && ((next) => mounted.update(next)),
  });
  callDom(el, "setAttribute", "data-frosh-js-hydrated", "1");
  return true;
}
