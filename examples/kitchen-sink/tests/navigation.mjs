import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

const HIDE_NAVIGATION_API =
  "delete window.NavigationPrecommitController; Object.defineProperty(window, 'navigation', { value: undefined });";

async function walk(cdp, baseUrl, askedOtherSite, downloads) {
  const click = (selector) => cdp.eval(`document.querySelector(${JSON.stringify(selector)}).click()`);
  const start = async (route = "/nav") => {
    await cdp.send("Page.navigate", { url: baseUrl + route });
    await cdp.waitFor(
      `location.pathname === ${JSON.stringify(route)} && document.readyState === "complete"`,
      `load of ${route}`,
    );
    await cdp.eval("window.sameDocument = true");
  };
  const arrived = (path, heading, label) =>
    cdp.waitFor(
      `location.href === ${JSON.stringify(baseUrl + path)} && document.body.innerText.includes(${JSON.stringify(heading)})`,
      label,
    );
  const inPlace = () => cdp.eval("window.sameDocument === true");

  // An error page is swapped when it has the region; anything else loads as a page.
  await start();
  await click("#to-error");
  await arrived("/nav/error", "error", "swap of an error page");
  assert.equal(await inPlace(), true, "an error page with the region is swapped");
  for (const [link, path, text] of [
    ["#to-gone", "/nav/gone", "kitchen-sink-404:/nav/gone"],
    ["#to-notes", "/nav/notes.txt", "<h1>notes</h1>"],
    ["#to-bare", "/nav/bare", "bare"],
  ]) {
    await start();
    await click(link);
    await arrived(path, text, `full load of ${path}`);
    assert.equal(await inPlace(), false, `${path} cannot be swapped`);
  }
  await start();
  await click("#refuse");
  await arrived("/nav/refuse", "<refused>", "a POST's plain text answer");
  assert.equal(await inPlace(), true, "a POST is not sent again to show its answer");

  await start();
  await click("#receipt");
  await arrived("/nav/receipt", "receipt", "a document that frosh did not render");
  assert.deepEqual(
    await cdp.eval(`[document.title, document.documentElement.lang, getComputedStyle(document.querySelector("h1")).color]`),
    ["Receipt", "fr", "rgb(1, 2, 3)"],
    "it is shown with its own head",
  );

  // A swap that fails, on the way to a page and on the way back.
  for (const [move, path] of [["document.querySelector('#to-fast').click()", "/nav/fast"], ["history.back()", "/nav"]]) {
    await start();
    if (path === "/nav") {
      await click("#to-fast");
      await arrived("/nav/fast", "fast", "a page to go back from");
    }
    await cdp.eval(`Node.prototype.isEqualNode = () => { throw new Error("cannot compare"); }`);
    await cdp.eval(move);
    await cdp.waitFor(
      `location.pathname === "${path}" && window.sameDocument === undefined && document.readyState === "complete"`,
      `a full load of ${path}`,
    );
    const reported = cdp.errors.splice(0).filter((err) => !err.includes("the server responded with a status of"));
    assert.equal(reported.length, 1, `one error for ${path}: ${reported}`);
    assert.match(reported[0], new RegExp(`frosh: ${baseUrl}${path} could not be swapped in .*cannot compare`));
  }

  // The redirect ends on the page that is open, at a fragment of it.
  await start("/nav/once");
  await click("#to-once");
  await cdp.waitFor("window.sameDocument === undefined", "a load of the page that is open");
  await arrived("/nav/once#total", "once", "the end of a redirect to the same page");

  // trailing_slashes answers these two with 308, which sends the form again.
  await start();
  await click("#refuse-moved");
  await arrived("/nav/refuse", "<refused>", "the answer of a form sent on with 308");
  assert.equal(await inPlace(), true, "the final address is not requested with GET");
  await start();
  await click("#greet-moved");
  await arrived("/nav/welcome", 'greet {"who": "Bo"}', "an f-partial that moved leaves the address alone");

  // Forms reach the server as the browser would send them.
  await start();
  await click("#greet");
  await arrived("/nav/greet", 'greet {"how": "warmly", "who": "Ada & co"}', "a urlencoded POST");
  for (const [charset, body] of [["windows-1252", "got name=Bj%F8rn"], ["utf8", "got name=Bj%C3%B8rn"]]) {
    await start();
    await click(`#send-${charset}`);
    await arrived("/nav/encoded", body, `a form in ${charset}`);
    assert.equal(await inPlace(), charset === "utf8", "the browser itself sends other encodings");
  }
  await start();
  await click("#search");
  await arrived("/nav/search?q=rust+islands", "results view=list&q=rust+islands", "a GET form's f-partial");
  await start();
  await click("#load-fast");
  await arrived("/nav", "fast", "f-partial on a button leaves the address alone");

  // A redirect names the address, and going back starts append regions over.
  await start();
  await click("#save");
  await arrived("/nav/fast", "fast", "the page a POST redirects to");
  await cdp.eval("location.reload()");
  await cdp.waitFor("window.sameDocument === undefined && document.readyState === 'complete'", "a reload");
  await arrived("/nav/fast", "fast", "a reload after a redirected POST");
  const items = () => cdp.eval(`[...document.querySelectorAll("li")].map((li) => li.textContent).join()`);
  await start();
  await click("#to-page-2");
  await arrived("/nav/feed?page=2", "item 2", "the second page of a feed");
  await click("#to-page-3");
  await arrived("/nav/feed?page=3", "item 3", "the third page of a feed");
  assert.equal(await items(), "item 2,item 3");
  await cdp.eval("history.back()");
  await cdp.waitFor(`document.querySelectorAll("li").length === 1`, "back to the second page");
  assert.equal(await items(), "item 2");

  // The browser follows a redirect to another site; the runtime never asks for it.
  const otherSite = baseUrl.replace("127.0.0.1", "localhost");
  for (const [id, path] of [
    ["#pay", "/nav/paid?by=form"],
    ["#to-partner", "/nav/paid?by=link"],
  ]) {
    await start();
    askedOtherSite.length = 0;
    await click(id);
    await cdp.waitFor(
      `location.href === ${JSON.stringify(otherSite + path)} && document.body?.innerText === "paid, partial: false"`,
      `the other site after ${id}`,
    );
    assert.deepEqual(askedOtherSite, [`Document GET ${path}`]);
  }

  // A 307 takes the form along, with all that a browser without frosh sends.
  for (const [id, parts] of [
    ["#pay-kept", [`"note=a+%26+b&receipt=slip.txt&by=card"`]],
    ["#pay-kept-partial", [`"note=a+%26+b&receipt=slip.txt&by=wallet"`]],
    ["#pay-kept-file", ["name=\\\"note", "=\\\"slip.txt", "line 1\\r\\nline 2\\n", "invoice"]],
  ]) {
    const received = [];
    for (const clientNav of ["false", "true"]) {
      await start();
      askedOtherSite.length = 0;
      await cdp.eval(`(() => {
        const { form } = document.querySelector("${id}");
        form.setAttribute("f-client-nav", "${clientNav}");
        const files = new DataTransfer();
        files.items.add(new File(["line 1\\r\\nline 2\\n"], "slip.txt", { type: "text/plain" }));
        form.elements.receipt.files = files.files;
      })()`);
      await click(id);
      await cdp.waitFor(
        `location.href === ${JSON.stringify(`${otherSite}/nav/paid`)} && document.readyState === "complete"`,
        `the other site after ${id}`,
      );
      assert.deepEqual(askedOtherSite, ["Document POST /nav/paid"]);
      const text = await cdp.eval("document.body.textContent");
      received.push(text.replace(/----WebKitFormBoundary\w+/g, "boundary"));
    }
    const [origin, sentOn] = [` null ${baseUrl}/ cross-site `, " null - cross-site "];
    assert.ok(received[0].includes(origin), `the browser's own redirect hides the origin: ${received[0]}`);
    assert.equal(received[1], received[0].replace(origin, sentOn));
    for (const part of parts) assert.ok(received[0].includes(part), `${part} in ${received[0]}`);
  }

  // The fields of a form hide what it has from the DOM under their names.
  await start();
  await click("#to-named");
  await arrived("/nav/named", "first part", "a region with a form at its top");
  assert.equal(await cdp.eval(`typeof document.querySelector("#named").getAttribute`), "object");
  await cdp.waitFor(`document.querySelector("#named [data-frosh-hydrated]")`, "an island in that form");
  const signup = `document.querySelector("[data-frosh-key=signup] button")`;
  await cdp.waitFor(`${signup}?.form.dataset.froshHydrated === "1"`, "an island whose wrapper is a form");
  assert.equal(await cdp.eval(`document.querySelector("[name=remarks]").value`), "none");
  await cdp.eval(`${signup}.click()`);
  await cdp.waitFor(`${signup}.textContent === "1 of 5 seats"`, "a click in that island");
  await click("#to-named-again");
  await arrived("/nav/named/again", "fourth part", "a page with the same island");
  await cdp.waitFor(`${signup}.textContent === "1 of 6 seats"`, "its new props and old state");
  const properties = `[...document.querySelectorAll("*")].flatMap(Object.keys).filter((name) => /frosh/i.test(name))`;
  assert.deepEqual(await cdp.eval(properties), [], "a field could hide a property of frosh's own");
  await click("#to-part");
  await arrived("/nav/part", "second part", "a region in that form");
  await click("#send-named");
  await cdp.waitFor(`document.body.innerText.includes("results action=&")`, "the answer to that form");
  assert.equal(await inPlace(), true, "all of these are swapped");
  await cdp.eval("history.back()");
  // This page has no region for that response, so the browser loads it.
  await cdp.waitFor("window.sameDocument === undefined && document.readyState === 'complete'", "back to the part");

  // An image with a name hides what the document has from the DOM under it.
  for (const isLoaded of [true, false]) {
    await start(isLoaded ? "/nav/images" : "/nav");
    if (!isLoaded) await click("#to-images");
    await cdp.waitFor("document.body instanceof HTMLImageElement", "a page with named images");
    await cdp.waitFor(`document.getElementById("greet-named").form.parentNode.querySelector("[data-frosh-hydrated='1']")`, "an island beside named images");
    await cdp.eval(isLoaded ? `document.getElementById("to-long").click()` : `document.getElementById("greet-named").click()`);
    const heading = isLoaded ? "long" : 'greet {"who": "Bo"}';
    await cdp.waitFor(`document.querySelector("h1")?.textContent === ${JSON.stringify(heading)}`, "the page after named images");
    assert.equal(await inPlace(), true, "a page with named images is swapped out");
  }

  // Scroll and focus go where the reader expects them.
  await start();
  await click("#to-total");
  await cdp.waitFor(
    `Math.abs(document.querySelector("#total")?.getBoundingClientRect().top) < 2`,
    "a scroll to the fragment after a view transition",
  );
  await cdp.eval("history.back()");
  await arrived("/nav", "start", "back to the top of a page");
  await new Promise((resolve) => setTimeout(resolve, 100));
  assert.equal(await cdp.eval("scrollY"), 0, "the scroll position of the page left does not stick");
  await cdp.eval("history.forward()");
  await arrived("/nav/long#total", "long", "forward to the long page");
  await cdp.eval("scrollTo(0, 500)");
  await click("#to-fast");
  await arrived("/nav/fast", "fast", "a page to come back from");
  await cdp.waitFor("scrollY === 0", "the top of a new page");
  await cdp.eval("history.back()");
  await cdp.waitFor(`document.querySelector("#total") && scrollY === 500`, "the scroll position of an entry");
  await start();
  await cdp.eval(`(() => {
    const form = document.querySelector("#live");
    form.addEventListener("input", () => form.requestSubmit());
    form.elements.q.focus();
  })()`);
  await cdp.send("Input.insertText", { text: "r" });
  await arrived("/nav/results?q=r", "results q=r", "a search on the first key");
  await cdp.send("Input.insertText", { text: "s" });
  await arrived("/nav/results?q=rs", "results q=rs", "a search on the second key");
  await cdp.eval(`document.body.setAttribute("f-client-nav", "true"); location.reload()`);
  await cdp.waitFor("window.sameDocument === undefined && document.readyState === 'complete'", "a real reload");

  // The page gone back to has to be loaded, which must not end what comes next.
  const goBackToLoad = async () => {
    await start("/nav/once");
    await click("#to-fast");
    await arrived("/nav/fast", "fast", "a page to go back from");
    await cdp.eval("history.back()");
    await cdp.waitFor("location.pathname === '/nav/once'", "the address of the page gone back to");
  };
  const slowLink = `document.querySelector("#to-slow")`;
  for (const [name, follow, isSwapped] of [
    ["a link", `${slowLink}.click()`, true],
    ["a link of the browser's", `${slowLink}.setAttribute("f-client-nav", "false"); ${slowLink}.click()`, false],
    ["a form of the browser's", `(() => {
      const form = document.querySelector("#live");
      form.setAttribute("f-client-nav", "false");
      form.setAttribute("action", "/nav/slow");
      form.requestSubmit();
    })()`, false],
  ]) {
    await goBackToLoad();
    await cdp.eval(follow);
    await cdp.waitFor(`location.pathname === "/nav/slow" && document.body.innerText.includes("slow")`, `${name} after going back`);
    assert.equal(await inPlace(), isSwapped, name);
  }

  // One that another script takes over brings no page.
  await goBackToLoad();
  await cdp.eval(`addEventListener("click", (event) => event.preventDefault(), { once: true });
    document.querySelector("#to-slow").setAttribute("f-client-nav", "false")`);
  await click("#to-slow");
  await cdp.waitFor("window.sameDocument === undefined && document.body?.innerText.includes('once')", "the reload");

  // Nor may it end a download.
  await goBackToLoad();
  downloads.length = 0;
  await click("#to-report");
  await new Promise((resolve) => setTimeout(resolve, 800));
  assert.deepEqual(downloads, ["completed"], "the report arrives");
  assert.equal(await inPlace(), true, "nothing tells that it has, so there is no reload");
  await click("#to-slow");
  await arrived("/nav/slow", "slow", "the next navigation puts it right");

  // The slow page answers after the fast one it was given up for.
  await start();
  await click("#to-slow");
  await click("#to-fast");
  await arrived("/nav/fast", "fast", "the newer of two navigations");
  await new Promise((resolve) => setTimeout(resolve, 600));
  await arrived("/nav/fast", "fast", "a late response leaves the page alone");
  assert.equal(await cdp.eval(`document.documentElement.hasAttribute("data-frosh-loading")`), false);
}

export async function checkNavigation(cdp, baseUrl) {
  const askedOtherSite = [];
  cdp.on("Network.requestWillBeSent", ({ type, request }) => {
    const { hostname, pathname, search } = new URL(request.url);
    if (hostname !== "localhost" || pathname === "/favicon.ico") return;
    askedOtherSite.push(`${type} ${request.method} ${pathname}${search}`);
  });
  await cdp.send("Network.enable");
  const downloads = [];
  cdp.on("Browser.downloadProgress", ({ state }) => state !== "inProgress" && downloads.push(state));
  const downloadPath = fs.mkdtempSync(path.join(os.tmpdir(), "frosh-downloads-"));
  await cdp.send("Browser.setDownloadBehavior", { behavior: "allow", downloadPath, eventsEnabled: true });
  await walk(cdp, baseUrl, askedOtherSite, downloads);
  const { identifier } = await cdp.send("Page.addScriptToEvaluateOnNewDocument", {
    source: HIDE_NAVIGATION_API,
  });
  await walk(cdp, baseUrl, askedOtherSite, downloads);
  await cdp.send("Browser.setDownloadBehavior", { behavior: "default" });
  fs.rmSync(downloadPath, { recursive: true, force: true });
  await cdp.send("Network.disable");
  await cdp.send("Page.removeScriptToEvaluateOnNewDocument", { identifier });

  // Chrome logs every 4xx and 5xx response, including the ones asked for here.
  const unexpected = cdp.errors.filter((err) => !err.includes("the server responded with a status of"));
  cdp.errors.splice(0, cdp.errors.length, ...unexpected);
}
