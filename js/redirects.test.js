import test from "node:test";
import assert from "node:assert/strict";

import { installClientNav } from "./client_nav.js";
import { createBrowser, partialResponse } from "./fake_browser.mjs";

function element(tagName, attrs = {}, childNodes = []) {
  const found = {
    nodeType: 1,
    tagName,
    childNodes,
    getAttribute: (name) => attrs[name] ?? null,
    setAttribute() {},
    removeAttribute() {},
  };
  found.closest = (selector) => {
    const tags = selector.toUpperCase().split(/\W+/);
    return tags.includes(tagName) && (!selector.includes("[href]") || attrs.href) ? found : null;
  };
  return found;
}

// A page with the region the answers below carry, so that only the runtime's
// choice keeps them out of it.
function openPage(navigationApi, respond) {
  const markers = ["frosh-partial:main:replace", "/frosh-partial"];
  const body = element("BODY", { "f-client-nav": "true" }, markers.map((data) => ({ nodeType: 8, data })));
  const listeners = [];
  const doc = {
    body,
    documentElement: element("HTML"),
    querySelectorAll: () => [],
    addEventListener: (type, run) => listeners.push([type, run]),
    dispatch: (type, event) => listeners.filter(([on]) => on === type).forEach(([, run]) => run(event)),
  };
  const browser = createBrowser(doc, { url: "/cart", navigationApi, respond, parseFragment: assert.fail });
  installClientNav(browser.env);
  return browser;
}

const REGION = partialResponse("<!--frosh-partial:main:replace--><p>moved</p><!--/frosh-partial-->");
const clientNav = { "f-client-nav": "true" };

// [spec:frosh:req:partials.cross-site-redirects/test]
async function otherSiteIsTheBrowsers(navigationApi, t) {
  let answer;
  const browser = openPage(navigationApi, () => answer);
  const reported = t.mock.method(console, "error", () => {});
  const sentTo = (target, status = 303) =>
    new Response(REGION, {
      status,
      headers: { "content-type": "text/html", "Frosh-Location": target },
    });
  const loadedAfter = async (act, response) => {
    answer = response;
    browser.pageLoads.length = 0;
    await act();
    assert.equal(browser.address(), "/cart", "the page stays until the other site answers");
    return [...browser.pageLoads];
  };
  const form = element("FORM", { ...clientNav, action: "/pay", method: "POST" });
  const submit = () => browser.submit(form);

  assert.deepEqual(await loadedAfter(submit, sentTo("https://pay.example/x#a")), ["https://pay.example/x#a"]);
  assert.deepEqual(await loadedAfter(submit, sentTo("//pay.example/x")), ["https://pay.example/x"]);
  const link = element("A", { ...clientNav, href: "/partner" });
  const button = element("BUTTON", { ...clientNav, "f-partial": "/session" });
  for (const source of [link, button]) {
    const loaded = await loadedAfter(() => browser.click(source), sentTo("https://pay.example/", 302));
    assert.deepEqual(loaded, ["https://pay.example/"]);
  }
  assert.equal(browser.requests.length, 4, "the other site is not asked for a partial");
  assert.equal(reported.mock.callCount(), 0);

  const script = new Response(null, { status: 303, headers: { "Frosh-Location": "javascript:alert(1)" } });
  assert.deepEqual(await loadedAfter(submit, script), []);
  assert.deepEqual(await loadedAfter(submit, new Response(null, { status: 307 })), []);
  assert.equal(reported.mock.callCount(), 2, "a form that cannot be followed is reported");

  const foreign = sentTo("https://evil.example/named");
  Object.defineProperty(foreign, "url", { value: "https://cdn.example/x" });
  Object.defineProperty(foreign, "redirected", { value: true });
  assert.deepEqual(await loadedAfter(submit, foreign), ["https://cdn.example/x"]);
}

// [spec:frosh:req:partials.redirected-post-method/test]
async function keptPostEndsOnItsAnswer(navigationApi) {
  let answer;
  const browser = openPage(navigationApi, () => answer);
  const saved = [];
  browser.env.document.createElement = () => ({
    click() {
      saved.push(this.download);
    },
  });
  const form = element("FORM", { ...clientNav, action: "/report/", method: "POST" });
  const endingAt = (url, headers) => {
    const disposition = { "content-disposition": "attachment; filename=report.csv" };
    const resp = new Response("a,b", { headers: { ...disposition, ...headers } });
    Object.defineProperty(resp, "url", { value: url });
    Object.defineProperty(resp, "redirected", { value: true });
    return resp;
  };

  answer = endingAt("https://app.example/report", { "Frosh-Method": "POST" });
  await browser.submit(form);
  assert.deepEqual([saved, browser.pageLoads], [["report.csv"], []], "the answer after a 308");
  answer = endingAt("https://app.example/reports/7", {});
  await browser.submit(form);
  assert.deepEqual(browser.pageLoads, ["/reports/7"], "the page after a 303");
  answer = endingAt("https://cdn.example/x", { "Frosh-Method": "POST" });
  await browser.submit(form);
  assert.deepEqual(browser.pageLoads.slice(1), ["https://cdn.example/x"], "another site's word");
  assert.deepEqual(saved, ["report.csv"]);
}

const eitherWay = {
  "a redirect to another site is the browser's to follow": otherSiteIsTheBrowsers,
  "a redirect that keeps the method ends on the form's answer": keptPostEndsOnItsAnswer,
};
for (const [name, run] of Object.entries(eitherWay)) {
  test(`${name}, by the Navigation API`, (t) => run(true, t));
  test(`${name}, by events`, (t) => run(false, t));
}
