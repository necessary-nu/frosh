import test from "node:test";
import assert from "node:assert/strict";

import { installClientNav } from "./client_nav.js";
import { element, fakeDocument, htmlResponse, inherit, openPage, partialResponse } from "./fake_browser.mjs";

const clientNav = { "f-client-nav": "true" };

// [spec:frosh:req:partials.client-nav/test]
// [spec:frosh:req:partials.scroll-and-focus/test]
async function pageKeepsItsOwnHistory(navigationApi) {
  const browser = openPage(navigationApi, assert.fail);
  installClientNav(browser.env);
  browser.env.history.pushState({ tab: 2 }, "", "/cart?tab=2");
  browser.env.history.replaceState({ tab: 3 }, "", "/cart?tab=3");
  assert.equal(browser.address(), "/cart?tab=3");
  browser.env.location.reload();
  assert.deepEqual(browser.pageLoads, ["reload"], "a reload is the browser's own");
  assert.deepEqual(browser.requests, []);
}

// [spec:frosh:req:partials.form-submission+1/test]
async function otherClicksAreTheBrowsers(navigationApi) {
  const browser = openPage(navigationApi, assert.fail);
  installClientNav(browser.env);
  const link = element("A", { ...clientNav, href: "/next" });
  const button = element("BUTTON", { ...clientNav, "f-partial": "/next" });
  for (const how of ["metaKey", "ctrlKey", "shiftKey", "altKey", "defaultPrevented"]) {
    for (const target of [link, button]) await browser.click(target, { [how]: true });
  }
  for (const target of [link, button]) await browser.click(target, { button: 1 });
  for (const name of ["", "report.csv"]) {
    await browser.click(element("A", { ...clientNav, href: "/file", download: name }));
  }
  const form = element("FORM", { ...clientNav, action: "/save", method: "post" });
  await browser.submit(form, { defaultPrevented: true });
  await browser.submit(element("FORM", { ...clientNav, method: "dialog" }));
  assert.deepEqual(browser.requests, []);
  assert.deepEqual(browser.pageLoads, ["/file", "/file"]);

  // A script can only encode UTF-8.
  const inCharset = async (charset, method) => {
    const attrs = { ...clientNav, action: "/find", method, "accept-charset": charset };
    await browser.submit(element("FORM", attrs));
  };
  for (const charset of ["windows-1252", "\nnone latin1 utf-8"]) await inCharset(charset, "post");
  await inCharset("Shift_JIS", "get");
  assert.deepEqual(browser.requests, []);
  assert.deepEqual(browser.pageLoads.slice(2), ["/find", "/find", "/find"]);
}

// A document that can take the page's place, and what took it.
function watchReplacement(browser) {
  const { env } = browser;
  const doc = env.document;
  const seen = { parsed: [], replaced: [] };
  env.DOMParser = class {
    parseFromString(html, type) {
      seen.parsed.push([html, type]);
      return fakeDocument({ title: "", body: "its body", documentElement: "its document" });
    }
  };
  const adoptNode = (node) => node;
  doc.body.replaceWith = (node) => seen.replaced.push(node);
  const replaceChild = (node, old) => {
    assert.equal(old, doc.documentElement);
    seen.replaced.push(node);
  };
  inherit({ adoptNode, replaceChild }, doc);
  return seen;
}

// [spec:frosh:req:partials.landing+1/test]
async function refusedFormShowsItsAnswer(navigationApi) {
  const answers = [
    [new Response("token <missing> & co", { status: 403 }), "<pre>token &lt;missing> &amp; co</pre>", "its document"],
    [Response.json({ error: 1 }, { status: 400 }), '<pre>{"error":1}</pre>', "its document"],
    [htmlResponse("<h1>Too large</h1>", { status: 413 }), "<h1>Too large</h1>", "its document"],
    [htmlResponse(partialResponse("<p>paid</p>")), partialResponse("<p>paid</p>"), "its body"],
  ];
  for (const [answer, html, shown] of answers) {
    const browser = openPage(navigationApi, () => answer);
    installClientNav(browser.env);
    const seen = watchReplacement(browser);
    await browser.submit(element("FORM", { ...clientNav, action: "/pay", method: "post" }));
    assert.deepEqual(seen, { parsed: [[html, "text/html"]], replaced: [shown] });
    assert.deepEqual([browser.requests, browser.pageLoads], [["POST /pay"], []], "it is sent once");
    assert.equal(browser.address(), "/pay");
    assert.deepEqual(browser.errors, []);
  }
}

// [spec:frosh:req:partials.landing+1/test]
async function fragmentOfTheOpenPageIsLoaded(navigationApi) {
  const browser = openPage(navigationApi, () => htmlResponse("signed out", { url: "/cart" }));
  installClientNav(browser.env);
  await browser.click(element("A", { ...clientNav, href: "/again#total" }));
  assert.equal(browser.address(), "/cart#total");
  assert.deepEqual(browser.pageLoads, ["reload"], "the address alone would show the old page");
  assert.equal(browser.requests.length, 1);
}

const answerOf = (init) =>
  htmlResponse(partialResponse("<!--frosh-partial:main:replace--><p>new</p><!--/frosh-partial-->"), init);

const wait = () => new Promise((resolve) => setTimeout(resolve, 5));

// [spec:frosh:req:partials.failed-swap/test]
async function failedSwapLoadsThePage(navigationApi, t) {
  const link = element("A", { ...clientNav, href: "/next#total" });
  const form = element("FORM", { ...clientNav, action: "/pay", method: "post" });
  const open = (respond) => {
    const browser = openPage(navigationApi, respond);
    installClientNav(browser.env);
    inherit({ get head() { throw new Error("no head to change"); } }, browser.env.document);
    return browser;
  };
  const reported = t.mock.method(console, "error", () => {});
  const takeReports = () => {
    const calls = reported.mock.calls.map(({ arguments: [message, err] }) => [message, err instanceof Error]);
    reported.mock.resetCalls();
    return calls;
  };
  const failed = (path) => [[`frosh: https://app.example${path} could not be swapped in`, true]];

  const browser = open(() => answerOf());
  await browser.click(link);
  assert.deepEqual([browser.address(), browser.pageLoads], ["/next#total", ["reload"]], "a page is loaded in full");
  assert.deepEqual(takeReports(), failed("/next#total"));
  await browser.traverse(-1);
  assert.deepEqual([browser.address(), browser.pageLoads], ["/cart", ["reload", "reload"]], "so is one gone back to");
  assert.deepEqual(takeReports(), failed("/cart"));

  const answers = [
    [answerOf({ status: 422 }), "/pay", []],
    [answerOf({ url: "/receipt" }), "/receipt", ["reload"]],
  ];
  for (const [answer, path, loads] of answers) {
    const browser = open(() => answer);
    await browser.submit(form);
    assert.deepEqual([browser.address(), browser.pageLoads], [path, loads], "only a page after the form is loaded");
    assert.deepEqual(browser.requests, ["POST /pay"], "the form is not sent again");
    assert.deepEqual(takeReports(), failed(path));
    assert.deepEqual(browser.errors, []);
  }

  const inPart = open(() => answerOf());
  await inPart.click(element("BUTTON", { ...clientNav, "f-partial": "/more" }));
  assert.deepEqual([inPart.address(), inPart.pageLoads], ["/cart", []], "regions alone bring no page");
  assert.deepEqual(takeReports(), [["frosh: f-partial could not be loaded", true]]);
}

// [spec:frosh:req:partials.failed-swap/test]
async function failedSwapLeavesTheNextPageAlone(navigationApi, t) {
  let answerSlow;
  const slow = new Promise((resolve) => (answerSlow = resolve));
  const browser = openPage(navigationApi, (path) => (path === "/slow" ? slow : answerOf()));
  installClientNav(browser.env);
  t.mock.method(console, "error", () => {});
  let endTransition;
  const updateCallbackDone = new Promise((_, reject) => (endTransition = reject));
  const startViewTransition = () => ({ ready: updateCallbackDone, updateCallbackDone });
  inherit({ startViewTransition }, browser.env.document);
  void browser.click(element("A", { ...clientNav, href: "/next", "f-view-transition": "true" }));
  await wait();
  assert.equal(browser.address(), "/next");
  void browser.click(element("A", { ...clientNav, href: "/slow" }));
  endTransition(new Error("the swap failed"));
  await wait();
  assert.deepEqual(browser.pageLoads, [], "a load would cancel the newer navigation");
  answerSlow(htmlResponse("no region"));
  await wait();
  assert.deepEqual(browser.pageLoads, ["/slow"]);
}

const eitherWay = {
  "a swap that fails is reported and the page loaded": failedSwapLoadsThePage,
  "a swap that fails does not end the next navigation": failedSwapLeavesTheNextPageAlone,
  "a page's own history calls and reloads are no navigation": pageKeepsItsOwnHistory,
  "clicks and forms that lead elsewhere are the browser's": otherClicksAreTheBrowsers,
  "a refused form shows its answer": refusedFormShowsItsAnswer,
  "a redirect to a fragment of the open page loads it": fragmentOfTheOpenPageIsLoaded,
};
for (const [name, run] of Object.entries(eitherWay)) {
  test(`${name}, by the Navigation API`, (t) => run(true, t));
  test(`${name}, by events`, (t) => run(false, t));
}
