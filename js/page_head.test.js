import test from "node:test";
import assert from "node:assert/strict";

import { inherit } from "./fake_browser.mjs";

// The runtime looks for the page's nonce as soon as it loads.
globalThis.document = inherit({ querySelectorAll: () => [{ nonce: "" }, { nonce: "page" }] });
const { applyHeadDelta } = await import("./page_head.js");
delete globalThis.document;

class Script {
  #nonce;
  constructor(attrs = {}, textContent = "") {
    Object.assign(this, { attrs, textContent, outcomes: {} });
    this.#nonce = attrs.nonce ?? "";
  }
  get nodeType() {
    return 1;
  }
  get localName() {
    return "script";
  }
  get nonce() {
    return this.#nonce;
  }
  set nonce(value) {
    this.#nonce = value;
  }
  getAttribute(name) {
    return this.attrs[name] ?? null;
  }
  getAttributeNames() {
    return Object.keys(this.attrs);
  }
  setAttribute(name, value) {
    this.attrs[name] = value;
  }
  removeAttribute(name) {
    delete this.attrs[name];
  }
  addEventListener(outcome, run) {
    this.outcomes[outcome] = run;
  }
  cloneNode() {
    return new Script({ ...this.attrs }, this.textContent);
  }
  isEqualNode(other) {
    return JSON.stringify([this.attrs, this.textContent]) === JSON.stringify([other.attrs, other.textContent]);
  }
}

const inline = (text, attrs) => new Script(attrs, text);
const file = (src, attrs) => new Script({ src, ...attrs });

// Records in `started` what the browser would start, and lets a test say when
// a file has arrived. It does not run if its element is in another document by
// then.
const openPage = () => {
  const children = [];
  const started = [];
  const ran = [];
  const put = (el, index, removed) => {
    children.splice(index, removed, el);
    el.parentNode = head;
    el.ownerDocument = doc;
    if (el.isNew) started.push(el);
  };
  const head = {
    children,
    childNodes: children,
    appendChild: (el) => put(el, children.length, 0),
    replaceChild: (next, el) => {
      el.parentNode = null;
      put(next, children.indexOf(el), 1);
    },
    removeChild: (el) => {
      el.parentNode = null;
      children.splice(children.indexOf(el), 1);
    },
  };
  const doc = inherit({
    head,
    createElement: () => Object.assign(new Script(), { isNew: true }),
    implementation: {
      createHTMLDocument: () => {
        const other = {};
        return Object.assign(other, { adoptNode: (el) => (el.ownerDocument = other) });
      },
    },
  });
  const named = (el) => el.getAttribute("src") ?? el.textContent;
  return {
    show: (headDelta, { policy = "", isFragment = false } = {}) =>
      applyHeadDelta(
        doc,
        { headDelta, regions: [] },
        { awaited: [], parseFragment: (_doc, elements) => [...elements], isFragment, policy },
      ),
    finish: (src, outcome = "load") => {
      const script = started.findLast((el) => named(el) === src);
      if (script.ownerDocument !== doc) return;
      if (outcome === "load") ran.push(src);
      script.outcomes[outcome]?.();
    },
    ran: () => ran,
    started: () => started.map(named),
    nonces: () => started.map((el) => el.nonce),
    head: () => children.map(named),
    elements: () => [...children],
    placeForIsland: (el, below) => {
      (globalThis.__froshHeadRecords ??= new WeakMap()).set(el, { users: 1, awaited: 0, below });
      head.replaceChild(el, below);
      return el;
    },
  };
};

// [spec:frosh:req:partials.head-scripts+1/test]
test("a page's scripts take their turns", () => {
  const page = openPage();
  page.show([
    file("deferred", { defer: "" }),
    inline("module", { type: "module" }),
    inline("first"),
    file("a"),
    file("b", { type: "text/JavaScript" }),
    file("template", { type: "text/x-template" }),
    inline("after b", { async: "" }),
    file("async", { async: "", defer: "" }),
    file("old", { nomodule: "" }),
    file("c"),
  ]);
  assert.deepEqual(page.started(), ["first", "a", "b"]);
  page.finish("a");
  assert.deepEqual(page.started(), ["first", "a", "b"]);
  page.finish("b", "error");
  const rest = ["template", "after b", "async", "old", "c", "deferred", "module"];
  assert.deepEqual(page.started(), ["first", "a", "b", ...rest]);
});

// [spec:frosh:req:partials.head-scripts+1/test]
test("a script runs only while its page is there", () => {
  const page = openPage();
  page.show([file("slow"), inline("one")]);
  page.show([inline("two")]);
  assert.deepEqual(page.started(), ["slow", "two"], "a page does not wait for files of the last one");
  page.finish("slow");
  assert.deepEqual(page.started(), ["slow", "two"]);

  page.show([file("next"), inline("two"), inline("three")]);
  page.show([file("next"), inline("three"), inline("four")]);
  assert.deepEqual(page.started(), ["slow", "two", "next"]);
  page.finish("next");
  assert.deepEqual(page.started(), ["slow", "two", "next", "three", "four"]);
  page.show([inline("four")], { isFragment: true });
  assert.equal(page.started().length, 5, "a script in the head does not run again");
  page.show([]);
  page.show([inline("four")]);
  assert.deepEqual(page.started().slice(5), ["four"], "a page shown again runs its script again");
  assert.deepEqual(page.head(), ["four"]);
});

// [spec:frosh:req:partials.head-scripts+1/test]
test("a file that arrives after its page was left does not run", () => {
  const page = openPage();
  const files = () => [file("left async", { async: "" }), file("left"), file("shared")];
  page.show(files());
  page.show([file("shared"), file("next")]);
  page.show([file("added")], { isFragment: true });
  for (const src of ["left async", "left", "shared", "next", "added"]) page.finish(src);
  assert.deepEqual(page.ran(), ["shared", "next", "added"]);

  page.show(files());
  page.finish("left");
  assert.deepEqual(page.ran().slice(3), ["left"], "the page is there again");
});

// [spec:frosh:req:partials.head-scripts+1/test]
test("a file that a fragment replaces does not run", () => {
  const page = openPage();
  page.show([file("old map", { id: "map" }), file("chart", { id: "chart" })]);
  page.show([file("new map", { id: "map" })], { isFragment: true });
  for (const src of ["old map", "chart", "new map"]) page.finish(src);
  assert.deepEqual(page.ran(), ["chart", "new map"]);
});

// [spec:frosh:req:partials.head-scripts+1/test]
test("a left script under an island's does not run", () => {
  const page = openPage();
  page.show([file("page", { id: "map" })]);
  const [below] = page.elements();
  const above = page.placeForIsland(file("island", { id: "map" }), below);
  page.show([]);
  page.finish("page");
  assert.deepEqual([page.ran(), page.elements()], [[], [above]]);
});

// [spec:frosh:req:partials.head-scripts+1/test]
// [spec:frosh:req:partials.page-head/test]
test("a script of the shell runs when it returns", () => {
  const page = openPage();
  globalThis.__froshShellHead = [inline("shell", { id: "setup" })];
  try {
    page.show([inline("page", { id: "setup" })]);
    page.show([]);
    assert.deepEqual(page.started(), ["page", "shell"]);
    assert.deepEqual(page.head(), ["shell"]);
  } finally {
    delete globalThis.__froshShellHead;
  }
});

// [spec:frosh:req:partials.head-scripts+1/test]
test("only the response's nonce earns the page's", () => {
  const scripts = () => [
    inline("trusted", { nonce: "response" }),
    inline("guessed", { nonce: "guess" }),
    file("plain"),
    file("signed", { nonce: "response" }),
  ];
  const page = openPage();
  page.show(scripts(), { policy: "script-src 'self' 'nonce-response'" });
  assert.deepEqual(page.started(), ["trusted", "guessed", "plain", "signed"]);
  assert.deepEqual(page.nonces(), ["page", "", "", "page"]);

  const strict = openPage();
  strict.show(scripts(), { policy: "script-src 'nonce-response' 'Strict-Dynamic'" });
  assert.deepEqual(strict.started(), ["trusted", "guessed", "signed"]);
  assert.deepEqual(strict.head(), ["trusted", "guessed", "plain", "signed"]);
});

// [spec:frosh:req:partials.head-scripts+1/test]
test("a strict policy admits the files whose hashes it names", () => {
  const run = (policy, integrity) => {
    const page = openPage();
    page.show([file("file", { integrity })], { policy });
    return page.started().length === 1;
  };
  const strict = "script-src 'strict-dynamic' 'SHA256-a+/=' 'sha384-b'";
  for (const integrity of ["sha256-a+/=", " sha256-a+/=?x  sha384-b\n", "sha384-b md5-c"]) {
    assert.ok(run(strict, integrity), integrity);
    assert.ok(run(`img-src 'self'; ${strict}, default-src 'self'`, integrity), integrity);
  }
  for (const integrity of ["", "md5-c", "sha256-A+/=", "sha384-b sha512-d", "sha256-"]) {
    assert.ok(!run(strict, integrity), integrity);
  }
  const elsewhere = "script-src 'strict-dynamic'; style-src 'sha384-b'";
  assert.ok(!run(elsewhere, "sha384-b"), "the hash of a style");
  assert.ok(!run(`${strict}, script-src 'strict-dynamic'`, "sha384-b"), "each policy counts");
  assert.ok(run(`${strict}; script-src-elem 'self'`, ""), "another directive is about elements");
  assert.ok(!run("default-src 'strict-dynamic'", ""), "the fallback of a missing directive");
});
