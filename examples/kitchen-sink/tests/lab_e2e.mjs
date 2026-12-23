import assert from "node:assert/strict";

const all = (selector) => `[...document.querySelectorAll(${JSON.stringify(selector)})]`;

async function open(cdp, url) {
  await cdp.send("Page.navigate", { url });
  await cdp.waitFor(
    `document.readyState === "complete" && ${all("[data-frosh-island]")}.every((e) => e.dataset.froshHydrated === "1")`,
    `hydration of ${url}`,
    15000,
  );
}

const click = (cdp, selector) =>
  cdp.eval(`document.querySelector(${JSON.stringify(selector)}).click()`);

const textOf = (cdp, selector) =>
  cdp.eval(`document.querySelector(${JSON.stringify(selector)})?.textContent ?? null`);

const waitForText = (cdp, selector, text, label) =>
  cdp.waitFor(
    `(document.querySelector(${JSON.stringify(selector)})?.textContent ?? "") === ${JSON.stringify(text)}`,
    `${label} (wanted ${JSON.stringify(text)})`,
  );

async function press(cdp, selector) {
  await cdp.eval(`document.querySelector(${JSON.stringify(selector)}).focus()`);
  await cdp.send("Input.dispatchKeyEvent", { type: "keyDown", key: "x", code: "KeyX", text: "x" });
  await cdp.send("Input.dispatchKeyEvent", { type: "keyUp", key: "x", code: "KeyX" });
}

export async function checkSlotToggling(cdp, base) {
  await open(cdp, `${base}/lab/slots`);
  const toggle = "#opened .disclosure > button";
  await click(cdp, "#opened [data-frosh-island=Counter] button");
  await waitForText(cdp, "#opened [data-frosh-island=Counter]", "Count: 2", "island in an open slot");
  const widget = "#opened [data-frosh-js-island] button";
  await waitForText(cdp, widget, "widget: 0", "JS island in an open slot");
  await click(cdp, toggle);
  await waitForText(cdp, toggle, "Show", "closed disclosure");
  assert.equal(await textOf(cdp, "#opened p"), null);
  await cdp.waitFor(`window.__labUnmounted?.length === 1`, "cleanup of a JS island in a closed slot");
  await click(cdp, "#opened > [data-frosh-island=SignalTrigger] button");
  await waitForText(cdp, "#opened > [data-frosh-island=SignalTrigger]", "Bump (2)", "signal while closed");
  await click(cdp, toggle);
  await waitForText(cdp, "#opened p", "opened text", "reopened slot");
  await click(cdp, "#opened [data-frosh-island=Counter] button");
  await waitForText(cdp, "#opened [data-frosh-island=Counter]", "Count: 2", "island in a reopened slot");
  const inner = "#opened .disclosure [data-frosh-island=SignalTrigger]";
  await waitForText(cdp, inner, "Bump (2)", "live signal in a reopened slot");
  await click(cdp, `${inner} button`);
  await waitForText(cdp, "#opened > [data-frosh-island=SignalTrigger]", "Bump (3)", "signal out of a slot");

  await waitForText(cdp, widget, "widget: 0", "JS island in a reopened slot");
  await click(cdp, widget);
  await waitForText(cdp, widget, "widget: 1", "click on a JS island in a reopened slot");

  await click(cdp, "#closed button");
  await waitForText(cdp, "#closed p", "closed text", "slot closed at first render");
  await click(cdp, "#closed [data-frosh-island=Counter] button");
  await waitForText(cdp, "#closed [data-frosh-island=Counter]", "Count: 21", "island in a late slot");

  await click(cdp, "#tabs button");
  await waitForText(cdp, "#tabs p", "second tab", "the other slot in one view");
  await click(cdp, "#tabs [data-frosh-island=Counter] button");
  await waitForText(cdp, "#tabs [data-frosh-island=Counter]", "Count: 41", "island in the other slot");
  assert.equal(await cdp.eval(`${all("#tabs p")}.length`), 1);
  assert.equal(await textOf(cdp, "#tabs footer"), "", "an omitted slot must stay empty");

  await click(cdp, "#propless button");
  await waitForText(cdp, "#propless", "Dark", "island without props");
}

export async function checkNestedSlots(cdp, base) {
  await open(cdp, `${base}/lab/slots`);
  for (const name of ["one", "two"]) {
    assert.equal(await textOf(cdp, `#nested-${name} .inner`), `inner body ${name}`);
    await click(cdp, `#nested-${name} .disclosure button`);
    await waitForText(cdp, `#nested-${name} .deep`, `deep body ${name}`, "nested slot");
  }
  assert.equal(await cdp.eval(`${all("#nested-one p")}.length`), 3);
}

export async function checkSlotEvents(cdp, base) {
  await open(cdp, `${base}/lab/slots`);
  await press(cdp, "#events input");
  await waitForText(cdp, "#events [data-frosh-island=SearchBox] output", "keys=1", "key in a nested island");
  assert.equal(await textOf(cdp, "#events output"), "clicks=0 removals=0");
  await press(cdp, "#events button");
  await waitForText(cdp, "#events output", "clicks=0 removals=1", "key in the outer island");
  await click(cdp, "#events p");
  await waitForText(cdp, "#events output", "clicks=1 removals=1", "click on slot content");
  await click(cdp, "#events input");
  await waitForText(cdp, "#events output", "clicks=2 removals=1", "click in an island in a slot");
}

export async function checkSlotsAcrossNavigation(cdp, base) {
  await open(cdp, `${base}/lab/pages/one`);
  await click(cdp, "#to-two");
  await waitForText(cdp, "#region h1", "two", "navigation to the second page");

  const shell = "#region [data-frosh-island=SlotShell]";
  await cdp.waitFor(`document.querySelectorAll("#region [data-frosh-hydrated='1']").length === 3`, "swapped islands");
  assert.equal(await textOf(cdp, `${shell} p`), "open two");
  await click(cdp, `${shell} button`);
  await waitForText(cdp, `${shell} button`, "Count: 201", "island in the new page's slot");

  const disclosure = "#region [data-frosh-island=Disclosure]";
  await click(cdp, `${disclosure} button`);
  await waitForText(cdp, `${disclosure} p`, "closed two", "the new page's closed slot");
  await click(cdp, `${disclosure} [data-frosh-island=Counter] button`);
  await waitForText(cdp, `${disclosure} [data-frosh-island=Counter]`, "Count: 251", "island in it");

  await click(cdp, "aside button");
  await waitForText(cdp, "aside p", "aside one", "a slot of an island that outlived its page");
}

export async function checkSignalsOfClosedSlots(cdp, base) {
  await open(cdp, `${base}/lab/pages/one`);
  const trigger = "aside [data-frosh-island=SignalTrigger]";
  const probe = "aside [data-frosh-js-island] button";
  await click(cdp, "aside button");
  await waitForText(cdp, probe, "JS: 1", "a signal in an opened slot");
  await click(cdp, `${trigger} button`);
  await waitForText(cdp, probe, "JS: 2", "a write in a slot");
  await click(cdp, "aside button");
  await cdp.waitFor(`document.querySelector("aside p") === null`, "the slot to close");

  await click(cdp, "#to-two");
  await waitForText(cdp, "#region h1", "two", "navigation with a closed slot");
  await click(cdp, "aside button");
  await waitForText(cdp, trigger, "Bump (2)", "the signal in a slot closed during a navigation");
  await waitForText(cdp, probe, "JS: 2", "the same signal in a JS island");
  await click(cdp, probe);
  await waitForText(cdp, trigger, "Bump (3)", "a JS write in the reopened slot");
}

export async function checkFailingIslands(cdp, base) {
  await cdp.send("Page.navigate", { url: `${base}/lab/failures` });
  const gauge = "#sound [data-frosh-island=Gauge]";
  const trigger = "#sound [data-frosh-island=SignalTrigger]";
  await cdp.waitFor(`document.querySelectorAll("#sound [data-frosh-hydrated='1']").length === 2`, "sound islands", 15000);
  await click(cdp, `${gauge} button`);
  await waitForText(cdp, gauge, "level=1.5 presses=1", "island after two that failed");
  for (const bumped of [2, 3]) {
    await click(cdp, `${trigger} button`);
    await waitForText(cdp, trigger, `Bump (${bumped})`, "signal shared with an island that failed");
  }
  await waitForText(cdp, "#sound [data-frosh-js-island] button", "widget: 0", "JS island after two that failed");
  assert.equal(await textOf(cdp, "[data-frosh-island=BrowserOnly] b"), "server 1");

  await cdp.waitFor(`document.querySelectorAll("[data-frosh-hydrated='1']").length === 2`, "failed islands left alone");
  const reported = cdp.errors.splice(0).filter((error) => error.includes("frosh:"));
  assert.equal(reported.length, 5, reported.join("\n"));
  for (const name of ["Gauge", "BrowserOnly", "HostsWidget", "/lab/throws.js", "/lab/missing.js"]) {
    assert.ok(reported.some((error) => error.includes(name)), `${name} must be named in ${reported.join("\n")}`);
  }
}

export async function checkHeadInIslands(cdp, base) {
  await open(cdp, `${base}/lab/head`);
  const head = (selector) =>
    cdp.eval(`[...document.head.querySelectorAll(${JSON.stringify(selector)})].map((e) => e.content ?? e.textContent)`);
  const waitForTitle = (title) => cdp.waitFor(`document.title === ${JSON.stringify(title)}`, `the title ${title}`);

  await waitForTitle("(0) Inbox");
  await click(cdp, "#unread button");
  await waitForTitle("(1) Inbox");
  assert.deepEqual(await head("meta[name=many-unread]"), []);
  await click(cdp, "#unread button");
  await waitForTitle("(2) Inbox");
  assert.deepEqual(await head("meta[name=unread]"), [`2 > "><img class='injected'>`]);
  assert.equal(await textOf(cdp, ".injected"), null, "a value must not become markup");
  assert.deepEqual(await head("meta[name=many-unread]"), ["yes"]);
  assert.equal((await head("title")).length, 1);
  const styles = await head("style");
  assert.equal(styles.filter((style) => style.includes(".unread")).length, 1);

  await click(cdp, "#panel button");
  await waitForTitle("Panel");
  await click(cdp, "#panel button");
  await waitForTitle("(2) Inbox");

  await click(cdp, "#beside button");
  await waitForText(cdp, "#beside", "Count: 2", "island beside islands with a Head");

  await cdp.send("Page.navigate", { url: `${base}/lab/late-head` });
  await waitForTitle("(0) Late");
  await click(cdp, "#late button");
  await waitForTitle("(1) Late");
}

export async function checkLateSlots(cdp, base) {
  await open(cdp, `${base}/lab/late-slots`);
  await cdp.waitFor(`document.querySelector("[id^=__frosh_r_]") === null`, "the boundary's arrival");

  const disclosure = "#late-slot > [data-frosh-island=Disclosure]";
  await click(cdp, `${disclosure} button`);
  const counter = `${disclosure} [data-frosh-slot-target] > [data-frosh-island=Counter]`;
  await waitForText(cdp, counter, "Count: 300", "a boundary in a slot that was closed when it arrived");
  await cdp.waitFor(`document.querySelectorAll("#late-slot [data-frosh-hydrated='1']").length === 3`, "its islands");
  await click(cdp, `${counter} button`);
  await waitForText(cdp, counter, "Count: 301", "an island in it");

  await click(cdp, `${disclosure} ${disclosure.split(" > ")[1]} button`);
  await waitForText(cdp, "#late-slot .deep", "deep", "a slot the boundary brought");
  const spilled = `[...document.querySelectorAll(".stray")].some((el) => !el.closest("#late-slot p"))`;
  assert.equal(await cdp.eval(spilled), false, "a stray </template> let slot content out");

  await click(cdp, "#late-widget button");
  await waitForText(cdp, "#late-widget [data-frosh-js-island]", "late: 0", "a JS island the boundary brought");
}

export async function checkHeadsWithoutKeys(cdp, base) {
  await open(cdp, `${base}/lab/theme`);
  const dark = [":root { color-scheme: dark }"];
  const waitForThemes = (wanted, label) =>
    cdp.waitFor(
      `JSON.stringify([...document.head.querySelectorAll("style")].map((e) => e.textContent)) === ${JSON.stringify(JSON.stringify(wanted))}`,
      label,
    );
  await waitForThemes(dark, "one sheet for two islands, without the server's guess");
  await click(cdp, "#first button");
  await click(cdp, "#second button");
  await waitForThemes([], "no sheet once neither island has one");
  await click(cdp, "#first button");
  await click(cdp, "#second button");
  await waitForThemes(dark, "one sheet again");
  await click(cdp, "#first button");
  await waitForThemes(dark, "the sheet of the island that kept it");
}

export async function checkHeadsAcrossNavigation(cdp, base) {
  const readHead = `JSON.stringify([...document.head.children]
    .filter((e) => !/preload/.test(e.rel))
    .map((e) => e.outerHTML.replace(/ nonce=""/, ""))
    .sort())`;
  const heads = {};
  for (const page of ["one", "also", "two", "bare"]) {
    await open(cdp, `${base}/lab/heads/${page}`);
    await cdp.waitFor(`document.head.innerHTML.includes("scheme: dark")`, "the theme of a loaded page");
    heads[page] = await cdp.eval(readHead);
    assert.equal(heads[page].split("scheme:").length, 2, "two islands share a sheet");
  }
  assert.equal(heads.two.split("stylesheet").length, 2, "two equal sheets are one");

  for (const page of ["one", "also", "two", "bare", "two", "also", "bare", "one", "two"]) {
    await click(cdp, `#to-${page}`);
    await waitForText(cdp, "h1", page, "navigation");
    await cdp.waitFor(`${readHead} === ${JSON.stringify(heads[page])}`, `the head of ${page}`).catch(async (err) => {
      throw new Error(`${err.message}\nwanted ${heads[page]}\n   got ${await cdp.eval(readHead)}`);
    });
  }
}
