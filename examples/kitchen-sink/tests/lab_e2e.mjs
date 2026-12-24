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

  await cdp.eval(`document.addEventListener("click", () => { window.clicksOnPage = (window.clicksOnPage ?? 0) + 1; })`);
  await click(cdp, "#events [data-frosh-island=SearchBox] button");
  await waitForText(cdp, "#events [data-frosh-island=SearchBox] output", "keys=0", "a handler that stops its event");
  assert.equal(await cdp.eval("window.clicksOnPage"), 1, "a stopped event must reach other listeners");
  await click(cdp, "#events p");
  await waitForText(cdp, "#events output", "clicks=3 removals=1", "only the click after the stopped one");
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
  const marks = () =>
    cdp.eval(`${all("aside a")}.map((link) => link.textContent + ":" + link.getAttribute("aria-current"))`);
  assert.deepEqual(await marks(), ["One:null", "Two:page"], "links in a slot that opens after a navigation");
  await click(cdp, "aside .disclosure .disclosure button");
  await cdp.waitFor(`${all("aside a")}.length === 4`, "a slot in that slot");
  assert.deepEqual((await marks()).slice(2), ["One:null", "Two:page"], "links in a slot in a slot");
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

export async function checkKeptIslands(cdp, base) {
  await open(cdp, `${base}/lab/kept/1`);
  const cart = "[data-frosh-key=open-cart]";
  const closed = "[data-frosh-key=closed-cart]";
  const counters = `${cart} [data-frosh-slot-target] [data-frosh-island=Counter]`;
  const slotted = () => cdp.eval(`${all(`${counters} button`)}.map((button) => button.textContent)`);
  await waitForText(cdp, "[data-frosh-key=js]", "NOK, mounted as NOK", "a JS island beside kept ones");
  await click(cdp, `${cart} .add`);
  await click(cdp, `${cart} .pay`);
  await click(cdp, `${counters}[data-frosh-key] button`);
  await click(cdp, `${counters}:not([data-frosh-key]) button`);
  await click(cdp, "[data-frosh-key=title] button");
  await cdp.waitFor(`document.title === "(1) NOK"`, "the title of an island");
  await waitForText(cdp, `${closed} .pay`, "101 NOK", "a signal of the first page");
  await cdp.waitFor(`${all(`${counters} button`)}[1].textContent === "Count: 1001"`, "a click in the slot");
  await cdp.eval(`(() => {
    window.__cart = document.querySelector("${cart}");
    const note = window.__cart.querySelector("input");
    note.value = "gift";
    note.focus();
    note.setSelectionRange(1, 3);
  })()`);

  await click(cdp, "#kept-2");
  await waitForText(cdp, "#kept h1", "page 2", "navigation to a page with the same islands");
  await waitForText(cdp, `${cart} .pay`, "200 SEK", "new props and signal of a kept island");
  assert.equal(await textOf(cdp, `${cart} .add`), "2 items", "the state of a kept island");
  assert.deepEqual(
    await cdp.eval(`(() => {
      const note = document.activeElement;
      return [document.querySelector("${cart}") === window.__cart, note.value, note.selectionStart, note.selectionEnd];
    })()`),
    [true, "gift", 1, 3],
    "the element, focus and text of a kept island",
  );
  await waitForText(cdp, `${cart} p`, "details 2", "the new content of an open slot");
  await cdp.waitFor(`document.querySelectorAll("#kept [data-frosh-hydrated='1']").length === 8`, "islands of the new page");
  await cdp.waitFor(`document.title === "(1) SEK"`, "the title of a kept island");
  assert.deepEqual(await slotted(), ["Count: 11", "Count: 2000"], "islands in a slot are kept by key");
  await waitForText(cdp, "[data-frosh-key=js]", "SEK, mounted as NOK", "new props of a kept JS island");
  await waitForText(cdp, `${cart} [data-frosh-key=js-in-slot]`, "slot 2, mounted as slot 1", "a kept JS island in a slot");
  await click(cdp, `${counters}[data-frosh-key] button`);
  await click(cdp, `${counters}:not([data-frosh-key]) button`);
  await cdp.waitFor(`${all(`${counters} button`)}[1].textContent === "Count: 2001"`, "a new island in the slot");
  assert.deepEqual(await slotted(), ["Count: 12", "Count: 2001"]);

  await click(cdp, `${closed} .toggle`);
  await waitForText(cdp, `${closed} p`, "details 2", "a slot that was closed during the navigation");
  await click(cdp, "#kept > [data-frosh-island=SignalTrigger] button");
  await waitForText(cdp, `${cart} .pay`, "201 SEK", "a kept island follows the new page's signal");
  await click(cdp, `${cart} .pay`);
  await waitForText(cdp, "#kept > [data-frosh-island=SignalTrigger] button", "Bump (202)", "and writes to it");
  await waitForText(cdp, "[data-frosh-key=progress] button", "2% 0", "another kept island");

  // Answers whether the click was handled: the handler prevents its default.
  const useFragile = () =>
    cdp.eval(`(() => {
      const button = document.querySelector("[data-frosh-key=fragile] button");
      button.dispatchEvent(new FocusEvent("focus"));
      return !button.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }));
    })()`);
  assert.equal(await useFragile(), true, "an island that works handles events");
  await waitForText(cdp, "[data-frosh-key=fragile]", "level 22 events", "an island before it breaks");

  await click(cdp, "#kept-3");
  await waitForText(cdp, `${cart} .pay`, "300 EUR", "props of the third page");
  await waitForText(cdp, `${cart} p`, "details 3", "a slot of the third page");
  await cdp.waitFor(`document.querySelector("[data-frosh-hydrated=failed]") !== null`, "an island that breaks");
  const reported = cdp.errors.splice(0).filter((error) => error.includes("frosh:"));
  assert.equal(reported.length, 3, reported.join("\n"));
  assert.ok(reported.some((error) => /`Fragile` failed to start again/.test(error)), reported.join("\n"));
  assert.ok(reported.some((error) => /`Progress` .*keeps its old props: `done`: 101 is no percentage/.test(error)));
  assert.ok(reported.some((error) => /`Fragile` failed to take its new props: .*level 3/s.test(error)));
  await click(cdp, "[data-frosh-key=progress] button");
  await waitForText(cdp, "[data-frosh-key=progress] button", "2% 1", "an island whose new props do not decode");
  assert.equal(await useFragile(), false, "an island that broke handles no events");
  await click(cdp, `${closed} .add`);
  await waitForText(cdp, `${closed} .add`, "2 items", "an island beside one that broke");
  assert.equal(await textOf(cdp, "[data-frosh-key=fragile]"), "level 22 events");
  assert.deepEqual(cdp.errors, [], "an event on an island that broke");

  await click(cdp, "#kept-1");
  await waitForText(cdp, `${cart} .pay`, "100 NOK", "the first page again");
  await waitForText(cdp, "[data-frosh-key=fragile]", "level 10 events", "a new island in place of the broken one");
  await waitForText(cdp, "[data-frosh-key=progress] button", "1% 1", "props that decode again");
}

// With the packages themselves, in the shims that `frosh build` writes.
export async function checkComponentIslands(cdp, base) {
  await open(cdp, `${base}/lab/components/1`);
  const keys = ["ReactNote", "PreactNote"].flatMap((name) => [`${name}-drawn`, `${name}-hydrated`]);
  const button = (key) => `[data-frosh-key=${key}] button`;
  for (const key of keys) {
    await cdp.waitFor(`document.querySelector("[data-frosh-key=${key}]").dataset.froshJsHydrated === "1"`, `mount of ${key}`);
    await waitForText(cdp, button(key), "NOK, first NOK, 0 clicks", key);
    await click(cdp, button(key));
    await waitForText(cdp, button(key), "NOK, first NOK, 1 clicks", `a click on ${key}`);
  }
  const badge = "[data-frosh-key=ReactBadge]";
  await waitForText(cdp, `${badge} b`, "NOK", "a component without an import");
  const isReacts = `Object.keys(document.querySelector("${badge}")).some((key) => key.startsWith("__reactContainer"))`;
  assert.equal(await cdp.eval(isReacts), true, "its framework is known from the config");
  await cdp.eval(`(() => {
    window.__inputs = ${all("[data-frosh-js-island] input")};
    window.__inputs.forEach((input, index) => (input.value = "note " + index));
    window.__inputs[0].focus();
  })()`);

  await click(cdp, "#components-2");
  await waitForText(cdp, "h1", "page 2", "navigation to a page with the same components");
  for (const key of keys) {
    await waitForText(cdp, button(key), "SEK, first NOK, 1 clicks", `new props and old state of ${key}`);
  }
  await waitForText(cdp, `${badge} b`, "SEK", "its new props");
  assert.deepEqual(
    await cdp.eval(`${all("[data-frosh-js-island] input")}.map((input, index) =>
      [input === window.__inputs[index], input.value, input === document.activeElement])`),
    [0, 1, 2, 3].map((index) => [true, `note ${index}`, index === 0]),
    "the elements, text and focus of kept components",
  );
  await click(cdp, "#components-3");
  await cdp.waitFor(`window.__leftNotes?.length === 4`, "the components to unmount");
  assert.deepEqual(cdp.errors.splice(0), [], "neither React nor Preact complains");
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

export async function checkLaterPanics(cdp, base) {
  await open(cdp, `${base}/lab/fuses`);
  const fuse = (place, button) => `[data-frosh-key=${place}] .${button}`;
  const state = (place) => cdp.eval(`document.querySelector("[data-frosh-key=${place}]").dataset.froshHydrated`);
  const headOf = (place) => cdp.eval(`${all(`meta[name=fuse-${place}]`)}.map((meta) => meta.content)`);
  const trigger = "[data-frosh-island=SignalTrigger] button";
  const pressIn = async (place, count) => {
    await click(cdp, fuse(place, "press"));
    await waitForText(cdp, fuse(place, "press"), `${count} presses`, `an island that handles events: ${place}`);
  };

  await click(cdp, fuse("handler", "handler"));
  await click(cdp, fuse("handler", "child"));
  await pressIn("handler", 1);
  await click(cdp, fuse("handler", "child"));
  await waitForText(cdp, fuse("handler", "load"), "load 2", "a child's handler that panicked before");

  await click(cdp, fuse("handler", "writing"));
  await waitForText(cdp, fuse("handler", "press"), "2 presses", "a handler that panicked while it wrote a shared signal");
  assert.equal(await textOf(cdp, fuse("handler", "load")), "load 2", "the last whole value");
  await click(cdp, trigger);
  await waitForText(cdp, fuse("handler", "load"), "load 3", "a signal that was being written");
  await click(cdp, fuse("handler", "reading"));
  await click(cdp, fuse("handler", "load"));
  await waitForText(cdp, trigger, "Bump (4)", "a signal that was being read");
  await pressIn("handler", 3);

  // Each breaks the island, which starts again with what is not its own.
  const breaks = { render: "render", task: "task", effect: "effect", handler: "own" };
  for (const [place, button] of Object.entries(breaks)) {
    if (place !== "handler") await pressIn(place, 1);
    const counter = `[data-frosh-key=${place}] [data-frosh-island=Counter] button`;
    await click(cdp, counter);
    await waitForText(cdp, counter, "Count: 6", `an island in a slot of one that works: ${place}`);
    await click(cdp, fuse(place, button));
    await waitForText(cdp, fuse(place, "press"), "0 presses", `an island that starts again: ${place}`);
    assert.equal(await textOf(cdp, fuse(place, "load")), "load 4", "with the shared value of now");
    assert.equal(await state(place), "1");
    await cdp.waitFor(`document.querySelector("meta[name=fuse-${place}]")?.content === "0"`, "its head");
    assert.equal(await textOf(cdp, counter), "Count: 6", "the island in its slot has not changed");
    await click(cdp, counter);
    await waitForText(cdp, counter, "Count: 7", `the island in its slot: ${place}`);
    await pressIn(place, 1);
    await cdp.waitFor(`document.querySelector("meta[name=fuse-${place}]").content === "1"`, "its head after an event");
    assert.deepEqual(await headOf(place), ["1"], "nothing is left of its former head");
  }
  await click(cdp, trigger);
  for (const place of Object.keys(breaks)) {
    await waitForText(cdp, fuse(place, "load"), "load 5", `a signal shared with an island that started again: ${place}`);
  }

  for (const time of [2, 3]) {
    await click(cdp, fuse("render", "render"));
    await waitForText(cdp, fuse("render", "press"), "0 presses", `break ${time} within a minute`);
    await pressIn("render", 1);
  }
  await click(cdp, fuse("render", "render"));
  await cdp.waitFor(`document.querySelector("[data-frosh-key=render]").dataset.froshHydrated === "failed"`, "the end of an island that breaks again and again");
  await click(cdp, fuse("render", "press"));
  await click(cdp, trigger);
  await waitForText(cdp, fuse("task", "load"), "load 6", "a signal shared with an island that ended");
  assert.equal(await textOf(cdp, fuse("render", "press")), "1 presses", "an island that ended handles no events");
  assert.equal(await textOf(cdp, fuse("render", "load")), "load 5", "and shows what it did");
  await click(cdp, "[data-frosh-key=render] [data-frosh-island=Counter] button");
  await waitForText(cdp, "[data-frosh-key=render] [data-frosh-island=Counter] button", "Count: 8", "the island in its slot");

  const keys = "[data-frosh-island=Shortcuts] b";
  const resizes = "[data-frosh-island=Shortcuts] i";
  const press = (key) =>
    cdp.eval(`dispatchEvent(new KeyboardEvent("keydown", { key: "${key}", cancelable: true }))`);
  assert.equal(await press("a"), true);
  await waitForText(cdp, keys, "keys: a, load 6", "a key pressed outside the island");
  assert.equal(await press("F1"), false, "a handler can prevent what the browser does");
  await cdp.eval(`dispatchEvent(new Event("keydown"))`);
  await press("Escape");
  await waitForText(cdp, keys, "keys: aF1, load 6", "a listener that panicked");
  await cdp.eval("new Promise((resolve) => setTimeout(resolve, 50))");
  await press("b");
  await waitForText(cdp, keys, "keys: aF1b, load 6", "the key after the one that broke it");
  await click(cdp, "[data-frosh-island=SignalTrigger] button");
  await waitForText(cdp, keys, "keys: aF1b, load 7", "a signal that the listener was writing");
  await cdp.eval(`dispatchEvent(new Event("resize"))`);
  await waitForText(cdp, resizes, "1 resizes", "an event of the window");
  await cdp.eval(`document.dispatchEvent(new Event("visibilitychange"))`);
  await cdp.waitFor(`document.querySelector("${resizes}") === null`, "an event of the document");
  await cdp.eval(`dispatchEvent(new Event("resize"))`);
  await cdp.eval(`document.dispatchEvent(new Event("visibilitychange"))`);
  await waitForText(cdp, resizes, "0 resizes", "a component that listens again");
  await cdp.eval(`dispatchEvent(new Event("resize"))`);
  await waitForText(cdp, resizes, "1 resizes", "one listener for each component");

  const reported = cdp.errors.splice(0).filter((error) => error.includes("frosh:"));
  const restarts = reported.filter((error) => error.includes("has started again"));
  assert.equal(restarts.length, 6, reported.join("\n"));
  const failed = "island `Fuse` failed to handle an event: ";
  const stopped = "island `Fuse` stopped working: ";
  assert.deepEqual(
    reported.filter((error) => !restarts.includes(error)).map((error) => error.match(/frosh: (.*?)panicked at .*\n(.*)/).slice(1, 3)),
    [
      [failed, "short circuit"],
      [failed, "jammed"],
      [failed, "stuck"],
      [failed, "stuck at 3"],
      [stopped, "out of order"],
      [stopped, "melted"],
      [stopped, "worn out"],
      [failed, "stuck for good"],
      ...Array(3).fill([stopped, "out of order"]),
      ["island `Shortcuts` failed to handle an event: ", "no way out"],
    ],
  );
}

export async function checkErrorBoundaries(cdp, base) {
  await cdp.send("Page.navigate", { url: `${base}/lab/boundaries` });
  await cdp.waitFor(`document.querySelectorAll("[data-frosh-hydrated='1']").length === 8`, "islands of the page", 15000);
  for (const [section, initial] of [["on-page", 10], ["streamed", 20]]) {
    const counters = `${all(`#${section} [data-frosh-island=Counter] button`)}.map((e) => e.textContent)`;
    assert.equal(await textOf(cdp, `#${section} p`), "Not in stock");
    await cdp.eval(`${all(`#${section} [data-frosh-island=Counter] button`)}.forEach((e) => e.click())`);
    const wanted = JSON.stringify([initial + 1, initial + 2].map((count) => `Count: ${count}`));
    await cdp.waitFor(`JSON.stringify(${counters}) === ${JSON.stringify(wanted)}`, `counters ${section}`);
  }

  await click(cdp, "#in-slot button");
  for (const [section, item] of [["in-island", "Shoes"], ["in-slot", "Hats"], ["streamed", "Coats"]]) {
    const stock = `#${section} [data-frosh-island=Stock]`;
    await waitForText(cdp, stock, `${item}: unknown Ask again today`, "the fallback in an island");
    await click(cdp, `${stock} button`);
    await waitForText(cdp, stock, `${item}: 3 today`, "the children of a boundary that is reset");
  }

  await cdp.waitFor(`document.querySelector("#unsound [data-frosh-hydrated=failed]") !== null`, "an island that panics");
  await waitForText(cdp, "#unsound [data-frosh-js-island]", "help: 0", "a JS island in the server's fallback");
  await click(cdp, "#unsound [data-frosh-island=Counter] button");
  await waitForText(cdp, "#unsound", "Machine: out of orderCount: 31help: 0.", "an island in the server's fallback");
  const reported = cdp.errors.splice(0).filter((error) => error.includes("frosh:"));
  assert.equal(reported.length, 1, reported.join("\n"));
  assert.match(reported[0], /Unsound/);
}

export async function checkErrorBoundaryInHead(cdp, base) {
  await open(cdp, `${base}/lab/stock-title`);
  const head = `[document.title, ...["stock-of", "robots"].map((name) =>
    [...document.head.querySelectorAll("meta[name=" + name + "]")].map((meta) => meta.content).join())].join("|")`;
  await cdp.waitFor(`${head} === "Shoes: unknown|Shoes|noindex"`, "the fallback in the head").catch(async (err) => {
    throw new Error(`${err.message}\ngot ${await cdp.eval(head)}`);
  });
  await cdp.eval("new Promise((resolve) => setTimeout(resolve, 100))");
  assert.deepEqual(await cdp.eval("window.ran"), ["unknown"], "the fallback's script runs once");
  await click(cdp, "[data-frosh-island=StockTitle] button");
  await cdp.waitFor(`${head} === "Shoes: 3|Shoes|"`, "the children in the head").catch(async (err) => {
    throw new Error(`${err.message}\ngot ${await cdp.eval(head)}`);
  });
}

export async function checkMarkupInNotes(cdp, base) {
  await open(cdp, `${base}/lab/notes/one`);
  const counter = "#notes [data-frosh-island=Counter][data-frosh-key=count]";
  await cdp.eval(`${all(".note")}.forEach((button) => button.click())`);
  await cdp.waitFor(`${all("#notes p")}.length === 1 && ${all("aside p")}.length === 1`, "both notes");
  const real = `${all(`${counter} button`)}.find((button) => button.textContent !== "copied")`;
  await cdp.eval(`${real}.click()`);
  await cdp.waitFor(`${real}.textContent === "Count: 2"`, "the island beside a copy of it");
  await click(cdp, "#to-two");
  await waitForText(cdp, "#notes h1", "two", "a region beside copies of it");
  await cdp.waitFor(`document.querySelectorAll("#notes [data-frosh-hydrated='1']").length === 3`, "the new islands");
  assert.equal(await textOf(cdp, counter), "Count: 2", "the real island must stay");
  assert.equal(await textOf(cdp, "aside p"), "copied", "nothing goes into the copy");
  assert.equal(await textOf(cdp, "#copied"), null, "the copy adds nothing to the head");
  await click(cdp, "#notes .disclosure button");
  await waitForText(cdp, "#notes .disclosure p", "slot two", "a slot beside a copy of it");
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
    await cdp.waitFor(`document.head.querySelector("form") !== null`, "a form with fields named like the DOM's");
    heads[page] = await cdp.eval(readHead);
    assert.equal(heads[page].split("scheme:").length, 2, "two islands share a sheet");
    assert.equal(await cdp.eval(`document.querySelector("body > form, body > meta, body > style")`), null, "the head is whole");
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

export async function checkFormInFallback(cdp, base) {
  await cdp.send("Page.navigate", { url: `${base}/lab/late-form` });
  const press = (form) => cdp.eval(`${form}.querySelector("button").click()`);
  const early = `document.querySelector("#early form")`;
  const isMounted = (form) => `${form}?.dataset.froshHydrated === "1"`;
  await cdp.waitFor(isMounted(early), "the island in the fallback");
  await press(early);
  await waitForText(cdp, "#early button", "1 of 2 seats", "a click in the fallback");
  await cdp.eval(`window.early = ${early}; fetch("/lab/late-form/send")`);
  await cdp.waitFor(isMounted(`document.querySelector("#late form")`), "the island in the boundary");
  await press(`document.querySelector("#late form")`);
  await waitForText(cdp, "#late button", "1 of 3 seats", "a click in the boundary");
  await press("window.early");
  await new Promise((resolve) => setTimeout(resolve, 50));
  assert.equal(await cdp.eval(`window.early.querySelector("button").textContent`), "1 of 2 seats", "the first has ended");
}

export async function checkHeadOfLateNavigation(cdp, base) {
  await open(cdp, `${base}/lab/late-nav`);
  assert.equal(await cdp.eval("document.title"), "Late");
  await cdp.waitFor(`document.querySelector("#to-bare") !== null`, "the boundary with the links");
  await cdp.eval("window.stays = true");
  await click(cdp, "#to-bare");
  await waitForText(cdp, "h1", "bare", "navigation from a late link");
  assert.equal(await cdp.eval("window.stays"), true, "the page must not load");
  assert.deepEqual(
    await cdp.eval(`[document.title, document.head.querySelector("[name=description]")?.content ?? null]`),
    ["Frosh Default", "Default"],
    "the head of the first page must give way to the shell's",
  );
}

export async function checkHeadScripts(cdp, base) {
  const show = async (page, move = () => click(cdp, `#to-${page}`)) => {
    await move();
    await waitForText(cdp, "h1", page, "navigation");
  };
  const takeRun = async (count, label) => {
    await cdp.waitFor(`window.ran?.length >= ${count}`, label).catch(async (err) => {
      throw new Error(`${err.message}\nonly ran: ${await cdp.eval("window.ran")}`);
    });
    return cdp.eval("window.ran.splice(0)");
  };
  const assertOrder = (ran, wanted) => {
    assert.deepEqual(ran.filter((name) => name !== "async"), wanted);
    assert.ok(ran.indexOf("async") > ran.indexOf("quick"), `an earlier script comes first: ${ran}`);
  };
  const isStyled = () =>
    cdp.eval(`getComputedStyle(document.documentElement).getPropertyValue("--signed") === "yes"`);
  const inOrder = ["slow", "after slow", "quick", "hashed", "deferred", "module"];

  await open(cdp, `${base}/lab/scripts/all`);
  assertOrder(await takeRun(7, "the scripts of a load"), inOrder);
  assert.ok(await isStyled(), "a load takes a style with the nonce");

  await open(cdp, `${base}/lab/scripts/start`);
  await show("all");
  assertOrder(await takeRun(7, "the scripts of a navigation"), inOrder);
  assert.ok(await isStyled(), "a navigation takes a style with the nonce");
  await show("later");
  assert.deepEqual(await takeRun(1, "the script of a later page"), ["later"]);
  await show("all", () => cdp.eval("history.back()"));
  assertOrder(await takeRun(6, "the scripts of a page gone back to"), inOrder.slice(1));

  await show("extra", () => click(cdp, "#add-extra"));
  await cdp.eval(`document.querySelector("h1").textContent = ""`);
  await show("extra", () => click(cdp, "#add-extra"));
  assert.deepEqual(await takeRun(1, "the script of a fragment"), ["extra"]);

  const hasArrived = (name) =>
    cdp.waitFor(
      `performance.getEntriesByType("resource").some((file) => file.name.includes("name=${name}&"))`,
      `the file ${name}`,
    );
  await show("left");
  await show("start");
  await hasArrived("left");
  await show("island");
  assert.deepEqual(await takeRun(1, "an island's script"), ["island"], "a left page's file must not run");
  await cdp.waitFor(`document.querySelector("[data-frosh-hydrated='1']") !== null`, "hydration", 15000);
  await show("start");
  await hasArrived("island+left");
  await cdp.eval("new Promise((resolve) => setTimeout(resolve, 20))");
  assert.deepEqual(await cdp.eval("window.ran"), [], "nor may a left island's, and the first not again");

  await show("map");
  await show("new-map", () => click(cdp, "#add-new-map"));
  await hasArrived("old+map");
  await cdp.eval("new Promise((resolve) => setTimeout(resolve, 20))");
  assert.deepEqual(await cdp.eval("window.ran.splice(0)"), ["new map"], "a replaced file must not run");

  const kept = cdp.errors.filter((error) => !error.includes("Content Security Policy"));
  cdp.errors.splice(0, cdp.errors.length, ...kept);
}

// Which islands a page has loaded code for.
const loadedParts = (cdp) =>
  cdp.eval(`performance.getEntriesByType("resource")
    .map((entry) => entry.name.match(/_frosh\\/islands\\/(\\w+)\\./)?.[1]).filter(Boolean).sort()`);

export async function checkIslandParts(cdp, base) {
  await open(cdp, `${base}/lab/fuses`);
  assert.deepEqual(await loadedParts(cdp), ["Fuse", "Shortcuts"], "a page loads the code of its own islands, once");

  await cdp.send("Network.enable");
  await cdp.send("Network.setBlockedURLs", { urls: ["*islands/Fuse.*"] });
  await cdp.send("Page.navigate", { url: `${base}/lab/fuses` });
  const states = (name) => cdp.eval(`${all(`[data-frosh-island=${name}]`)}.map((e) => e.dataset.froshHydrated)`);
  await cdp.waitFor(
    `document.querySelector("[data-frosh-island=Shortcuts]")?.dataset.froshHydrated === "1" &&
     document.querySelectorAll("[data-frosh-hydrated=failed]").length === 4`,
    "a page with an island whose code does not load",
  );
  assert.deepEqual(await states("Fuse"), Array(4).fill("failed"));
  assert.equal(await textOf(cdp, "[data-frosh-key=task] .press"), "0 presses", "it keeps its server HTML");
  await click(cdp, "[data-frosh-island=SignalTrigger] button");
  await waitForText(cdp, "[data-frosh-island=SignalTrigger] button", "Bump (2)", "an island beside one without code");
  const reported = cdp.errors.splice(0).filter((error) => error.includes("frosh:"));
  assert.equal(reported.length, 4, reported.join("\n"));
  assert.match(reported[0], /the code of island `Fuse` \(\d+\) failed to load: TypeError/);
  await cdp.send("Network.setBlockedURLs", { urls: [] });
  await cdp.send("Network.disable");
}
