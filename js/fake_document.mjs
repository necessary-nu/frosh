// The document of a page, as far as the runtime and its tests use one.
import { createTreeWalker, inherit } from "./fake_browser.mjs";

// Reads its own members by private names, which the fields of a form do not hide.
class MiniNode {
  #nodeType;
  #localName;
  #parentNode = null;

  constructor(nodeType, opts = {}) {
    this.#nodeType = nodeType;
    this.#localName = (opts.tagName || "").toLowerCase();
    this.data = opts.data || "";
    this.attrs = new Map(Object.entries(opts.attrs || {}));
    this.childNodes = [];
    this.textContent = opts.textContent || "";
    this.getAttributeNames = () => [...this.attrs.keys()];
    this._listeners = new Map();
    this._removed = false;
  }

  get nodeType() {
    return this.#nodeType;
  }

  get localName() {
    return this.#localName;
  }

  get tagName() {
    return this.#localName.toUpperCase();
  }

  get parentNode() {
    return this.#parentNode;
  }

  // A tree a test built and never took apart counts as a document.
  get isConnected() {
    for (let cur = this; cur; cur = cur.#parentNode) {
      if (cur._removed || cur.#nodeType === 11) return false;
    }
    return true;
  }

  get parentElement() {
    return this.#parentNode?.#nodeType === 1 ? this.#parentNode : null;
  }

  get children() {
    return this.childNodes.filter((n) => n.#nodeType === 1);
  }

  get nextSibling() {
    const siblings = this.#parentNode?.childNodes ?? [];
    return siblings[siblings.indexOf(this) + 1] ?? null;
  }

  getAttribute(name) {
    return this.attrs.has(name) ? this.attrs.get(name) : null;
  }

  setAttribute(name, val) {
    this.attrs.set(name, String(val));
  }

  removeAttribute(name) {
    this.attrs.delete(name);
  }

  #leaveParent() {
    const siblings = this.#parentNode?.childNodes ?? [];
    if (siblings.includes(this)) siblings.splice(siblings.indexOf(this), 1);
    this.#parentNode = null;
    this._removed = true;
  }

  appendChild(child) {
    return this.insertBefore(child, null);
  }

  insertBefore(child, refNode) {
    child.#leaveParent();
    child.#parentNode = this;
    child._removed = false;
    const idx = refNode ? this.childNodes.indexOf(refNode) : -1;
    this.childNodes.splice(idx === -1 ? this.childNodes.length : idx, 0, child);
    return child;
  }

  removeChild(child) {
    if (this.childNodes.includes(child)) child.#leaveParent();
    return child;
  }

  replaceChild(next, prev) {
    if (!this.childNodes.includes(prev)) return prev;
    this.insertBefore(next, prev);
    prev.#leaveParent();
    return prev;
  }

  cloneNode() {
    const copy = new MiniNode(this.#nodeType, { tagName: this.#localName, data: this.data, textContent: this.textContent });
    copy.attrs = new Map(this.attrs);
    for (const child of this.childNodes) copy.appendChild(child.cloneNode());
    return copy;
  }

  isEqualNode(other) {
    const shape = (n) => [n.tagName, n.textContent, [...n.attrs].sort(), n.childNodes.map(shape)];
    return JSON.stringify(shape(this)) === JSON.stringify(shape(other));
  }

  closest(selector) {
    for (let cur = this; cur; cur = cur.#parentNode) {
      if (selector === "a[href]" && cur.#localName === "a" && cur.attrs.has("href")) return cur;
      if (selector.startsWith("[data-frosh-island]") && cur.attrs.has("data-frosh-island")) return cur;
    }
    return null;
  }

  querySelectorAll(selector) {
    const out = [];
    const wanted = selector.split(",").map((one) => one.trim().match(/[\w-]+(?=\[)|\[[\w-]+(?=\])/g));
    const has = (n, part) => (part[0] === "[" ? n.attrs.has(part.slice(1)) : n.#localName === part);
    const match = (n) => n.#nodeType === 1 && wanted.some((parts) => parts.every((part) => has(n, part)));
    const walk = (n) => {
      for (const c of n.childNodes) {
        if (match(c)) out.push(c);
        walk(c);
      }
    };
    walk(this);
    return out;
  }

  addEventListener(type, fn) {
    if (!this._listeners.has(type)) this._listeners.set(type, new Set());
    this._listeners.get(type).add(fn);
  }

  removeEventListener(type, fn) {
    this._listeners.get(type)?.delete(fn);
  }

  dispatch(type, event) {
    for (const fn of this._listeners.get(type) || []) fn(event);
  }
}

// What a test makes counts as sent by the server, but a clone does not.
const ownNodes = (globalThis.__froshOwnNodes = new WeakSet());

export function el(tag, attrs = {}, children = []) {
  const node = new MiniNode(1, { tagName: tag, attrs });
  ownNodes.add(node);
  for (const c of children) node.appendChild(c);
  return node;
}

// In a browser, a form has a property for each of its fields.
export function formWithFields(attrs = {}, children = []) {
  const form = el("form", attrs, children);
  const names = Object.getOwnPropertyNames(MiniNode.prototype).filter((name) => name !== "constructor");
  for (const name of [...names, "moveBefore", "ownerDocument"]) {
    Object.defineProperty(form, name, { value: el("input", { name }) });
  }
  return form;
}

export function comment(data) {
  const node = new MiniNode(8, { data });
  ownNodes.add(node);
  return node;
}

export function text(s) {
  return new MiniNode(3, { textContent: s });
}

export function parseMiniFragment(_doc, html) {
  const nodes = [];
  const tokenRe = /<([a-z0-9-]+)([^>]*)>([^<]*)<\/\1>|<([a-z0-9-]+)([^>]*)\/?>/gi;
  let m;
  while ((m = tokenRe.exec(html)) !== null) {
    const tag = m[1] || m[4];
    const attrStr = m[2] || m[5] || "";
    const inner = m[3] || "";
    const attrs = {};
    const attrRe = /([a-z0-9-]+)="([^"]*)"/gi;
    let am;
    while ((am = attrRe.exec(attrStr)) !== null) {
      attrs[am[1]] = am[2];
    }
    const children = inner ? [text(inner)] : [];
    nodes.push(el(tag, attrs, children));
  }
  return inFragment(nodes);
}

// Parsed nodes have the template's fragment as their parent.
export function inFragment(nodes) {
  const fragment = new MiniNode(11);
  for (const node of nodes) fragment.appendChild(node);
  return nodes;
}

export function createMockDoc() {
  const htmlEl = el("html");
  const head = el("head", {}, [
    el("title", {}, [text("Initial")]),
    el("meta", { name: "description", content: "old" }),
  ]);
  const body = el("body", { "f-client-nav": "true" });
  htmlEl.appendChild(head);
  htmlEl.appendChild(body);
  return inherit({
    nodeType: 9,
    documentElement: htmlEl,
    head,
    body,
    querySelectorAll: htmlEl.querySelectorAll.bind(htmlEl),
    importNode: (node) => node.cloneNode(true),
    createTreeWalker,
    childNodes: [htmlEl],
    adoptNode: (node) => node.parentNode?.removeChild(node),
    implementation: { createHTMLDocument: createMockDoc },
    addEventListener: body.addEventListener.bind(body),
    removeEventListener: body.removeEventListener.bind(body),
    dispatch: body.dispatch.bind(body),
    createElement: (tag) => {
      const node = el(tag);
      Object.defineProperty(node, "innerHTML", {
        set: (html) => {
          node.content = { childNodes: parseMiniFragment(null, html) };
        },
      });
      return node;
    },
  });
}
