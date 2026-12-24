// Tells the markup that the server sent from the same in HTML that an island or
// another script puts on the page. Served joined to runtime.js.

const OWN_ELEMENTS = [
  "[data-frosh-island]",
  "[data-frosh-js-island]",
  "[data-frosh-slot-target]",
  "template[data-frosh-client-head]",
  "template[data-frosh-slot]",
].join();

export function commentsIn(doc, root) {
  const comments = [];
  const walker = doc.createTreeWalker(root, 128);
  while (walker.nextNode() !== null) comments.push(walker.currentNode);
  return comments;
}

// The nodes are in a set, because HTML can give an element any attribute, and a
// form any property. frosh-client and the script that puts a streamed boundary
// in its place use the same one. A copy of a node is not in it.
// [spec:frosh:req:security.inserted-html]
export function markOwn(doc, root) {
  const own = (globalThis.__froshOwnNodes ??= new WeakSet());
  for (const node of [...root.querySelectorAll(OWN_ELEMENTS), ...commentsIn(doc, root)]) own.add(node);
}

// Call this before anything of frosh runs on the page: until then, all of it is
// the server's.
export function markPage(doc) {
  if (globalThis.__froshOwnNodes?.has(doc)) return;
  markOwn(doc, doc);
  globalThis.__froshOwnNodes.add(doc);
}

export const isOwn = (node) => globalThis.__froshOwnNodes.has(node);
