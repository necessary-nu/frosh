// Tells the markup that the server sent from the same in HTML that an island or
// another script puts on the page. Served joined to runtime.js.

// These reach what a node has from the DOM. In a form, `node[name]` may be a field
// with that name instead, and in the document a form, image or frame.
// [spec:frosh:req:partials.form-field-names+2]
export const readDom = (node, name) => Reflect.get(Object.getPrototypeOf(node), name, node);
export const writeDom = (node, name, value) =>
  Reflect.set(Object.getPrototypeOf(node), name, value, node);
export const callDom = (node, name, ...args) => readDom(node, name).apply(node, args);
export const attributeOf = (el, name) => callDom(el, "getAttribute", name);

const OWN_ELEMENTS = [
  "[data-frosh-island]",
  "[data-frosh-js-island]",
  "[data-frosh-slot-target]",
  "template[data-frosh-client-head]",
  "template[data-frosh-slot]",
].join();

export function commentsIn(doc, root) {
  const comments = [];
  const walker = callDom(doc, "createTreeWalker", root, 128);
  while (walker.nextNode() !== null) comments.push(walker.currentNode);
  return comments;
}

// The nodes are in a set, because HTML can give an element any attribute, and a
// form any property. frosh-client and the script that puts a streamed boundary
// in its place use the same one. A copy of a node is not in it.
// [spec:frosh:req:security.inserted-html+1]
export function markOwn(doc, root) {
  const own = (globalThis.__froshOwnNodes ??= new WeakSet());
  for (const node of [...callDom(root, "querySelectorAll", OWN_ELEMENTS), ...commentsIn(doc, root)]) own.add(node);
}

// Call this before anything of frosh runs on the page: until then, all of it is
// the server's.
export function markPage(doc) {
  if (globalThis.__froshOwnNodes?.has(doc)) return;
  markOwn(doc, doc);
  globalThis.__froshOwnNodes.add(doc);
}

export const isOwn = (node) => globalThis.__froshOwnNodes.has(node);
