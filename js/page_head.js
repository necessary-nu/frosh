// What a client navigation does to the document's head. Served joined to
// runtime.js as one script.

// The name under which an element stands in for another. One without a name only
// stands in for its equals. `compute_head_dedup_key` in frosh-core gives the
// same names.
// [spec:frosh:req:ssr.head-dedup+1]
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

// A nonce belongs to one response, and the browser hides it once it is in the page.
function isSameElement(a, b) {
  const [left, right] = [a, b].map((el) => {
    const copy = el.cloneNode(true);
    copy.removeAttribute("nonce");
    return copy;
  });
  return left.isEqualNode(right);
}

function standsFor(a, b) {
  const key = computeHeadKey(a);
  return key ? key === computeHeadKey(b) : isSameElement(a, b);
}

// A page's own elements come after the shell's, so the last one is the page's.
function findInHead(head, el) {
  return [...head.children].filter((other) => standsFor(other, el)).pop();
}

// An element that islands have in the head carries a record: how many islands
// have it, how many of those have yet to hydrate, and what is below it for when
// they are gone, which is the element itself if the page has it as well.
// frosh-client reads and writes these records too.
function islandHead(el) {
  return (el.__froshIslandHead ??= { users: 0, awaited: 0, below: el });
}

// `island` is the record of the lowest element that an island has, and `base`
// the element below them all, which is the page's, the shell's or a script's.
function readHeadLayers(el) {
  let island = null;
  let base = el;
  for (let record; (record = base?.__froshIslandHead); base = record.below) {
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
  const nodes = [...doc.head.childNodes];
  const find = (data) => nodes.findIndex((node) => node.nodeType === 8 && node.data === data);
  for (const [index, node] of nodes.entries()) {
    const next = nodes[index + 1];
    if (node.nodeType !== 8 || node.data !== "frosh-island-head" || next?.nodeType !== 1) continue;
    next.__froshIslandHead ??= { users: 0, awaited: 0, below: null };
    doc.head.removeChild(node);
  }
  // Without a `<head>` tag the browser puts the first comment outside.
  const [start, end] = [find("frosh-head"), find("/frosh-head")];
  const marked = start === end ? [] : nodes.slice(start + 1, end === -1 ? undefined : end);
  const bases = marked.filter((node) => node.nodeType === 1).map((el) => readHeadLayers(el).base);
  const shell = parseElements(globalThis.__froshShellHead ?? "");
  return {
    own: new Set(bases.filter(Boolean)),
    shell: new Map(shell.map((el) => [computeHeadKey(el), el])),
  };
}

function holdForIsland(head, el) {
  const existing = findInHead(head, el);
  if (!existing || !isSameElement(existing, el)) return false;
  const record = islandHead(existing);
  record.users += 1;
  record.awaited += 1;
  return true;
}

const pageHeads = new WeakMap();

// `awaited` are the elements of islands that have yet to hydrate.
// [spec:frosh:req:partials.page-head]
export function applyHeadDelta(doc, { headDelta, regions }, { awaited, parseFragment, isFragment }) {
  const { head } = doc;
  if (!head) return;
  const parseElements = (html) => parseFragment(doc, html).filter((node) => node.nodeType === 1);
  const { own: ownBefore, shell } = pageHeads.get(doc) ?? readPageHead(doc, parseElements);
  const own = new Set(isFragment ? ownBefore : []);
  pageHeads.set(doc, { own, shell });

  for (const { __froshIslandHead: record } of head.children) {
    if (!record) continue;
    record.users -= record.awaited;
    record.awaited = 0;
  }
  const missing = awaited.filter((el) => !holdForIsland(head, el));
  const incoming = parseElements(headDelta);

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
    else if (existing !== base) existing.__froshIslandHead.below = existing;
    else if (!isPages) continue;
    own.add(isPlaced ? existing : el);
  }

  for (const el of missing) {
    // The browser runs no script that came as HTML, so the island adds it.
    if (el.localName === "script" || holdForIsland(head, el)) continue;
    const existing = findInHead(head, el);
    const placed = doc.importNode(el, true);
    placed.__froshIslandHead = { users: 1, awaited: 1, below: existing ?? null };
    if (existing) head.replaceChild(placed, existing);
    else head.appendChild(placed);
  }
}
