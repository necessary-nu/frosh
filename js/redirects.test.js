import test from "node:test";
import assert from "node:assert/strict";

import { installClientNav } from "./client_nav.js";
import { element, inherit, openPage, partialResponse } from "./fake_browser.mjs";

const REGION = partialResponse("<!--frosh-partial:main:replace--><p>moved</p><!--/frosh-partial-->");
const clientNav = { "f-client-nav": "true" };

// [spec:frosh:req:partials.cross-site-redirects+3/test]
async function otherSiteIsTheBrowsers(navigationApi, t) {
  let answer;
  const browser = openPage(navigationApi, () => answer);
  installClientNav(browser.env);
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
  assert.equal(reported.mock.callCount(), 1, "a redirect that cannot be followed is reported");

  const foreign = sentTo("https://evil.example/named");
  Object.defineProperty(foreign, "url", { value: "https://cdn.example/x" });
  Object.defineProperty(foreign, "redirected", { value: true });
  assert.deepEqual(await loadedAfter(submit, foreign), ["https://cdn.example/x"]);
}

// A form in a frame that a script makes, as far as the runtime uses it.
function createFrame(sent) {
  const inHead = [];
  const form = {
    addEventListener: (_type, fill) => (form.fill = fill),
    submit() {
      const formData = new FormData();
      form.fill({ formData });
      const { method, action, enctype, target, isInPage } = form;
      const referrer = inHead.find((el) => el.name === "referrer")?.content;
      sent.push({ method, action, enctype, target, referrer, isInPage, fields: [...formData] });
    },
  };
  const contentDocument = {
    createElement: (name) => (name === "form" ? form : {}),
    head: { append: (el) => inHead.push(el) },
    body: { append: (el) => (el.isInPage = frame.isInPage) },
  };
  const frame = { contentDocument };
  return frame;
}

// [spec:frosh:req:partials.cross-site-redirects+3/test]
async function keptPostGoesOnToTheOtherSite(navigationApi, t) {
  let answer;
  const browser = openPage(navigationApi, () => answer);
  installClientNav(browser.env);
  const reported = t.mock.method(console, "error", () => {});
  const sent = [];
  const { document: doc } = browser.env;
  inherit({ createElement: () => createFrame(sent) }, doc);
  doc.body.append = (frame) => (frame.isInPage = true);
  const sentAfter = async (attrs, status, { from, ...headers } = {}) => {
    const named = { "Frosh-Location": "https://pay.example/x", "Frosh-Method": "POST" };
    answer = new Response(null, { status, headers: { ...named, ...headers } });
    if (from) Object.defineProperty(answer, "url", { value: from });
    const data = new FormData();
    data.append("note", "a\nb");
    data.append("file", new File(["x"], "x.txt"));
    const form = element("FORM", { ...clientNav, action: "/pay", method: "POST", ...attrs });
    await browser.submit(form, { data });
    assert.equal(browser.address(), "/cart", "the page stays until the other site answers");
    return sent.splice(0);
  };

  const kept = [
    [{}, 307],
    [{ enctype: "multipart/form-data" }, 308],
    [{ "f-partial": "/partials/pay" }, 307],
  ];
  for (const [attrs, status] of kept) {
    const [form, ...more] = await sentAfter(attrs, status);
    assert.deepEqual(more, []);
    const { fields, ...rest } = form;
    const page = { target: "_parent", referrer: "no-referrer", isInPage: true };
    const expected = { method: "post", action: "https://pay.example/x", ...page };
    assert.deepEqual(rest, { ...expected, enctype: attrs.enctype ?? "application/x-www-form-urlencoded" });
    assert.deepEqual(fields[0], ["note", "a\nb"]);
    assert.deepEqual([fields[1][0], fields[1][1].name, await fields[1][1].text()], ["file", "x.txt", "x"]);
  }
  assert.deepEqual([browser.pageLoads, reported.mock.callCount()], [[], 0]);

  assert.deepEqual(await sentAfter({}, 303), [], "a 303 asks for a page");
  assert.deepEqual(browser.pageLoads.splice(0), ["https://pay.example/x"]);
  const refused = [
    [{}, 307, { "Frosh-Location": "javascript:alert(1)" }],
    [{}, 307, { from: "https://cdn.example/x" }],
  ];
  for (const args of refused) assert.deepEqual(await sentAfter(...args), [], JSON.stringify(args));
  assert.equal(reported.mock.callCount(), 2);
  assert.deepEqual(browser.pageLoads, []);
}

// [spec:frosh:req:partials.redirected-post-method/test]
async function keptPostEndsOnItsAnswer(navigationApi) {
  let answer;
  const browser = openPage(navigationApi, () => answer);
  installClientNav(browser.env);
  const saved = [];
  const createElement = () => ({
    click() {
      saved.push(this.download);
    },
  });
  inherit({ createElement }, browser.env.document);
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
  "a redirect that keeps the method takes the form along": keptPostGoesOnToTheOtherSite,
  "a redirect that keeps the method ends on the form's answer": keptPostEndsOnItsAnswer,
};
for (const [name, run] of Object.entries(eitherWay)) {
  test(`${name}, by the Navigation API`, (t) => run(true, t));
  test(`${name}, by events`, (t) => run(false, t));
}
