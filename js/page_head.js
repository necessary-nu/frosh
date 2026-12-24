// What a client navigation does to the document's head. Served joined to
// runtime.js as one script.

import { attributeOf, callDom, readDom, writeDom } from "./own_markup.js";

const isElement = (node) => readDom(node, "nodeType") === 1;

// HTML knows two spellings of a name as one only within ASCII.
const lowercase = (name) => name?.replace(/[A-Z]/g, (letter) => letter.toLowerCase());

// The name under which an element stands in for another. One without a name only
// stands in for its equals. `compute_head_dedup_key` in frosh-core and `head_key`
// in frosh-client give the same names.
// [spec:frosh:req:ssr.head-dedup+1]
export function computeHeadKey(el) {
  const tag = readDom(el, "localName");
  if (tag === "title") return "title";
  const key = attributeOf(el, "data-frosh-key") || attributeOf(el, "key");
  if (key) return `key:${key}`;
  const id = attributeOf(el, "id");
  if (id) return `id:${id}`;
  if (tag === "meta") {
    const name = attributeOf(el, "name");
    if (name) return `meta:name:${lowercase(name)}`;
    const prop = attributeOf(el, "property");
    if (prop) return `meta:property:${lowercase(prop)}`;
    const pragma = lowercase(attributeOf(el, "http-equiv"));
    // Every policy in the page applies, so one does not stand in for another.
    if (pragma && pragma !== "content-security-policy") return `meta:http-equiv:${pragma}`;
  }
  if (tag === "link" && lowercase(attributeOf(el, "rel")) === "canonical") return "link:canonical";
  return null;
}

// A nonce belongs to one response, and the browser hides it once it is in the page.
function isSameElement(a, b) {
  const [left, right] = [a, b].map((el) => {
    const copy = callDom(el, "cloneNode", true);
    callDom(copy, "removeAttribute", "nonce");
    return copy;
  });
  return callDom(left, "isEqualNode", right);
}

function standsFor(a, b) {
  const key = computeHeadKey(a);
  return key ? key === computeHeadKey(b) : isSameElement(a, b);
}

// A page's own elements come after the shell's, so the last one is the page's.
function findInHead(head, el) {
  return [...head.children].filter((other) => standsFor(other, el)).pop();
}

// An element that islands have in the head has a record: how many islands have
// it, how many of those have yet to hydrate, and what is below it for when they
// are gone, which is the element itself if the page has it as well. frosh-client
// reads and writes these records too. They are in a map, because the fields of a
// form can hide any property that it has.
// [spec:frosh:req:partials.form-field-names+2]
const headRecords = () => (globalThis.__froshHeadRecords ??= new WeakMap());

function recordOf(el, below) {
  if (!headRecords().has(el)) headRecords().set(el, { users: 0, awaited: 0, below });
  return headRecords().get(el);
}

// `island` is the record of the lowest element that an island has, and `base`
// the element below them all, which is the page's, the shell's or a script's.
function readHeadLayers(el) {
  let island = null;
  let base = el;
  for (let record; (record = headRecords().get(base)); base = record.below) {
    if (record.users > 0) island = record;
    if (record.below === base) break;
  }
  return { island, base };
}

function putAtHeadBase(head, el, island, next) {
  if (island) island.below = next;
  else if (!next) head.removeChild(el);
  else if (next !== el) head.replaceChild(next, el);
}

// The server puts what comes from the page's own Heads between two comments,
// and a comment before what only an island has. A global holds the elements of
// the shell that the page replaced.
function readPageHead(doc, parseElements) {
  const head = readDom(doc, "head");
  const nodes = [...head.childNodes];
  const find = (data) => nodes.findIndex((node) => node.nodeType === 8 && node.data === data);
  for (const [index, node] of nodes.entries()) {
    const next = nodes[index + 1];
    if (node.nodeType !== 8 || node.data !== "frosh-island-head" || next?.nodeType !== 1) continue;
    recordOf(next, null);
    head.removeChild(node);
  }
  // Without a `<head>` tag the browser puts the first comment outside.
  const [start, end] = [find("frosh-head"), find("/frosh-head")];
  const marked = start === end ? [] : nodes.slice(start + 1, end === -1 ? undefined : end);
  const bases = marked.filter(isElement).map((el) => readHeadLayers(el).base);
  const shell = parseElements(globalThis.__froshShellHead ?? "");
  return {
    own: new Set(bases.filter(Boolean)),
    shell: new Map(shell.map((el) => [computeHeadKey(el), el])),
    waiting: [],
    loading: new Set(),
  };
}

function holdForIsland(head, el) {
  const existing = findInHead(head, el);
  if (!existing || !isSameElement(existing, el)) return false;
  const record = recordOf(existing, existing);
  record.users += 1;
  record.awaited += 1;
  return true;
}

// Read before any navigation: a response can put other scripts in the page, and
// even replace its body.
const pageNonce =
  (globalThis.document ? [...callDom(document, "querySelectorAll", "script")] : []).find((script) => script.nonce)
    ?.nonce ?? "";

// The browser checks elements against the policy of the page it loaded. Those
// whose nonce the policy of their own response names get the nonce that counts
// here. The others go without: on a load the browser would refuse them.
function exchangeNonce(el, policy) {
  const nonce = readDom(el, "nonce");
  if (nonce === pageNonce) return;
  writeDom(el, "nonce", nonce && policy.includes(`'nonce-${nonce}'`) ? pageNonce : "");
}

// What each of the response's policies says about scripts with a tag.
function readScriptSources(policy) {
  return policy.split(",").map((one) => {
    const directives = one.split(";").map((directive) => directive.trim().split(/\s+/));
    for (const wanted of ["script-src-elem", "script-src", "default-src"]) {
      const found = directives.find(([name]) => name.toLowerCase() === wanted);
      if (found) return found.slice(1);
    }
    return [];
  });
}

const HASH_RE = /^sha(?:256|384|512)-(?=.)/i;

// Whether `sources` have every hash in a script's `integrity`.
function allowsHashes(sources, integrity) {
  const spell = (hash) => hash.replace(HASH_RE, (algorithm) => algorithm.toLowerCase());
  const allowed = new Set(sources.map((source) => spell(source.replace(/^'|'$/g, ""))));
  const hashes = integrity.split(/\s+/).filter((hash) => HASH_RE.test(hash));
  return hashes.length > 0 && hashes.every((hash) => allowed.has(spell(hash.split("?")[0])));
}

// Under 'strict-dynamic' the browser takes any file from a script that is
// trusted, also one that it would refuse on a load, where the file needs a nonce
// or an allowed hash of its own.
function isRefusedOnLoad(script, policy) {
  if (script.getAttribute("src") === null || script.nonce) return false;
  const integrity = script.getAttribute("integrity") ?? "";
  return readScriptSources(policy).some((sources) => {
    const isStrict = sources.some((source) => source.toLowerCase() === "'strict-dynamic'");
    return isStrict && !allowsHashes(sources, integrity);
  });
}

const CLASSIC_TYPE_RE =
  /^(?:(?:application|text)\/(?:x-)?(?:ecma|java)script|text\/(?:javascript1\.[0-5]|jscript|livescript))$/i;

// On a load the parser stops at a blocking script until it has run, and the
// deferred ones run after the page. The browser starts any other when the
// parser is there, if it is a script to the browser at all.
function scriptKind(script) {
  const has = (name) => script.getAttribute(name) !== null;
  const type = script.getAttribute("type")?.trim();
  const isModule = type?.toLowerCase() === "module";
  const isFile = has("src") && !has("nomodule") && (!type || CLASSIC_TYPE_RE.test(type));
  if (has("async") || !(isModule || isFile)) return "immediate";
  return isModule || has("defer") ? "deferred" : "blocking";
}

// The browser never runs a script that was parsed from a response, so this puts
// a new one in its place.
function startScript(doc, page, parsed) {
  const script = callDom(doc, "createElement", "script");
  for (const name of parsed.getAttributeNames()) script.setAttribute(name, parsed.getAttribute(name));
  script.nonce = parsed.nonce;
  script.textContent = parsed.textContent;
  // Otherwise files run in the order they arrive.
  script.async = parsed.getAttribute("async") !== null;

  if (page.own.delete(parsed)) page.own.add(script);
  const record = headRecords().get(parsed);
  if (record?.below === parsed) record.below = script;
  if (record) headRecords().set(script, record);
  if (scriptKind(parsed) === "blocking") {
    page.loading.add(script);
    for (const outcome of ["load", "error"]) {
      script.addEventListener(outcome, () => {
        page.loading.delete(script);
        runScripts(doc, page);
      });
    }
  }
  readDom(doc, "head").replaceChild(script, parsed);
}

// Those that islands cover count too. A covered one can still be loading.
function scriptsIn(head) {
  const elements = [...head.children].flatMap((el) => [el, readHeadLayers(el).base]);
  return new Set(elements.filter((el) => el?.localName === "script"));
}

// Taking a script off the page does not stop its file, but the browser runs no
// script whose element has moved to another document. An island that is left
// does the same for its own scripts, in frosh-client.
// [spec:frosh:req:partials.head-scripts+1]
function stopScripts(doc, page, scripts) {
  if (scripts.length === 0) return;
  const other = readDom(doc, "implementation").createHTMLDocument("");
  for (const script of scripts) {
    other.adoptNode(script);
    page.loading.delete(script);
  }
}

// Runs the scripts whose turn it is. A page that is left takes along what is
// still waiting, and nothing waits for its files.
// [spec:frosh:req:partials.head-scripts+1]
function runScripts(doc, page) {
  const isInHead = (script) => script.parentNode === readDom(doc, "head");
  while (page.waiting.length > 0) {
    const [script] = page.waiting;
    // The browser itself keeps blocking and deferred scripts in order.
    const isBehind = scriptKind(script) === "immediate" && [...page.loading].some(isInHead);
    if (isInHead(script) && isBehind) return;
    page.waiting.shift();
    if (isInHead(script)) startScript(doc, page, script);
  }
}

const pageHeads = new WeakMap();

// `awaited` are the elements of islands that have yet to hydrate, and `policy`
// is the content security policy of the response.
// [spec:frosh:req:partials.page-head]
export function applyHeadDelta(
  doc,
  { headDelta, regions },
  { awaited, parseFragment, isFragment, policy },
) {
  const head = readDom(doc, "head");
  if (!head) return;
  const parseElements = (html) => parseFragment(doc, html).filter(isElement);
  const page = pageHeads.get(doc) ?? readPageHead(doc, parseElements);
  pageHeads.set(doc, page);
  const { own: ownBefore, shell } = page;
  const own = new Set(isFragment ? ownBefore : []);
  page.own = own;
  const before = new Set(head.children);
  const scriptsBefore = scriptsIn(head);

  for (const el of head.children) {
    const record = headRecords().get(el);
    if (!record) continue;
    record.users -= record.awaited;
    record.awaited = 0;
  }
  const missing = awaited.filter((el) => !holdForIsland(head, el));
  const incoming = parseElements(headDelta);
  for (const el of [...awaited, ...incoming]) exchangeNonce(el, policy);

  if (!isFragment) {
    const keepsContent = regions.some(({ mode }) => mode !== "replace");
    for (const el of [...head.children]) {
      if (incoming.some((other) => standsFor(other, el))) continue;
      const key = computeHeadKey(el);
      const { island, base } = readHeadLayers(el);
      const isPages = !base || ownBefore.has(base);
      // Content that stays needs its stylesheets.
      const isStaying = !isPages || (base && !key && keepsContent);
      if (isPages && isStaying) own.add(base);
      putAtHeadBase(head, el, island, isStaying ? base : (shell.get(key) ?? null));
    }
  }

  for (const el of incoming) {
    const key = computeHeadKey(el);
    const existing = findInHead(head, el);
    const { island, base } = existing ? readHeadLayers(existing) : {};
    const isPages = !base || ownBefore.has(base);
    if (key && !isPages) shell.set(key, base);
    // Putting an equal stylesheet or script back would load it again.
    const isPlaced = existing && isSameElement(existing, el);
    if (!existing) head.appendChild(el);
    else if (!isPlaced) putAtHeadBase(head, existing, island, el);
    else if (existing !== base) headRecords().get(existing).below = existing;
    else if (!isPages) continue;
    own.add(isPlaced ? existing : el);
  }

  const placedForIslands = [];
  for (const el of missing) {
    if (holdForIsland(head, el)) continue;
    const existing = findInHead(head, el);
    const placed = callDom(doc, "importNode", el, true);
    headRecords().set(placed, { users: 1, awaited: 1, below: existing ?? null });
    if (existing) head.replaceChild(placed, existing);
    else head.appendChild(placed);
    placedForIslands.push(placed);
  }

  const kept = scriptsIn(head);
  stopScripts(doc, page, [...scriptsBefore].filter((script) => !kept.has(script)));

  const isNew = (el) => el.localName === "script" && el.parentNode === head && !before.has(el);
  const scripts = [...shell.values(), ...incoming, ...placedForIslands].filter(isNew);
  page.waiting.push(...scripts.filter((script) => !isRefusedOnLoad(script, policy)));
  const isDeferred = (script) => scriptKind(script) === "deferred";
  page.waiting.sort((a, b) => isDeferred(a) - isDeferred(b));
  runScripts(doc, page);
}
