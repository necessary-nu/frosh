import assert from "node:assert/strict";

const HIDE_NAVIGATION_API =
  "delete window.NavigationPrecommitController; Object.defineProperty(window, 'navigation', { value: undefined });";

async function walk(cdp, baseUrl) {
  const click = (selector) => cdp.eval(`document.querySelector(${JSON.stringify(selector)}).click()`);
  const start = async (path = "/nav") => {
    await cdp.send("Page.navigate", { url: baseUrl + path });
    await cdp.waitFor(
      `location.pathname === ${JSON.stringify(path)} && document.readyState === "complete"`,
      `load of ${path}`,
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

  // Forms reach the server as the browser would send them.
  await start();
  await click("#greet");
  await arrived("/nav/greet", 'greet {"how": "warmly", "who": "Ada & co"}', "a urlencoded POST");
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
  await walk(cdp, baseUrl);
  const { identifier } = await cdp.send("Page.addScriptToEvaluateOnNewDocument", {
    source: HIDE_NAVIGATION_API,
  });
  await walk(cdp, baseUrl);
  await cdp.send("Page.removeScriptToEvaluateOnNewDocument", { identifier });

  // Chrome logs every 4xx and 5xx response, including the ones asked for here.
  const unexpected = cdp.errors.filter((err) => !err.includes("the server responded with a status of"));
  cdp.errors.splice(0, cdp.errors.length, ...unexpected);
}
