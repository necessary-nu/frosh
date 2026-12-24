import test from "node:test";
import assert from "node:assert/strict";

import { installClientNav } from "./client_nav.js";
import { markPage } from "./own_markup.js";
import { createBrowser, fakeDocument, htmlResponse, inherit, partialResponse, withNamedImages } from "./fake_browser.mjs";
import { comment, createMockDoc, el, formWithFields, inFragment, parseMiniFragment, text } from "./fake_document.mjs";
import {
  _froshIndicator,
  applyPartialResponse,
  ensureSignalHub,
  hydrateJsIslands,
  isClientNavEnabled,
  parsePartialResponse,
  updateActiveLinks,
  replaceNodes,
  unmountIslands,
} from "./runtime.js";

import { readFileSync } from "node:fs";
import { computeHeadKey } from "./page_head.js";

// What unmounts an island, as frosh-client records it.
const mountedIslands = (globalThis.__froshIslands = new WeakMap());

const region = (html, name = "main", mode = "replace") =>
  `<!--frosh-partial:${name}:${mode}-->${html}<!--/frosh-partial-->`;

const headDelta = (html) => `<template data-frosh-head-delta="true">${html}</template>`;

const pageState = (json) => `<script id="__FROSH_STATE__" type="application/json">${json}</script>`;

// [spec:frosh:req:partials.swap-modes-and-head+3/test]
// [spec:frosh:req:partials.island-reconciliation+2/test]
test("partial swaps handle replace/append/prepend, head delta, and keyed islands", () => {
  const doc = createMockDoc();
  const keptIsland = el("frosh-island", {
    "data-frosh-island": "Counter",
    "data-frosh-key": "keep-me",
    "data-frosh-hydrated": "1",
  });
  keptIsland._liveVdomToken = "LIVE_VDOM_1";
  const droppedIsland = el("frosh-island", {
    "data-frosh-island": "Banner",
    "data-frosh-key": "drop-me",
  });
  const unmounted = [];
  mountedIslands.set(droppedIsland, { cleanup: () => unmounted.push("drop-me") });

  const mainOpen = comment("frosh-partial:main:replace");
  const mainClose = comment("/frosh-partial");
  const feedOpen = comment("frosh-partial:feed:append");
  const feedClose = comment("/frosh-partial");
  const alertOpen = comment("frosh-partial:alerts:prepend");
  const alertClose = comment("/frosh-partial");

  doc.body.appendChild(mainOpen);
  doc.body.appendChild(keptIsland);
  doc.body.appendChild(droppedIsland);
  doc.body.appendChild(mainClose);

  doc.body.appendChild(feedOpen);
  doc.body.appendChild(el("li", {}, [text("first")]));
  doc.body.appendChild(feedClose);

  doc.body.appendChild(alertOpen);
  doc.body.appendChild(el("span", {}, [text("older")]));
  doc.body.appendChild(alertClose);

  const booted = [];
  const payload = partialResponse(
    headDelta('<title>Swapped</title><meta name="description" content="fresh"/>'),
    region(
      '<frosh-island data-frosh-island="Counter" data-frosh-key="keep-me"></frosh-island><p>new-body</p>',
    ),
    region("<li>second</li>", "feed", "append"),
    region("<span>newest</span>", "alerts", "prepend"),
    pageState('{"islands":[{"id":0,"name":"Counter","props":{}}]}'),
  );

  applyPartialResponse(doc, payload, {
    parseFragment: parseMiniFragment,
    bootIslands: (nodes, state) => booted.push({ count: nodes.length, state }),
  });

  const titleNode = doc.head.children.find((n) => n.tagName === "TITLE");
  assert.equal(titleNode.childNodes[0].textContent, "Swapped");
  const metaNode = doc.head.children.find((n) => n.getAttribute("name") === "description");
  assert.equal(metaNode.getAttribute("content"), "fresh");

  assert.equal(doc.body.childNodes[1], keptIsland);
  assert.equal(doc.body.childNodes[1]._liveVdomToken, "LIVE_VDOM_1");
  assert.deepEqual(unmounted, ["drop-me"]);
  assert.equal(booted.length, 1);
  assert.equal(booted[0].state.islands[0].name, "Counter");

  const feedItems = [];
  for (let n = feedOpen.nextSibling; n && n !== feedClose; n = n.nextSibling) {
    feedItems.push(n.childNodes[0].textContent);
  }
  assert.deepEqual(feedItems, ["first", "second"]);

  const alertItems = [];
  for (let n = alertOpen.nextSibling; n && n !== alertClose; n = n.nextSibling) {
    alertItems.push(n.childNodes[0].textContent);
  }
  assert.deepEqual(alertItems, ["newest", "older"]);
});

// [spec:frosh:req:partials.swap-modes-and-head+3/test]
test("a head delta replaces what the head already has", () => {
  const doc = createMockDoc();
  const sheet = el("link", { rel: "stylesheet", href: "/app.css", nonce: "" });
  const policy = el("meta", { "http-equiv": "Content-Security-Policy", content: "img-src 'self'" });
  for (const node of [
    el("meta", { "http-equiv": "refresh", content: "9000" }),
    el("meta", { "http-equiv": "refresh", content: "100" }),
    sheet,
    policy,
  ]) {
    doc.head.appendChild(node);
  }
  const swap = (delta, request) =>
    applyPartialResponse(
      doc,
      partialResponse(headDelta(delta)),
      { parseFragment: parseMiniFragment },
      request,
    );
  const contents = (pragma) =>
    doc.head.children.filter((n) => n.getAttribute("http-equiv") === pragma).map((n) => n.getAttribute("content"));
  const title = () => doc.head.children.find((n) => n.tagName === "TITLE").childNodes[0].textContent;

  for (const page of [1, 2, 3]) {
    swap(
      `<title>Page ${page}</title><meta http-equiv="refresh" content="${page}00">` +
        `<meta http-equiv="Content-Security-Policy" content="script-src 'self'">` +
        `<link rel="stylesheet" href="/app.css" nonce="n${page}"><link rel="stylesheet" href="/more.css">`,
    );
  }
  assert.deepEqual(contents("refresh"), ["9000", "300"]);
  assert.deepEqual(contents("Content-Security-Policy"), ["img-src 'self'", "script-src 'self'"]);
  const sheets = doc.head.children.filter((n) => n.tagName === "LINK");
  assert.deepEqual(sheets.map((n) => n.getAttribute("href")), ["/app.css", "/more.css"]);
  assert.equal(sheets[0], sheet, "an equal stylesheet must not load again");

  swap("", { isFragment: true });
  assert.equal(title(), "Page 3");
  swap("");
  assert.equal(title(), "Initial");
  assert.deepEqual(contents("refresh"), ["9000", "100"]);
  assert.deepEqual(contents("Content-Security-Policy"), ["img-src 'self'"]);
  assert.deepEqual(doc.head.children.filter((n) => n.tagName === "LINK"), [sheet]);
});

// [spec:frosh:req:ssr.head-dedup+1/test]
test("head elements go by the same names as on the server", () => {
  const names = JSON.parse(readFileSync(new URL("./head_identity.json", import.meta.url), "utf8"));
  for (const [html, name] of names) {
    assert.equal(computeHeadKey(parseMiniFragment(null, html)[0]), name, html);
  }
});

const readHead = (doc) =>
  doc.head.children.map(
    (n) => n.childNodes[0]?.textContent ?? ["content", "href", "src"].map((name) => n.getAttribute(name)).find(Boolean),
  );

// What islands have in the head, as frosh-client records it.
const headRecords = (globalThis.__froshHeadRecords = new WeakMap());

// A page as the server sends it. Its Heads replaced the shell's title.
const createDocWithPageHead = () => {
  const doc = createMockDoc();
  const nodes = [
    el("link", { rel: "icon", href: "/logo.svg" }),
    comment("frosh-head"),
    el("title", {}, [text("One")]),
    el("meta", { name: "robots", content: "noindex" }),
    el("link", { rel: "stylesheet", href: "/shared.css" }),
    el("style", {}, [text("one {}")]),
    comment("frosh-island-head"),
    el("style", {}, [text("island {}")]),
    comment("/frosh-head"),
    el("style", {}, [text("by a script {}")]),
  ];
  for (const node of [...doc.head.childNodes]) doc.head.removeChild(node);
  for (const node of nodes) doc.head.appendChild(node);
  return doc;
};

const navigate = (doc, delta, { body = "", isFragment = false } = {}) => {
  globalThis.__froshShellHead = "<title>Shell</title>";
  try {
    const html = partialResponse(headDelta(delta), body);
    applyPartialResponse(doc, html, { parseFragment: parseMiniFragment }, { isFragment });
  } finally {
    delete globalThis.__froshShellHead;
  }
};

// A parser puts no form in the head, but islands and earlier navigations can.
// [spec:frosh:req:partials.form-field-names+2/test]
test("a form in the head stops no navigation", () => {
  const doc = createDocWithPageHead();
  const ofIsland = formWithFields();
  headRecords.set(ofIsland, { users: 1, awaited: 0, below: null });
  doc.head.appendChild(ofIsland);
  const ofPage = formWithFields({ id: "page" });
  const go = (title, nodes) =>
    applyPartialResponse(doc, partialResponse(headDelta(title)), {
      parseFragment: (_doc, html) => (html ? inFragment([el("title", {}, [text(html)]), ...nodes]) : []),
    });
  const contents = () => {
    const forms = new Map([[ofIsland, "island's"], [ofPage, "page's"]]);
    return doc.head.children.slice(1).map((node) => forms.get(node) ?? node.childNodes[0].textContent);
  };

  go("Two", [ofPage]);
  assert.deepEqual(contents(), ["Two", "by a script {}", "island's", "page's"]);
  go("Three", [formWithFields({ id: "page" })]);
  assert.equal(contents()[0], "Three");
  assert.equal(doc.head.children.length, 5, "one form of the page and one of the island");
  go("Four", []);
  assert.deepEqual(contents(), ["Four", "by a script {}", "island's"]);
});

// [spec:frosh:req:partials.page-head/test]
test("a page takes its head elements along", () => {
  const doc = createDocWithPageHead();
  const shared = doc.head.children[3];
  const sheet = '<link rel="stylesheet" href="/shared.css">';
  navigate(doc, sheet);
  assert.deepEqual(readHead(doc), ["/logo.svg", "Shell", "/shared.css", "by a script {}"]);
  assert.equal(doc.head.children[2], shared, "a stylesheet that stays must not load again");

  navigate(doc, "<title>Two</title><style>two {}</style>");
  assert.deepEqual(readHead(doc), ["/logo.svg", "Two", "by a script {}", "two {}"]);
  navigate(doc, `${sheet}<title>Late</title>`, { isFragment: true });
  assert.deepEqual(readHead(doc), ["/logo.svg", "Late", "by a script {}", "two {}", "/shared.css"]);

  const more = region("<li>more</li>", "feed", "append");
  navigate(doc, "", { body: more });
  assert.deepEqual(readHead(doc), ["/logo.svg", "Shell", "by a script {}", "two {}", "/shared.css"]);
  navigate(doc, "");
  assert.deepEqual(readHead(doc), ["/logo.svg", "Shell", "by a script {}"]);
});

// [spec:frosh:req:partials.page-head/test]
test("a page without a head tag takes its head elements along", () => {
  const doc = createDocWithPageHead();
  // The browser starts the head at the first element that belongs there.
  for (const node of doc.head.childNodes.slice(0, 2)) doc.head.removeChild(node);
  navigate(doc, "<title>Two</title>");
  assert.deepEqual(readHead(doc), ["Two", "by a script {}"]);
});

// [spec:frosh:req:partials.page-head/test]
// [spec:frosh:req:islands.client-head+2/test]
test("islands keep their head elements over a page's", () => {
  const doc = createDocWithPageHead();
  const pageTitle = doc.head.children[1];
  const own = (content, below) => {
    const style = content.startsWith("(") ? el("title", {}, [text(content)]) : el("style", {}, [text(content)]);
    headRecords.set(style, { users: 1, awaited: 0, below });
    return style;
  };
  const title = own("(3) One", pageTitle);
  doc.head.replaceChild(title, pageTitle);
  const theme = own("theme {}", null);
  doc.head.appendChild(theme);

  const template = el("template", { "data-frosh-client-head": "true" });
  template.content = el("div", {}, [
    el("style", {}, [text("theme {}")]),
    el("style", {}, [text("late {}")]),
    el("script", { src: "/late.js" }),
  ]);
  const late = el("frosh-island", { "data-frosh-island": "Late" }, [template]);
  doc.body.appendChild(late);

  navigate(doc, "<title>Two</title>");
  const kept = ["/logo.svg", "(3) One", "by a script {}", "theme {}"];
  assert.deepEqual(readHead(doc), [...kept, "late {}", "/late.js"]);
  assert.equal(headRecords.get(title).below.childNodes[0].textContent, "Two");
  assert.deepEqual(headRecords.get(theme), { users: 2, awaited: 1, below: null });

  doc.body.removeChild(late);
  navigate(doc, "<style>theme {}</style>");
  assert.deepEqual(readHead(doc), kept);
  assert.equal(headRecords.get(title).below.childNodes[0].textContent, "Shell");
  assert.deepEqual(headRecords.get(theme), { users: 1, awaited: 0, below: theme });
  navigate(doc, "");
  assert.deepEqual(headRecords.get(theme), { users: 1, awaited: 0, below: null });
});

// [spec:frosh:req:security.user-html/test]
// [spec:frosh:req:partials.response-parts/test]
test("text inside a region never ends or adds a part", () => {
  const forged = [
    "</title>",
    "<!--/frosh-partial-->",
    region("<img src=x onerror=alert(1)>"),
    headDelta("<title>Forged</title>"),
    '<template data-frosh-slot="0"></template>',
    pageState('{"islands":[{"id":0}]}'),
    "<!--frosh-part-0000000000000000-->",
  ].join("");
  const user = `<svg><title><p title='${forged}'></p></title></svg><!--x--!><p title='-->${forged}'>`;
  const slots = `<template data-frosh-slot="1">${region(user, "inner")}</template>`;
  const state = '{"islands":[{"id":7}]}';
  const delta = "<title>Real</title><script>'</template>'</script>";

  const regions = [region(user), region("<b></b>", "side:bar", "append")];
  const parsed = parsePartialResponse(
    `${partialResponse(headDelta(delta), ...regions, slots, pageState(state))}\n`,
  );
  assert.deepEqual(parsed, {
    headDelta: delta,
    regions: [
      { name: "main", mode: "replace", html: user },
      { name: "side:bar", mode: "append", html: "<b></b>" },
    ],
    slots,
    state: { islands: [{ id: 7 }] },
    stateJson: state,
  });

  const page = parsePartialResponse(`<p title='${forged}'>`);
  assert.deepEqual(page.regions, [], "only frosh writes parts");
});

// [spec:frosh:req:security.user-html/test]
test("an element's id cannot stand in for a hook", async () => {
  const doc = createMockDoc();
  doc.body.appendChild(comment("frosh-partial:main:replace"));
  doc.body.appendChild(comment("/frosh-partial"));
  const link = el("a", { href: "/next" });
  doc.body.appendChild(link);
  const page = partialResponse(
    region('<frosh-js-island data-frosh-js-island="Probe" data-frosh-js-id="0"></frosh-js-island>'),
    pageState(
      '{"islands":[{"id":0,"name":"A","props":{}}],"js_islands":[{"id":0,"module":"Probe","props":{}}]}',
    ),
  );
  const ids = ["parseFragment", "bootIslands", "importer", "jsManifest", "env"];
  const browser = createBrowser(doc, {
    url: "/",
    respond: () => htmlResponse(page),
    // A browser exposes every element with an id as a window property.
    ...Object.fromEntries(ids.map((id) => [id, el("a", { id })])),
  });
  const detach = installClientNav(browser.env);
  globalThis.__froshJsManifest = {
    Probe: "data:text/javascript,export const mount = (el) => el.setAttribute('data-mounted', '1');",
  };
  try {
    await browser.click(link);
    const island = doc.body.querySelectorAll("[data-frosh-js-island][data-frosh-js-id]")[0];
    await until(() => island.getAttribute("data-mounted"));
    assert.equal(island.getAttribute("data-mounted"), "1");
  } finally {
    detach();
    delete globalThis.__froshJsManifest;
    delete globalThis.__froshSignals;
  }
});

// [spec:frosh:req:security.user-html/test]
test("page state is read from the server's script only", async () => {
  const script = { textContent: '{"js_islands":[{"id":0,"module":"/own.js","props":{}}]}' };
  const island = el("frosh-js-island", { "data-frosh-js-island": "/own.js", "data-frosh-js-id": "0" });
  const doc = createMockDoc();
  doc.body.appendChild(island);
  doc.getElementById = () => ({ textContent: '{"js_islands":[{"id":0,"module":"/forged.js","props":{}}]}' });
  inherit({ querySelector: (selector) => (selector.startsWith("script") ? script : null) }, doc);
  const imported = [];
  const importer = async (url) => {
    imported.push(url);
    return { mount: () => {} };
  };
  await hydrateJsIslands(doc, null, null, { env: {}, importer });
  assert.deepEqual(imported, ["/own.js"]);
});

// A live island that records its unmount, as the WASM and JS runtimes leave one.
function liveIsland(component, key, unmounted, children = []) {
  const node = el("frosh-island", { "data-frosh-island": component, "data-frosh-hydrated": "1" }, children);
  if (key) node.setAttribute("data-frosh-key", key);
  mountedIslands.set(node, { cleanup: () => unmounted.push(key || component) });
  return node;
}

function incomingIsland(component, key, children = []) {
  return el("frosh-island", { "data-frosh-island": component, "data-frosh-key": key }, children);
}

// [spec:frosh:req:security.inserted-html+1/test]
test("a copy of the server's markup stands in for nothing", async () => {
  const doc = createMockDoc();
  const live = liveIsland("Counter", "count", []);
  const sent = [comment("frosh-partial:main:replace"), live, comment("/frosh-partial")];
  const chart = el("frosh-js-island", { "data-frosh-js-island": "Chart", "data-frosh-js-id": "0" });
  const template = el("template", { "data-frosh-client-head": "true" });
  template.content = el("div", {}, [el("style", {}, [text("copied {}")])]);
  const copyInto = (parent) => {
    for (const node of [...sent, chart]) parent.appendChild(node.cloneNode());
    const head = template.cloneNode();
    head.content = template.content;
    parent.appendChild(el("frosh-island", { "data-frosh-island": "Menu" })).appendChild(head);
  };
  markPage(doc);
  const [note, aside] = [el("p"), el("aside")];
  copyInto(note);
  copyInto(aside);
  for (const node of [sent[0], note, ...sent.slice(1), aside]) doc.body.appendChild(node);

  const island = '<frosh-island data-frosh-island="Counter" data-frosh-key="count"></frosh-island>';
  navigate(doc, "", { body: region(`${island}<h1>next</h1>`) });
  const [start, first, second, end] = doc.body.childNodes;
  assert.deepEqual([start, first, second.localName, end], [sent[0], live, "h1", sent[2]]);
  assert.equal(aside.childNodes.length, 5, "the copied region stays as it is");
  assert.ok(!readHead(doc).includes("copied {}"));

  const imported = [];
  const importer = async (url) => imported.push(url);
  const state = { js_islands: [{ id: 0, module: "Chart", props: {} }] };
  await hydrateJsIslands([aside], state, { Chart: "/chart.js" }, { env: {}, importer });
  assert.deepEqual(imported, []);
});

// [spec:frosh:req:partials.island-reconciliation+2/test]
test("a kept island keeps the islands in its slot", () => {
  const unmounted = [];
  const nested = liveIsland("Counter", null, unmounted);
  const shell = liveIsland("SlotShell", "shell", unmounted, [el("div", {}, [nested])]);
  const banner = liveIsland("Banner", null, unmounted);

  const incomingNested = incomingIsland("Counter", "inner");
  const region = el("div", {}, [shell, banner]);
  const incoming = [el("p"), incomingIsland("SlotShell", "shell", [incomingNested])];
  const shown = replaceNodes(region, [shell, banner], incoming, null);
  assert.equal(shown[1], shell);
  assert.equal(nested.parentNode.parentNode, shell);
  assert.deepEqual(unmounted, ["Banner"]);
});

// [spec:frosh:req:partials.island-reconciliation+2/test]
test("a key matches one live island of the same component", () => {
  const unmounted = [];
  const counter = liveIsland("Counter", "panel", unmounted);
  const chart = liveIsland("Chart", "row", unmounted);
  const pending = incomingIsland("Counter", "late");

  const clock = incomingIsland("Clock", "panel");
  const rows = [incomingIsland("Chart", "row"), incomingIsland("Chart", "row")];
  const late = incomingIsland("Counter", "late");
  const region = el("div", {}, [counter, chart, pending]);
  const shown = replaceNodes(region, [...region.childNodes], [clock, ...rows, late], null);
  assert.deepEqual(shown, [clock, chart, rows[1], late]);
  assert.deepEqual(region.childNodes, shown);
  assert.deepEqual(unmounted, ["panel"]);
});

// [spec:frosh:req:partials.kept-island-props/test]
test("a kept island gets the id of its new props without leaving the page", () => {
  const unmounted = [];
  const cart = liveIsland("Cart", "cart", unmounted);
  cart.setAttribute("data-frosh-id", "0");
  const wrapper = el("section", {}, [cart]);
  const incoming = incomingIsland("Cart", "cart");
  incoming.setAttribute("data-frosh-id", "7");
  const newWrapper = el("section", {}, [incoming]);
  const moves = [];
  const moveBefore = (node, before) => {
    moves.push([node, node.isConnected]);
    newWrapper.insertBefore(node, before);
  };
  inherit({ moveBefore }, newWrapper);

  replaceNodes(el("div", {}, [wrapper]), [wrapper], [newWrapper], null);
  assert.deepEqual(moves, [[cart, true]]);
  assert.deepEqual(newWrapper.childNodes, [cart]);
  assert.equal(cart.getAttribute("data-frosh-id"), "7");
  assert.equal(cart.getAttribute("data-frosh-hydrated"), "kept");
  assert.deepEqual(unmounted, []);
});

// [spec:frosh:req:partials.form-field-names+2/test]
test("a form around a JS island may have fields of any name", async () => {
  const log = [];
  const islands = ["Form", "Next"].map((module, id) => {
    const attrs = { "data-frosh-js-island": module, "data-frosh-js-id": String(id) };
    return id === 0 ? formWithFields(attrs) : el("frosh-js-island", attrs);
  });
  const page = el("div", {}, islands);
  const js_islands = islands.map((_, id) => ({ id, module: ["Form", "Next"][id], props: {} }));
  const importer = async (url) => ({
    mount: () => {
      log.push(`${url} mounted`);
      return () => log.push(`${url} unmounted`);
    },
  });
  const manifest = { Form: "form", Next: "next" };
  assert.equal(await hydrateJsIslands(page, { js_islands }, manifest, { env: {}, importer }), 2);
  unmountIslands([page]);
  unmountIslands([page]);
  assert.deepEqual(log, ["form mounted", "next mounted", "form unmounted", "next unmounted"]);
});

// [spec:frosh:req:partials.form-field-names+2/test]
test("a form in a region may have fields of any name", async () => {
  const doc = createMockDoc();
  const unmounted = [];
  const [left, kept] = [liveIsland("Left", "left", unmounted), liveIsland("Kept", "kept", unmounted)];
  const oldForm = formWithFields({}, [left, el("p", {}, [kept])]);
  for (const node of [comment("frosh-partial:main:replace"), oldForm, comment("/frosh-partial")]) {
    doc.body.appendChild(node);
  }

  const part = [comment("frosh-partial:part:append"), comment("/frosh-partial")];
  const chart = el("frosh-js-island", { "data-frosh-js-island": "/chart.js", "data-frosh-js-id": "0" });
  const newForm = formWithFields({}, [...part, chart, incomingIsland("Kept", "kept")]);
  const added = formWithFields();
  const parts = { "main form": [newForm], "part form": [added] };
  const booted = [];
  const mounted = [];
  globalThis.__froshHydrateRoot = (root) => booted.push(root);
  const swap = (...regions) => {
    const state = pageState('{"islands":[{"id":0}],"js_islands":[{"id":0,"module":"/chart.js","props":{}}]}');
    applyPartialResponse(doc, partialResponse(...regions, state), {
      env: {},
      parseFragment: (_doc, html) => inFragment(parts[html] ?? []),
      importer: async () => ({ mount: (island) => void mounted.push(island) }),
    });
  };
  try {
    swap(region("main form"));
    assert.deepEqual(unmounted, ["left"]);
    assert.ok(newForm.childNodes.includes(kept), "an island moves into the new form");
    assert.ok(booted.length === 1 && booted[0] === newForm);
    swap(region("part form", "part", "append"));
    assert.ok(newForm.childNodes[1] === added, "a region in a form is swapped");
    await new Promise((resolve) => setTimeout(resolve, 0));
    assert.ok(mounted.length === 1 && mounted[0] === chart);
    assert.equal(isClientNavEnabled(kept), true, "the body is asked past the form");
  } finally {
    delete globalThis.__froshHydrateRoot;
  }
});

// [spec:frosh:req:partials.kept-island-props/test]
test("kept js islands take new props if they can", async () => {
  const log = [];
  const handle = (name) => ({
    mount: (_el, props) => {
      log.push(`${name} mounted with ${props.n}`);
      return {
        update: (next) => {
          if (next.n === "bad") throw new Error("cannot show this");
          log.push(`${name} updated to ${next.n}`);
        },
        unmount: () => log.push(`${name} unmounted`),
      };
    },
  });
  const modules = {
    Chart: handle("Chart"),
    Broken: handle("Broken"),
    Same: handle("Same"),
    Plain: {
      mount: (_el, props) => {
        log.push(`Plain mounted with ${props.n}`);
        return () => log.push("Plain unmounted");
      },
    },
    Library: { mount: () => ({ update: () => log.push("a library object is no handle") }) },
  };
  const names = Object.keys(modules);
  const env = { __froshJsManifest: Object.fromEntries(names.map((name) => [name, name])) };
  const importer = async (name) => modules[name];
  const islands = (order) =>
    order.map((name) =>
      el("frosh-js-island", {
        "data-frosh-js-island": name,
        "data-frosh-js-id": String(order.indexOf(name)),
        "data-frosh-key": name,
      }),
    );
  const state = (order, props) => ({
    js_islands: order.map((module, id) => ({ id, module, props: props[module] ?? { n: 1 } })),
  });

  const page = el("div", {}, islands(names));
  await hydrateJsIslands(page, state(names, {}), null, { env, importer });
  log.length = 0;

  const reversed = names.toReversed();
  const kept = [...page.childNodes];
  replaceNodes(page, kept, islands(reversed), null);
  assert.deepEqual(page.childNodes, kept.toReversed());
  const errors = [];
  const { error } = console;
  console.error = (message) => errors.push(message);
  const next = state(reversed, { Chart: { n: 2 }, Broken: { n: "bad" }, Plain: { n: 2 }, Library: { n: 2 } });
  try {
    await hydrateJsIslands(page, next, null, { env, importer });
    await hydrateJsIslands(page, state(names, { Chart: { n: 3 } }), null, { env, importer });
  } finally {
    console.error = error;
  }
  assert.deepEqual(log, ["Chart updated to 2"]);
  assert.match(errors.join(), /^frosh: JS island `Broken` \(\d\) failed to take its new props:$/);

  replaceNodes(page, [...page.childNodes], [], null);
  assert.deepEqual(log.slice(1).sort(), [
    "Broken unmounted",
    "Chart unmounted",
    "Plain unmounted",
    "Same unmounted",
  ]);
});

// [spec:frosh:req:partials.island-reconciliation+2/test]
test("a js island is not left mounted once its page is gone", async () => {
  const log = [];
  const island = (id, name) =>
    el("frosh-js-island", { "data-frosh-js-island": name, "data-frosh-js-id": id });
  const slowModule = island("0", "SlowModule");
  const slowMount = island("1", "SlowMount");
  const kept = island("2", "Kept");
  const page = el("div", {}, [slowModule, slowMount, kept]);
  const state = {
    js_islands: ["SlowModule", "SlowMount", "Kept"].map((module, id) => ({ id, module, props: {} })),
  };
  let loadModule;
  let finishMount;
  const modules = {
    SlowModule: { mount: () => log.push("SlowModule mounted") },
    SlowMount: {
      mount: () => {
        log.push("SlowMount mounted");
        return new Promise((resolve) => {
          finishMount = () => resolve(() => log.push("SlowMount cleaned up"));
        });
      },
    },
    Kept: { mount: () => () => log.push("Kept cleaned up") },
  };
  const hydrating = hydrateJsIslands(page, state, null, {
    env: { __froshJsManifest: { SlowModule: "/SlowModule", SlowMount: "/SlowMount", Kept: "/Kept" } },
    importer: (url) => {
      const mod = modules[url.slice(1)];
      if (mod !== modules.SlowModule) return mod;
      return new Promise((resolve) => {
        loadModule = () => resolve(mod);
      });
    },
  });
  const settle = () => new Promise((resolve) => setTimeout(resolve, 0));
  await settle();
  page.removeChild(slowModule);
  loadModule();
  await settle();
  page.removeChild(slowMount);
  finishMount();

  assert.equal(await hydrating, 1);
  assert.deepEqual(log, ["SlowMount mounted", "SlowMount cleaned up"]);
  assert.equal(typeof mountedIslands.get(kept).cleanup, "function");
});

// [spec:frosh:req:partials.client-nav/test]
// [spec:frosh:req:partials.f-partial-and-transitions/test]
// [spec:frosh:req:partials.indicator-and-active-links+2/test]
// [spec:frosh:req:partials.ancestor-aria-current/test]
test("client nav handles opt-out, f-partial, transitions, indicator, and active links", async () => {
  const doc = createMockDoc();
  const optedOut = el("div", { "f-client-nav": "false" });
  const optOutLink = el("a", { href: "/full" });
  optedOut.appendChild(optOutLink);
  doc.body.appendChild(optedOut);
  assert.equal(isClientNavEnabled(optOutLink), false);

  const navLink = el("a", {
    href: "/docs/intro",
    "f-partial": "/partials/docs-intro",
    "f-view-transition": "true",
  });
  const parentLink = el("a", { href: "/docs" });
  doc.body.appendChild(parentLink);
  doc.body.appendChild(navLink);
  assert.equal(isClientNavEnabled(navLink), true);

  const open = comment("frosh-partial:body:replace");
  const close = comment("/frosh-partial");
  doc.body.appendChild(open);
  doc.body.appendChild(el("p", {}, [text("before")]));
  doc.body.appendChild(close);

  const indicatorStates = [];
  const unsub = _froshIndicator.subscribe((v) => indicatorStates.push(v));

  let transitions = 0;
  const startViewTransition = (cb) => {
    transitions += 1;
    cb();
    return { ready: Promise.resolve(), updateCallbackDone: Promise.resolve() };
  };
  inherit({ startViewTransition }, doc);

  const browser = createBrowser(doc, {
    url: "/",
    respond: async (_url, init) => {
      assert.equal(doc.documentElement.getAttribute("data-frosh-loading"), "true");
      assert.equal(init.headers["Frosh-Partial"], "true");
      return htmlResponse(partialResponse(region("<p>after</p>", "body")));
    },
  });
  const detach = installClientNav(browser.env);
  await browser.click(navLink);
  unsub();

  assert.deepEqual(browser.requests, ["GET /partials/docs-intro"]);
  assert.equal(browser.address(), "/docs/intro");
  assert.equal(transitions, 1);
  assert.deepEqual(indicatorStates, [true, false]);
  assert.equal(doc.documentElement.getAttribute("data-frosh-loading"), null);
  assert.equal(navLink.getAttribute("data-current"), "true");
  assert.equal(navLink.getAttribute("aria-current"), "page");
  assert.equal(parentLink.getAttribute("data-ancestor"), "true");
  assert.equal(parentLink.getAttribute("aria-current"), "true");

  const slotLink = el("a", { href: "/docs/intro" });
  const oldLink = el("a", { href: "/", "data-current": "true", "aria-current": "page" });
  browser.env.__froshMarkLinks(el("div", {}, [slotLink, oldLink]));
  assert.equal(slotLink.getAttribute("aria-current"), "page");
  assert.equal(oldLink.getAttribute("data-current"), null);
  assert.equal(oldLink.getAttribute("aria-current"), "true");

  await browser.click(optOutLink);
  assert.deepEqual(browser.pageLoads, ["/full"]);
  assert.equal(browser.requests.length, 1);
  detach();

  updateActiveLinks(doc, "/");
  assert.equal(navLink.getAttribute("data-current"), null);
  assert.equal(parentLink.getAttribute("data-ancestor"), null);
  assert.equal(parentLink.getAttribute("aria-current"), null);
});

// [spec:frosh:req:partials.indicator-and-active-links+2/test]
// [spec:frosh:req:partials.ancestor-aria-current/test]
test("links get the marks they have from the server", () => {
  const cases = JSON.parse(readFileSync(new URL("./active_links.json", import.meta.url), "utf8"));
  for (const [path, links] of Object.entries(cases)) {
    for (const [href, mark] of Object.entries(links)) {
      const doc = createMockDoc();
      const link = doc.body.appendChild(el("a", { href }));
      updateActiveLinks(doc, `https://app.example${path}?q=1#top`);
      const label = `${JSON.stringify(href)} on ${path}`;
      assert.equal(link.getAttribute("aria-current"), mark, label);
      assert.equal(link.getAttribute("data-current"), mark === "page" ? "true" : null, label);
      assert.equal(link.getAttribute("data-ancestor"), mark === "true" ? "true" : null, label);
    }
  }
});

// A page opting into client navigation on an inner frame rather than <body>.
function createInnerFrameDoc() {
  const doc = createMockDoc();
  doc.body.removeAttribute("f-client-nav");
  const link = el("a", { href: "/ledger/drafts/7" });
  const frame = el("div", { "f-client-nav": "true" }, [
    link,
    comment("frosh-partial:main:replace"),
    el("p", {}, [text("/ledger")]),
    comment("/frosh-partial"),
  ]);
  doc.body.appendChild(frame);
  return { doc, frame, link };
}

function regionText(frame) {
  return frame.children.find((n) => n.tagName === "P").childNodes[0].textContent;
}

// [spec:frosh:req:partials.client-nav/test]
async function traversalSwapsBelowBody(navigationApi) {
  const { doc, frame, link } = createInnerFrameDoc();
  const browser = createBrowser(doc, {
    url: "/ledger?year=2026",
    navigationApi,
    respond: (url) => htmlResponse(partialResponse(region(`<p>${url}</p>`))),
  });
  const detach = installClientNav(browser.env);
  await browser.click(link);
  assert.equal(regionText(frame), "/ledger/drafts/7");
  await browser.traverse(-1);
  assert.equal(regionText(frame), "/ledger?year=2026", "back to the page load's entry");
  await browser.traverse(1);
  assert.equal(regionText(frame), "/ledger/drafts/7", "forward to the navigation's entry");

  browser.env.history.pushState({ tab: "lines" }, "", "/ledger/drafts/7?tab=lines");
  assert.equal(browser.requests.length, 3);
  await browser.traverse(-1);
  assert.equal(browser.requests.length, 4, "back from another's entry to frosh's");
  await browser.traverse(1);
  assert.equal(browser.requests.length, 4, "forward to an entry other code pushed");
  assert.deepEqual([browser.pageLoads, browser.errors], [[], []]);
  detach();
}

// [spec:frosh:req:partials.form-field-names+2/test]
async function namedImagesHideNothing(navigationApi) {
  const { doc, frame, link } = createInnerFrameDoc();
  const form = el("form", { action: "/save", method: "post" });
  frame.appendChild(form);
  const replaced = [];
  inherit(
    {
      title: "",
      startViewTransition: (swap) => ({ ready: Promise.resolve(), updateCallbackDone: Promise.resolve(swap()) }),
      adoptNode: (node) => node,
      replaceChild: (node) => replaced.push(node),
    },
    doc,
  );
  link.setAttribute("f-view-transition", "true");
  const browser = createBrowser(doc, {
    url: "/ledger",
    navigationApi,
    respond: (url, { method }) =>
      htmlResponse(method === "POST" ? "<p>saved</p>" : partialResponse(region(`<p>${url}</p>`), headDelta(""))),
  });
  browser.env.document = withNamedImages(doc);
  browser.env.DOMParser = class {
    parseFromString = () => withNamedImages(fakeDocument({ documentElement: "saved" }));
  };
  const detach = installClientNav(browser.env);
  await browser.click(link);
  assert.equal(regionText(frame), "/ledger/drafts/7");
  assert.ok(doc.activeElement === doc.body);
  await browser.traverse(-1);
  assert.equal(regionText(frame), "/ledger");
  await browser.submit(form);
  assert.deepEqual(replaced, ["saved"]);
  assert.equal(doc.documentElement.getAttribute("data-frosh-loading"), null);
  assert.deepEqual([browser.pageLoads, browser.errors], [[], []]);
  detach();
}

async function traversalIsLeftAlone(navigationApi) {
  const doc = createMockDoc();
  doc.body.removeAttribute("f-client-nav");
  const browser = createBrowser(doc, { url: "/about", navigationApi, respond: assert.fail });
  const detach = installClientNav(browser.env);
  browser.env.history.pushState(null, "", "/about?section=2");
  await browser.traverse(-1);
  assert.deepEqual(browser.requests, []);
  detach();
}

// [spec:frosh:syn:partials.marker-format+1/test]
async function colonNamedRegionIsSwapped(navigationApi) {
  const doc = createMockDoc();
  const link = el("a", { href: "/thread" });
  const frame = el("div", {}, [
    comment("frosh-partial:comment:42:replace"),
    el("p", {}, [text("old")]),
    comment("/frosh-partial"),
  ]);
  doc.body.appendChild(link);
  doc.body.appendChild(frame);
  const browser = createBrowser(doc, {
    url: "/",
    navigationApi,
    respond: () => htmlResponse(partialResponse(region("<p>new</p>", "comment:42"))),
  });
  const detach = installClientNav(browser.env);
  await browser.click(link);
  assert.equal(regionText(frame), "new");
  detach();
}

// [spec:frosh:req:partials.landing+1/test]
async function unswappableResponseLoads(navigationApi) {
  const { doc, frame, link } = createInnerFrameDoc();
  let answer;
  const browser = createBrowser(doc, {
    url: "/ledger",
    navigationApi,
    respond: () => answer(),
  });
  const detach = installClientNav(browser.env);
  const unswappable = {
    "no region": () => htmlResponse("<h1>Not found</h1>", { status: 404 }),
    "another page's region": () => htmlResponse(partialResponse(region("<p>x</p>", "other"))),
    "a text file": () => new Response(region("<p>source</p>")),
    "a JSON response": () => Response.json({ comment: region("<p>markup</p>") }),
    "a failed connection": () => Promise.reject(new TypeError("Failed to fetch")),
  };
  for (const [name, respond] of Object.entries(unswappable)) {
    answer = respond;
    browser.pageLoads.length = 0;
    await browser.click(link);
    assert.deepEqual(browser.pageLoads, ["/ledger/drafts/7"], name);
    assert.equal(browser.address(), "/ledger", `${name}: the address waits for the page`);
    assert.equal(regionText(frame), "/ledger", name);
  }
  assert.equal(doc.documentElement.getAttribute("data-frosh-loading"), null);

  answer = () => htmlResponse("signed out", { url: "/login" });
  browser.pageLoads.length = 0;
  await browser.click(link);
  assert.deepEqual(browser.pageLoads, ["/login"], "a redirect is not followed twice");

  answer = () => htmlResponse(partialResponse(region("<p>pwn</p>")), { url: "https://evil.example/pwn" });
  browser.pageLoads.length = 0;
  await browser.click(link);
  assert.deepEqual(browser.pageLoads, ["https://evil.example/pwn"], "another site's answer");
  assert.equal(regionText(frame), "/ledger");

  answer = () => htmlResponse(partialResponse(region("<p>Server error</p>")), { status: 500 });
  await browser.click(link);
  assert.equal(regionText(frame), "Server error", "an error page's own region is swapped");
  assert.equal(browser.address(), "/ledger/drafts/7");

  answer = () => new Response("gone", { status: 410 });
  browser.pageLoads.length = 0;
  await browser.traverse(-1);
  assert.deepEqual(browser.pageLoads, ["reload"], "a traversal's entry is already current");
  answer = () => Promise.reject(new TypeError("Failed to fetch"));
  await browser.traverse(1);
  assert.deepEqual(browser.pageLoads, ["reload", "reload"], "a traversal without a connection");
  assert.deepEqual(browser.errors, []);
  detach();
}

// [spec:frosh:req:partials.landing+1/test]
async function postIsSentOnce(navigationApi, t) {
  const doc = createMockDoc();
  const form = el("form", { action: "/export", method: "POST" });
  doc.body.appendChild(form);
  const saved = [];
  const createElement = () => ({
    click() {
      saved.push(this.download);
    },
  });
  inherit({ createElement }, doc);
  let answer;
  const browser = createBrowser(doc, { url: "/", navigationApi, respond: () => answer() });
  const detach = installClientNav(browser.env);
  const reported = t.mock.method(console, "error", () => {});

  answer = () => Promise.reject(new TypeError("Failed to fetch"));
  await browser.submit(form);
  assert.equal(reported.mock.callCount(), 1);
  answer = () => new Response(null, { status: 204 });
  await browser.submit(form);
  assert.deepEqual(saved, []);
  const headers = {
    "content-type": "text/csv",
    "content-disposition": 'attachment; filename="report.csv"',
  };
  answer = () => new Response("a,b", { headers });
  await browser.submit(form);
  assert.deepEqual(saved, ["report.csv"]);
  assert.equal(browser.address(), "/", "the page stays");

  answer = () => htmlResponse("signed in", { url: "/home" });
  await browser.submit(form);
  assert.equal(browser.requests.length, 4);
  assert.deepEqual(browser.pageLoads, ["/home"], "a redirect leads to a page to load");
  detach();
}

// [spec:frosh:req:partials.navigation-order+3/test]
async function lateResponseIsIgnored(navigationApi) {
  const { doc, frame, link: slowLink } = createInnerFrameDoc();
  const fastLink = el("a", { href: "/fast" });
  frame.appendChild(fastLink);
  const answers = new Map();
  const signals = [];
  const browser = createBrowser(doc, {
    url: "/ledger",
    navigationApi,
    respond: (url, { signal }) => {
      signals.push(signal);
      return new Promise((resolve) => answers.set(url, resolve));
    },
  });
  const detach = installClientNav(browser.env);
  const settle = () => new Promise((resolve) => setTimeout(resolve, 0));
  const answer = async (url) => {
    answers.get(url)(htmlResponse(partialResponse(region(`<p>${url}</p>`))));
    await settle();
  };
  const shown = () => [browser.address(), regionText(frame), _froshIndicator.value];

  void browser.click(slowLink);
  void browser.click(fastLink);
  assert.deepEqual(signals.map((signal) => signal.aborted), [true, false], "the first is given up");
  await answer("/ledger/drafts/7");
  assert.deepEqual(shown(), ["/ledger", "/ledger", true], "still waiting for /fast");
  await answer("/fast");
  assert.deepEqual(shown(), ["/fast", "/fast", false]);

  void browser.traverse(-1);
  await settle();
  void browser.traverse(1);
  await settle();
  await answer("/fast");
  await answer("/ledger");
  assert.deepEqual(shown(), ["/fast", "/fast", false], "a traversal's late response");

  void browser.click(slowLink);
  void browser.traverse(-1);
  await settle();
  await answer("/ledger");
  await answer("/ledger/drafts/7");
  assert.deepEqual(shown(), ["/ledger", "/ledger", false], "a traversal cancels a navigation");
  assert.deepEqual([browser.pageLoads, browser.errors], [[], []]);
  detach();
}

// [spec:frosh:req:partials.navigation-order+3/test]
async function reloadWaitsForNewerNavigation(navigationApi) {
  // `attributes` make the link one that the browser follows itself.
  const loadsAfter = async (newer, attributes) => {
    const { doc, frame, link } = createInnerFrameDoc();
    const answers = new Map();
    const browser = createBrowser(doc, {
      url: "/ledger",
      navigationApi,
      respond: (url) => new Promise((resolve) => answers.set(url, resolve)),
    });
    const detach = installClientNav(browser.env);
    const settle = () => new Promise((resolve) => setTimeout(resolve, 0));
    const answer = async (url, response) => {
      answers.get(url)(response);
      await settle();
    };
    const page = () => htmlResponse(partialResponse(region("<p>new</p>")));
    void browser.click(link);
    await answer("/ledger/drafts/7", page());
    void browser.traverse(-1);
    await settle();
    for (const [name, value] of Object.entries(attributes ?? {})) link.setAttribute(name, value);
    void browser.click(link);
    await answer("/ledger", htmlResponse("<p>no region</p>"));
    if (!attributes) {
      assert.deepEqual(browser.pageLoads, [], "the newer navigation goes on");
      await answer("/ledger/drafts/7", newer ?? page());
    }
    detach();
    return [browser.address(), regionText(frame), ...browser.pageLoads];
  };
  assert.deepEqual(await loadsAfter(), ["/ledger/drafts/7", "new"]);
  assert.deepEqual(await loadsAfter(new Response(null, { status: 204 })), ["/ledger", "new", "reload"]);
  assert.deepEqual(await loadsAfter(null, { "f-client-nav": "false" }), ["/ledger", "new", "/ledger/drafts/7"]);
  assert.deepEqual(await loadsAfter(null, { download: "" }), ["/ledger", "new", "/ledger/drafts/7"]);
  assert.deepEqual(await loadsAfter(null, { href: "mailto:a@example.com" }), ["/ledger", "new", "mailto:a@example.com", "reload"]);
  const elsewhere = await loadsAfter(htmlResponse("<p>no region</p>"));
  assert.deepEqual(elsewhere, ["/ledger", "new", "/ledger/drafts/7"], "the browser loads that one");
}

// [spec:frosh:req:partials.form-submission+1/test]
async function formIsSentAsTheBrowserWould(navigationApi) {
  const { doc, frame, link } = createInnerFrameDoc();
  const button = el("button", { name: "act", value: "save" });
  const form = formWithFields({ action: "/notes?old=1", method: "POST" }, [button]);
  button.form = form;
  frame.appendChild(form);
  const sent = [];
  const browser = createBrowser(doc, {
    url: "/ledger",
    navigationApi,
    respond: (url, { method, body }) => {
      sent.push([method, url, body]);
      return htmlResponse(partialResponse(region("<p>sent</p>")));
    },
  });
  const detach = installClientNav(browser.env);
  const data = new FormData();
  data.set("note", "one\ntwo");
  data.set("act", "save");
  const encoded = "note=one%0D%0Atwo&act=save";
  const submit = async (attrs = {}, buttonAttrs = {}) => {
    form.attrs = new Map(Object.entries({ action: "/notes?old=1", method: "POST", ...attrs }));
    button.attrs = new Map(Object.entries(buttonAttrs));
    sent.length = 0;
    await browser.submit(form, { submitter: button, data });
    return sent.map(([method, url, body]) => [method, url, body && String(body)]);
  };

  assert.deepEqual(await submit(), [["POST", "/notes?old=1", encoded]]);
  assert.ok(sent[0][2] instanceof URLSearchParams, "which sets the content type");
  await submit({}, { formenctype: "multipart/form-data" });
  assert.equal(sent[0][2], data);

  const [[, getUrl]] = await submit({ method: "get", "f-partial": "/notes/list?view=1" });
  assert.equal(getUrl, `/notes/list?view=1&${encoded}`);
  assert.equal(browser.address(), `/notes?${encoded}`);

  const elsewhere = { "f-partial": "/notes/list" };
  assert.equal((await submit(elsewhere, { formaction: "/notes/draft" }))[0][1], "/notes/draft");
  assert.equal((await submit(elsewhere, { "f-partial": "/notes/row" }))[0][1], "/notes/row");
  assert.equal(regionText(frame), "sent");

  assert.deepEqual(await submit({ enctype: "text/plain" }), []);
  assert.deepEqual(await submit({ target: "preview" }), []);
  assert.deepEqual(await submit({}, { "f-client-nav": "false" }), []);
  link.setAttribute("target", "preview");
  await browser.click(link);
  assert.deepEqual(sent, [], "a named target is another window");
  detach();
}

// [spec:frosh:req:partials.f-partial-without-address/test]
async function partialLoadsWithoutAddress(navigationApi, t) {
  const { doc, frame, link } = createInnerFrameDoc();
  const answers = new Map();
  const browser = createBrowser(doc, {
    url: "/ledger",
    navigationApi,
    respond: (url) => new Promise((resolve) => answers.set(url, resolve)),
  });
  const detach = installClientNav(browser.env);
  const settle = () => new Promise((resolve) => setTimeout(resolve, 0));
  const answer = async (url, html = partialResponse(region(`<p>${url}</p>`))) => {
    answers.get(url)(htmlResponse(html));
    await settle();
  };
  const click = (tag, partialUrl) => {
    const node = el(tag, { "f-partial": partialUrl });
    frame.appendChild(node);
    inherit({ closest: (selector) => (selector === "a, button" ? node : null) }, node);
    void browser.click(node);
  };

  click("button", "/tab/1");
  click("a", "/tab/2");
  await answer("/tab/2");
  assert.equal(regionText(frame), "/ledger", "the first click is swapped in first");
  await answer("/tab/1");
  assert.equal(regionText(frame), "/tab/2");
  assert.equal(browser.address(), "/ledger");

  click("button", "/tab/3");
  void browser.click(link);
  await answer("/ledger/drafts/7");
  await answer("/tab/3");
  assert.equal(regionText(frame), "/ledger/drafts/7", "the page it was for has gone");

  const reported = t.mock.method(console, "error", () => {});
  click("button", "/tab/4");
  await answer("/tab/4", "<p>no region</p>");
  assert.equal(reported.mock.callCount(), 1);
  assert.deepEqual([browser.pageLoads, browser.errors], [[], []]);
  detach();
}

// [spec:frosh:req:partials.history-entries+2/test]
async function traversalReplacesAppendedItems(navigationApi) {
  const doc = createMockDoc();
  const feed = el("ul", {}, [
    comment("frosh-partial:feed:append"),
    el("li", {}, [text("1")]),
    comment("/frosh-partial"),
  ]);
  const more = [2, 3].map((page) => el("a", { href: `/feed?page=${page}` }));
  for (const node of [feed, ...more]) doc.body.appendChild(node);
  const browser = createBrowser(doc, {
    url: "/feed?page=1",
    navigationApi,
    respond: (url) =>
      htmlResponse(partialResponse(region(`<li>${url.at(-1)}</li>`, "feed", "append"))),
  });
  const detach = installClientNav(browser.env);
  const items = () => feed.children.map((li) => li.childNodes[0].textContent);
  for (const link of more) await browser.click(link);
  assert.deepEqual(items(), ["1", "2", "3"]);
  await browser.traverse(-1);
  assert.deepEqual(items(), ["2"], "as a load of ?page=2 shows");
  await browser.traverse(-1);
  assert.deepEqual(items(), ["1"]);
  detach();
}

// [spec:frosh:req:partials.landing+1/test]
// [spec:frosh:req:partials.history-entries+2/test]
async function redirectNamesTheAddress(navigationApi) {
  const { doc, frame, link } = createInnerFrameDoc();
  const form = el("form", { action: "/notes", method: "POST" });
  const landed = el("a", { href: "/notes/7" });
  for (const node of [form, landed]) frame.appendChild(node);
  let landing;
  const browser = createBrowser(doc, {
    url: "/ledger",
    navigationApi,
    respond: () => htmlResponse(partialResponse(region("<p>landed</p>")), { url: landing }),
  });
  const detach = installClientNav(browser.env);
  landing = "/notes/7";
  await browser.submit(form);
  assert.equal(browser.address(), "/notes/7", "a reload asks for the page, not the POST");
  assert.equal(landed.getAttribute("aria-current"), "page");
  form.setAttribute("f-partial", "/partials/notes");
  landing = "/notes/8";
  await browser.submit(form);
  assert.equal(browser.address(), "/notes/8", "the page a form sent through f-partial led to");
  landing = "/ledger/7";
  link.setAttribute("href", "/old#total");
  await browser.click(link);
  assert.equal(browser.address(), "/ledger/7#total", "the fragment outlives a redirect");
  link.setAttribute("href", "/ledger/7");
  link.setAttribute("f-partial", "/partials/ledger/");
  landing = "/partials/ledger";
  await browser.click(link);
  assert.equal(browser.address(), "/ledger/7", "a redirected f-partial is no page");

  assert.equal(browser.entryCount(), 5);
  await browser.click(link);
  assert.equal(browser.entryCount(), 5, "a link to the current page adds no entry");
  landing = "/login";
  await browser.traverse(-2);
  assert.deepEqual(browser.pageLoads, ["reload"], "the entry's page now redirects");
  assert.deepEqual(browser.errors, []);
  detach();
}

// [spec:frosh:req:partials.history-entries+2/test]
async function fragmentEntryBelongsToItsPage(navigationApi) {
  const { doc, frame, link } = createInnerFrameDoc();
  const jump = el("a", { href: "#total" });
  frame.appendChild(jump);
  const browser = createBrowser(doc, {
    url: "/ledger",
    navigationApi,
    respond: (url) => htmlResponse(partialResponse(region(`<p>${url}</p>`))),
  });
  const detach = installClientNav(browser.env);
  await browser.click(jump);
  await browser.click(link);
  assert.deepEqual(browser.requests, ["GET /ledger/drafts/7"]);
  await browser.traverse(-1);
  assert.equal(browser.address(), "/ledger#total");
  assert.equal(regionText(frame), "/ledger#total", "back to the fragment swaps its page in");
  await browser.traverse(-1);
  assert.equal(browser.requests.length, 2, "within the page there is nothing to swap");
  detach();
}

// [spec:frosh:req:partials.scroll-and-focus/test]
async function pageScrollsOnceItIsShown(navigationApi) {
  const { doc, frame, link } = createInnerFrameDoc();
  frame.setAttribute("f-view-transition", "true");
  const scrolls = [];
  const browser = createBrowser(doc, {
    url: "/ledger",
    navigationApi,
    respond: (url) => htmlResponse(partialResponse(region(`<p>${url}</p>`))),
    onScroll: (position) => scrolls.push([position, regionText(frame)]),
  });
  const detach = installClientNav(browser.env);
  const settle = () => new Promise((resolve) => setTimeout(resolve, 5));
  // The browser runs the callback in a later frame, also when it skips the transition.
  const startViewTransition = (swap) => ({
    ready: Promise.reject(new DOMException("Skipped", "AbortError")),
    updateCallbackDone: settle().then(swap),
  });
  inherit({ startViewTransition }, doc);
  browser.env.scrollY = 700;
  await browser.click(link);
  await settle();
  await browser.traverse(-1);
  await settle();
  assert.deepEqual(scrolls, [
    [navigationApi ? "by the browser" : 0, "/ledger/drafts/7"],
    [navigationApi ? "by the browser" : 700, "/ledger"],
  ]);

  browser.env.location.reload();
  assert.equal(browser.requests.length, 2);
  assert.deepEqual(browser.pageLoads, ["reload"], "a reload is the browser's");
  detach();
}

// [spec:frosh:req:partials.scroll-and-focus/test]
async function typingKeepsFocus(navigationApi) {
  const { doc, link } = createInnerFrameDoc();
  const field = el("input");
  const browser = createBrowser(doc, {
    url: "/ledger",
    navigationApi,
    respond: () => htmlResponse(partialResponse(region("<p>new</p>"))),
  });
  const detach = installClientNav(browser.env);
  doc.activeElement = field;
  await browser.click(link);
  assert.ok(doc.activeElement === field, "a field that is still there");
  doc.activeElement = link;
  await browser.click(link);
  assert.ok(doc.activeElement === doc.body, "the link that was followed");
  assert.equal(doc.body.getAttribute("tabindex"), null);

  const autofocus = el("input");
  const focus = () => {
    doc.activeElement = autofocus;
  };
  inherit({ focus }, autofocus);
  inherit({ querySelector: (selector) => (selector === "[autofocus]" ? autofocus : null) }, doc);
  await browser.click(link);
  assert.ok(doc.activeElement === autofocus);
  detach();
}

const eitherWay = {
  "a reload after going back waits for a newer navigation": reloadWaitsForNewerNavigation,
  "images with names hide nothing of the document": namedImagesHideNothing,
  "a traversal swaps the page when f-client-nav is set below body": traversalSwapsBelowBody,
  "a page without client navigation leaves traversals alone": traversalIsLeftAlone,
  "a region whose name contains a colon is swapped": colonNamedRegionIsSwapped,
  "a response that cannot be swapped loads as a page": unswappableResponseLoads,
  "a POST is sent once whatever its answer": postIsSentOnce,
  "a late response does not replace a newer page": lateResponseIsIgnored,
  "a form is sent as the browser would send it": formIsSentAsTheBrowserWould,
  "f-partial without an href leaves the address alone": partialLoadsWithoutAddress,
  "a traversal replaces what append regions gathered": traversalReplacesAppendedItems,
  "a redirect names the address": redirectNamesTheAddress,
  "an entry made by a fragment link belongs to its page": fragmentEntryBelongsToItsPage,
  "a page scrolls once it is shown": pageScrollsOnceItIsShown,
  "a navigation takes focus unless the reader is typing": typingKeepsFocus,
};
for (const [name, run] of Object.entries(eitherWay)) {
  test(`${name}, by the Navigation API`, (t) => run(true, t));
  test(`${name}, by events`, (t) => run(false, t));
}

// [spec:frosh:req:islands.js-island/test]
test("hydrateJsIslands lazily imports, cleans up on swap, and syncs signals", async () => {
  const env = {};
  const wasmWrites = [];
  env.__froshWasmWriteSignal = (id, json) => wasmWrites.push([id, JSON.parse(json)]);

  const kbdEl = el("frosh-js-island", {
    "data-frosh-js-island": "KeyboardPicker",
    "data-frosh-js-id": "0",
    "data-frosh-js-export": "default",
    "data-frosh-js-ssr": "true",
    "data-frosh-key": "kbd-sme",
  });
  const chartEl = el("frosh-js-island", {
    "data-frosh-js-island": "Chart",
    "data-frosh-js-id": "1",
  });
  const root = el("div", {}, [kbdEl, chartEl]);

  const imported = [];
  const cleanups = [];
  const receivedByJs = [];

  const state = {
    islands: [],
    js_islands: [
      {
        id: 0,
        module: "KeyboardPicker",
        export: "default",
        props: { kbd: "sme", layer: { $frosh_signal: "sig_layer" } },
      },
      {
        id: 1,
        module: "Chart",
        props: { points: [1, 2] },
      },
    ],
    signals: { sig_layer: "default" },
  };
  const manifest = {
    KeyboardPicker: "/_frosh/js/KeyboardPicker.abc.js",
    Chart: "/_frosh/js/Chart.def.js",
  };

  const mounted = await hydrateJsIslands(root, state, manifest, {
    env,
    importer: async (url) => {
      imported.push(url);
      if (url.includes("KeyboardPicker")) {
        return {
          mount(_el, props, ctx) {
            assert.equal(ctx.hasSsr, true);
            const sig = ctx.signal(props.layer);
            assert.equal(sig.get(), "default");
            sig.subscribe((v) => receivedByJs.push(v));
            sig.set("shift");
            return () => cleanups.push("KeyboardPicker");
          },
        };
      }
      return {
        default(_el, props, ctx) {
          assert.equal(ctx.hasSsr, false);
          assert.deepEqual(props.points, [1, 2]);
          return () => cleanups.push("Chart");
        },
      };
    },
  });

  assert.equal(mounted, 2);
  assert.deepEqual(imported, [
    "/_frosh/js/KeyboardPicker.abc.js",
    "/_frosh/js/Chart.def.js",
  ]);
  assert.deepEqual(wasmWrites, [["sig_layer", "shift"]]);
  assert.deepEqual(receivedByJs, ["shift"]);

  // WASM -> JS notification must not echo back to __froshWasmWriteSignal
  const hub = ensureSignalHub(env);
  hub.notifyFromWasm("sig_layer", "alt");
  assert.equal(hub.get("sig_layer"), "alt");
  assert.deepEqual(receivedByJs, ["shift", "alt"]);
  assert.equal(wasmWrites.length, 1);

  // Reconciling preserves keyed KeyboardPicker and runs cleanup on removed Chart
  const incomingKbd = el("frosh-js-island", {
    "data-frosh-js-island": "KeyboardPicker",
    "data-frosh-js-id": "0",
    "data-frosh-key": "kbd-sme",
  });
  assert.deepEqual(replaceNodes(root, [kbdEl, chartEl], [incomingKbd], null), [kbdEl]);
  assert.deepEqual(root.childNodes, [kbdEl]);
  assert.deepEqual(cleanups, ["Chart"]);
});

function navigationWithSignals(signalsJson) {
  const doc = createMockDoc();
  doc.body.appendChild(comment("frosh-partial:main:replace"));
  doc.body.appendChild(comment("/frosh-partial"));
  const state = `{"islands":[{"id":0,"name":"Cart","props":{}}],"signals":${signalsJson}}`;
  const html = partialResponse(region("<p>next</p>"), pageState(state));
  return { doc, html, state };
}

// [spec:frosh:req:islands.signal-lifetime+2/test]
test("navigations drop the unnamed signals of islands that are gone", async () => {
  const env = {};
  const unnamed = (number) => `sig_${String(number).padStart(16, "0")}`;
  const ref = (id) => ({ $frosh_signal: id });
  const mount = () => {};
  const showIsland = async (props, signals) => {
    const island = el("frosh-js-island", { "data-frosh-js-island": "A", "data-frosh-js-id": "0" });
    const state = { js_islands: [{ id: 0, module: "A", props }], signals };
    await hydrateJsIslands(el("div", {}, [island]), state, { A: "/a.js" }, {
      env,
      importer: async () => ({ mount }),
    });
    return island;
  };

  const [held, listened, nested, wasmMade] = [1, 2, 3, 4].map(unnamed);
  await showIsland({ held: ref(held) }, { [held]: "held", [listened]: "listened" });
  const hub = ensureSignalHub(env);
  const stopListening = hub.subscribe(listened, () => {});
  hub.set(held, "changed");
  hub.seed({ [nested]: "nested", tasks: [{ done: ref(nested) }], theme: "dark" });
  hub.notifyFromWasm("sig_c_7", wasmMade);

  for (let page = 100; page < 150; page += 1) {
    const signals = { [unnamed(page)]: page };
    hub.replace(signals, JSON.stringify({ signals }));
    const island = await showIsland({ page: ref(unnamed(page)) }, signals);
    assert.equal(hub.get(unnamed(page)), page);
    island.parentNode.removeChild(island);
  }
  hub.replace({}, "{}");
  assert.equal(hub.get(unnamed(149)), undefined);
  assert.equal(hub.get("sig_c_7"), undefined);
  assert.deepEqual([...env.__froshHeldSignals.keys()], [held], "states held for WASM go too");
  for (const [id, value] of [[held, "changed"], [listened, "listened"], [nested, "nested"]]) {
    assert.equal(hub.get(id), value, `an island that stayed still has ${value}`);
  }
  assert.equal(hub.get("theme"), "dark");

  stopListening();
  hub.replace({ tasks: [] }, "{}");
  assert.deepEqual([hub.get(listened), hub.get(nested)], [undefined, undefined]);
});

// [spec:frosh:req:islands.signal-references+1/test]
test("data that looks like a signal stays data in a js island", async () => {
  const writes = [];
  const env = { __froshWasmWriteSignal: (id, json) => writes.push([id, json]) };
  const root = el("div", {}, [
    el("frosh-js-island", { "data-frosh-js-island": "A", "data-frosh-js-id": "0" }),
  ]);
  const onTheWire = {
    data: { $$frosh_signal: "count", initial: 666 },
    odd: { $$$frosh_signal: 1, $$frosh_signal: [{ $$frosh_slot: 3 }] },
    real: { $frosh_signal: "count" },
    slot: { $frosh_slot: 3 },
  };
  const state = {
    js_islands: [{ id: 0, module: "A", props: onTheWire }],
    signals: { count: 1, thread: onTheWire },
  };
  const data = { $frosh_signal: "count", initial: 666 };
  const odd = { $$frosh_signal: 1, $frosh_signal: [{ $frosh_slot: 3 }] };

  const mount = (_el, props, ctx) => {
    for (const value of [props, ctx.signal("thread").get()]) {
      const resolved = ctx.resolveSignals(value);
      assert.deepEqual(resolved.data, data);
      assert.deepEqual(resolved.odd, odd);
      assert.equal(ctx.signal(value.data), null, "data must not name a signal");
      assert.equal(ctx.signal(JSON.parse(JSON.stringify(value.real))), null);
      assert.equal(resolved.real.get(), 1);
      assert.equal(ctx.signal(value.real).get(), 1);
    }
    ctx.signal("thread").set({ ...ctx.signal("thread").get(), edited: true });
  };
  await hydrateJsIslands(root, state, { A: "/a.js" }, { env, importer: async () => ({ mount }) });
  assert.deepEqual(
    writes.map(([id, json]) => [id, JSON.parse(json)]),
    [["thread", { ...onTheWire, edited: true }]],
  );

  const hub = ensureSignalHub(env);
  const seen = [];
  hub.subscribe("thread", (value) => seen.push(value));
  hub.replace({ thread: { ...onTheWire, edited: true } }, "{}");
  assert.deepEqual(seen, [], "an unchanged value must not notify");
  hub.notifyFromWasm("thread", [onTheWire.data, { $frosh_signal: "made", initial: 7 }]);
  assert.deepEqual(seen[0][0], data);
  assert.equal(hub.ref(seen[0][1]).get(), 7, "WASM made a signal that is new to JS");
});

// [spec:frosh:req:partials.signal-values/test]
test("a navigation replaces signal values that a late boundary keeps", async (t) => {
  const reported = t.mock.method(console, "error", () => {});
  const calls = [];
  const env = {
    __froshWasmWriteSignal: () => {},
    __froshWasmReplaceSignals: (state) => calls.push(["replace", state]),
  };
  const hub = ensureSignalHub(env);
  hub.seed({ cart: 3, theme: "light" });
  const seen = [];
  hub.subscribe("cart", (value) => {
    if (value === 4) throw new Error("a broken listener");
  });
  hub.subscribe("cart", (value) => seen.push(value));
  hub.set("cart", 5);
  hub.set("theme", "dark");

  await hydrateJsIslands(el("div"), { signals: { cart: 3 } }, null, { env });
  assert.equal(hub.get("cart"), 5, "a late boundary must not undo the visitor's change");

  const { doc, html, state } = navigationWithSignals('{"cart":4,"id":9007199254740993}');
  applyPartialResponse(doc, html, {
    env,
    parseFragment: parseMiniFragment,
    bootIslands: () => calls.push(["boot", hub.get("cart")]),
  });
  assert.equal(hub.get("theme"), "dark", "a signal the page did not send keeps its value");
  assert.deepEqual(seen, [5, 4]);
  assert.equal(reported.mock.callCount(), 1);
  assert.deepEqual(calls, [["replace", state], ["boot", 4]]);
  applyPartialResponse(doc, html, { env, parseFragment: parseMiniFragment });
  assert.deepEqual(seen, [5, 4], "an unchanged value must not notify");
});

// [spec:frosh:req:partials.signal-values/test]
test("the signal hub holds writes until WASM starts, and takes over its values", () => {
  const env = { __froshSignalValues: new Map([["cart", 7]]) };
  const hub = ensureSignalHub(env);
  hub.seed({ cart: 1 });
  assert.equal(hub.get("cart"), 7, "WASM changed the signal before the hub existed");

  hub.set("cart", 8);
  const { doc, html, state } = navigationWithSignals('{"id":9007199254740993,"theme":"light"}');
  applyPartialResponse(doc, html, { env, parseFragment: parseMiniFragment });
  hub.set("theme", "dark");
  assert.deepEqual(Object.fromEntries(env.__froshHeldSignals), {
    cart: '{"signals":{"cart":8}}',
    id: state,
    theme: '{"signals":{"theme":"dark"}}',
  });
});

test("partial swaps prune superseded slot templates and run wasm cleanup", () => {
  const doc = createMockDoc();
  const oldIsland = el("frosh-island", {
    "data-frosh-island": "Widget",
    "data-frosh-id": "0",
  });
  let cleaned = 0;
  mountedIslands.set(oldIsland, { cleanup: () => (cleaned += 1) });
  const open = comment("frosh-partial:main:replace");
  const close = comment("/frosh-partial");
  doc.body.appendChild(open);
  doc.body.appendChild(oldIsland);
  doc.body.appendChild(close);
  doc.body.appendChild(el("template", { "data-frosh-slot": "0" }, [text("old-slot")]));

  const payload = partialResponse(
    region("<p>fresh</p>"),
    '<template data-frosh-slot="0">new-slot</template>',
  );
  applyPartialResponse(doc, payload, { parseFragment: parseMiniFragment });

  assert.equal(cleaned, 1);
  const slotTemplates = doc.body.children.filter(
    (n) => n.tagName === "TEMPLATE" && n.getAttribute("data-frosh-slot") === "0",
  );
  assert.equal(slotTemplates.length, 1);
  assert.equal(slotTemplates[0].childNodes[0].textContent, "new-slot");
});

test("hydrateJsIslands fetches unique modules concurrently and batches wasm boot", async () => {
  const aEl = el("frosh-js-island", { "data-frosh-js-island": "A", "data-frosh-js-id": "0" });
  const bEl = el("frosh-js-island", { "data-frosh-js-island": "B", "data-frosh-js-id": "1" });
  const root = el("div", {}, [aEl, bEl]);

  let inFlight = 0;
  let maxInFlight = 0;
  const resolvers = [];
  const state = {
    islands: [],
    js_islands: [
      { id: 0, module: "A", props: {} },
      { id: 1, module: "B", props: {} },
    ],
  };
  const manifest = { A: "/_frosh/js/A.js", B: "/_frosh/js/B.js" };

  const promise = hydrateJsIslands(root, state, manifest, {
    env: {},
    importer: () => {
      inFlight += 1;
      maxInFlight = Math.max(maxInFlight, inFlight);
      return new Promise((resolve) => {
        resolvers.push(() => {
          inFlight -= 1;
          resolve({ mount: () => {} });
        });
      });
    },
  });

  await Promise.resolve();
  assert.equal(maxInFlight, 2);
  for (const done of resolvers) done();
  assert.equal(await promise, 2);

  const doc = createMockDoc();
  doc.body.appendChild(comment("frosh-partial:main:replace"));
  doc.body.appendChild(comment("/frosh-partial"));

  const calls = [];
  const prevHydrate = globalThis.__froshHydrateRoot;
  globalThis.__froshHydrateRoot = (node, json) => calls.push({ node, json });
  try {
    const payload = partialResponse(
      region(
        '<p>plain</p><frosh-island data-frosh-island="A" data-frosh-id="0"></frosh-island><frosh-island data-frosh-island="B" data-frosh-id="1"></frosh-island>',
      ),
      pageState('{"islands":[{"id":0,"name":"A","props":{}},{"id":1,"name":"B","props":{}}]}'),
    );
    applyPartialResponse(doc, payload, { parseFragment: parseMiniFragment });
    assert.equal(calls.length, 1);
    assert.equal(calls[0].node, doc.body);
  } finally {
    if (prevHydrate === undefined) delete globalThis.__froshHydrateRoot;
    else globalThis.__froshHydrateRoot = prevHydrate;
  }
});

// [spec:frosh:req:islands.hydration-isolation/test]
test("JS islands mount on their own and survive each other's failures", async (t) => {
  const errors = t.mock.method(console, "error", () => {});
  const modules = {
    Throws: async () => ({ mount: () => { throw new Error("mount failed"); } }),
    Missing: async () => { throw new Error("404"); },
    Empty: async () => ({}),
    Good: async () => ({ mount: (el) => el.setAttribute("mounted", "yes") }),
  };
  let finishSlow;
  modules.Slow = () => new Promise((resolve) => { finishSlow = () => resolve({ mount() {} }); });
  const names = ["Slow", "Throws", "Missing", "Empty", "Unlisted", "Good", "Renamed"];
  const manifest = Object.fromEntries(names.map((name) => [name, `/${name}.js`]));
  delete manifest.Unlisted;
  const elements = names.map((name, id) =>
    el("frosh-js-island", { "data-frosh-js-island": name, "data-frosh-js-id": String(id) }),
  );
  const js_islands = names.map((name, id) => ({
    id,
    module: name === "Renamed" ? "Good" : name,
    props: {},
  }));

  const done = hydrateJsIslands(el("div", {}, elements), { js_islands }, manifest, {
    env: {},
    importer: (url) => modules[url.slice(1, -3)](),
  });
  const good = elements[names.indexOf("Good")];
  for (let i = 0; i < 20 && !good.getAttribute("data-frosh-js-hydrated")?.includes("1"); i += 1) {
    await Promise.resolve();
  }
  assert.equal(good.getAttribute("mounted"), "yes", "a slow module must not hold back the others");

  finishSlow();
  assert.equal(await done, 2);
  const hydrated = elements.map((e) => e.getAttribute("data-frosh-js-hydrated"));
  assert.deepEqual(hydrated, ["1", null, null, null, null, "1", null]);
  const reports = errors.mock.calls.map((call) => call.arguments[0]);
  assert.equal(reports.length, 4);
  for (const name of ["Throws", "Missing", "Empty", "Unlisted"]) {
    assert.ok(reports.some((report) => report.includes(name)), `${name} must be named: ${reports}`);
  }
});

test("a Rust island hydrates the JS islands of a slot it opens", async () => {
  const env = {};
  const state = { js_islands: [{ id: 4, module: "Chart", props: { label: "late" } }] };
  const mounted = [];
  const importer = async () => ({ mount: (el, props) => void mounted.push([el, props.label]) });
  await hydrateJsIslands(el("div"), state, { Chart: "/_frosh/js/Chart.js" }, { env, importer });
  assert.equal(mounted.length, 0);

  const chart = el("frosh-js-island", { "data-frosh-js-island": "Chart", "data-frosh-js-id": "4" });
  await env.__froshHydrateJsRoot(el("div", {}, [chart]), state);
  assert.deepEqual(mounted, [[chart, "late"]]);
});

// [spec:frosh:req:partials.swap-modes-and-head+3/test]
test("wasm receives the island state exactly as the server wrote it", () => {
  const doc = createMockDoc();
  doc.body.appendChild(comment("frosh-partial:main:replace"));
  doc.body.appendChild(comment("/frosh-partial"));
  const state = '{"islands":[{"id":0,"name":"Record","props":{"id":9007199254740993,"rate":1.0}}]}';
  const received = [];
  globalThis.__froshHydrateRoot = (_node, json) => received.push(json);
  try {
    applyPartialResponse(
      doc,
      partialResponse(
        region('<frosh-island data-frosh-island="Record" data-frosh-id="0"></frosh-island>'),
        pageState(state),
      ),
      { parseFragment: parseMiniFragment },
    );
  } finally {
    delete globalThis.__froshHydrateRoot;
  }
  assert.deepEqual(received, [state]);
});

// The WASM module as boot.rs starts it: once loaded it hydrates the document
// with the state of the page load, and only then can a swap hydrate its nodes.
function installLoadingWasm(doc, pageState) {
  const hydrated = [];
  const hydrate = (root, state) => {
    for (const island of [root, ...root.querySelectorAll("[data-frosh-island]")]) {
      const id = island.getAttribute("data-frosh-id");
      if (id === null || island.getAttribute("data-frosh-hydrated") === "1") continue;
      const instance = state.islands.find((item) => String(item.id) === id);
      if (!instance) continue;
      island.setAttribute("data-frosh-hydrated", "1");
      hydrated.push(`${island.getAttribute("data-frosh-island")}=${instance.props.initial}`);
    }
  };
  let finish;
  const loaded = new Promise((resolve) => {
    finish = resolve;
  });
  const start = async () => {
    await loaded;
    globalThis.__froshHydrateRoot = (root, json) => hydrate(root, JSON.parse(json));
    hydrate(doc.body, pageState);
  };
  return { hydrated, start, finish };
}

function swapPage(initial, slotted = "") {
  const state = {
    islands: [{ id: 0, name: "Counter", props: { initial } }],
    js_islands: slotted ? [{ id: 0, module: "/probe.js", props: {} }] : [],
  };
  return partialResponse(
    region(
      `<frosh-island data-frosh-island="Counter" data-frosh-id="0">${slotted}</frosh-island>`,
    ),
    pageState(JSON.stringify(state)),
  );
}

const settle = () => new Promise((resolve) => setTimeout(resolve, 5));

async function until(isDone) {
  for (let tries = 0; tries < 400 && !isDone(); tries += 1) await settle();
}

async function swapBeforeWasmLoads(global) {
  const doc = createMockDoc();
  doc.body.appendChild(el("frosh-island", { "data-frosh-island": "Layout", "data-frosh-id": "0" }));
  doc.body.appendChild(comment("frosh-partial:main:replace"));
  doc.body.appendChild(comment("/frosh-partial"));
  const wasm = installLoadingWasm(doc, { islands: [{ id: 0, name: "Layout", props: { initial: 1 } }] });
  const mounted = [];
  const options = {
    env: {},
    importer: async () => ({ mount: (node) => mounted.push(node.getAttribute("data-frosh-js-id")) }),
    parseFragment: (parent, html) => {
      const nodes = parseMiniFragment(parent, html.replace("SLOTTED", ""));
      if (html.includes("SLOTTED")) {
        nodes[0].appendChild(el("frosh-js-island", { "data-frosh-js-island": "/probe.js", "data-frosh-js-id": "0" }));
      }
      return nodes;
    },
  };
  globalThis[global] = global === "__froshWasm" ? wasm.start() : wasm.start;
  try {
    applyPartialResponse(doc, swapPage(42), options);
    applyPartialResponse(doc, swapPage(77, "SLOTTED"), options);
    await settle();
    assert.deepEqual(wasm.hydrated, []);
    assert.deepEqual(mounted, ["0"], "a js island in a slot needs no wasm");
    wasm.finish();
    await until(() => wasm.hydrated.length > 1);
    applyPartialResponse(doc, swapPage(78), options);
  } finally {
    delete globalThis[global];
    delete globalThis.__froshHydrateRoot;
  }
  return { hydrated: wasm.hydrated, mounted };
}

// [spec:frosh:req:partials.swap-modes-and-head+3/test]
test("islands swapped in before wasm loads keep their own state", async () => {
  for (const global of ["__froshWasm", "__froshLoadWasm"]) {
    const { hydrated, mounted } = await swapBeforeWasmLoads(global);
    assert.deepEqual(hydrated, ["Layout=1", "Counter=77", "Counter=78"], global);
    assert.deepEqual(mounted, ["0"], global);
  }
});

test("runtime blocks cross-origin urls, bad partial responses, remote imports, and proto keys", async () => {
  const doc = createMockDoc();
  const open = comment("frosh-partial:main:replace");
  const close = comment("/frosh-partial");
  doc.body.appendChild(open);
  doc.body.appendChild(el("p", {}, [text("initial")]));
  doc.body.appendChild(close);

  const browser = createBrowser(doc, {
    url: "/",
    navigationApi: false,
    respond: assert.fail,
  });
  const detach = installClientNav(browser.env);
  const bad = ["HTTPS://evil.example/x", "JavaScript:alert(1)", "data:text/html,hi", "/\\evil.example", "//evil.example", "/\t/evil.example/x", "blob:https://app.example/0"];
  for (const url of bad) {
    const badLinks = [el("a", { href: url }), el("a", { href: "/ok", "f-partial": url })];
    const badForm = el("form", { action: url, method: "POST" });
    for (const node of [...badLinks, badForm]) doc.body.appendChild(node);
    for (const link of badLinks) await browser.click(link);
    await browser.submit(badForm);
  }
  assert.deepEqual(browser.requests, []);
  assert.equal(browser.pageLoads.length, 3 * bad.length);
  assert.equal(doc.body.childNodes[1].childNodes[0].textContent, "initial");
  detach();

  const hub = ensureSignalHub({});
  const cleaned = hub.resolveProps(JSON.parse('{"__proto__":{"polluted":true},"safe":1}'));
  assert.equal(cleaned.safe, 1);
  assert.equal(Object.hasOwn(cleaned, "__proto__"), false);
  assert.equal(({}).polluted, undefined);

  const remoteUrls = ["https://evil.example/x.js", "//evil.example/x.js", "/\\evil.example/x.js", "/\t/evil.example/x.js", "/\n\\evil.example/x.js"];
  const remoteEls = remoteUrls.map((url, i) =>
    el("frosh-js-island", { "data-frosh-js-island": url, "data-frosh-js-id": String(i + 2) }),
  );
  const localEl = el("frosh-js-island", { "data-frosh-js-island": "/static/x.js", "data-frosh-js-id": "0" });
  const protoEl = el("frosh-js-island", { "data-frosh-js-island": "Local", "data-frosh-js-id": "1" });
  const imported = [];
  const mounted = await hydrateJsIslands(
    el("div", {}, [...remoteEls, localEl, protoEl]),
    {
      js_islands: [
        ...remoteUrls.map((module, i) => ({ id: i + 2, module, props: {} })),
        { id: 0, module: "/static/x.js", props: {} },
        { id: 1, module: "Local", export: "toString", props: {} },
      ],
    },
    { Local: "/_frosh/js/Local.js" },
    {
      env: {},
      importer: async (url) => {
        imported.push(url);
        return {};
      },
    },
  );
  assert.deepEqual(imported, ["/static/x.js", "/_frosh/js/Local.js"]);
  assert.equal(mounted, 0);
});
