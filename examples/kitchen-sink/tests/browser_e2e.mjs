import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import fs from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";

import * as colocatedChecks from "./colocated_e2e.mjs";
import * as labChecks from "./lab_e2e.mjs";
import { checkNavigation } from "./navigation.mjs";
import { checkWasmTests } from "./wasm_tests.mjs";

const [BASE_URL, BASE_PATH_URL, DEBUG_URL, ...WASM_TESTED] = process.argv.slice(2);
assert.ok(
  BASE_PATH_URL,
  DEBUG_URL,
  "usage: node browser_e2e.mjs <url> <url with a base path> [<crate with WASM tests> ...]",
);

const CHROME_BIN =
  process.env.CHROME_BIN ||
  "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";

function launchChrome(userDataDir) {
  return new Promise((resolve, reject) => {
    const proc = spawn(
      CHROME_BIN,
      [
        "--headless=new",
        "--disable-gpu",
        "--no-sandbox",
        "--disable-dev-shm-usage",
        "--remote-debugging-port=0",
        `--user-data-dir=${userDataDir}`,
        "about:blank",
      ],
      { stdio: ["ignore", "pipe", "pipe"] },
    );

    let stderr = "";
    const timer = setTimeout(() => {
      proc.kill("SIGKILL");
      reject(new Error(`Timed out starting Chrome. stderr:\n${stderr}`));
    }, 15000);

    proc.stderr.on("data", (chunk) => {
      stderr += chunk.toString();
      const match = stderr.match(/DevTools listening on (ws:\/\/127\.0\.0\.1:(\d+)\/[^\s]+)/);
      if (match) {
        clearTimeout(timer);
        resolve({ proc, port: Number(match[2]) });
      }
    });

    proc.on("exit", (code) => {
      clearTimeout(timer);
      reject(new Error(`Chrome exited early (${code}). stderr:\n${stderr}`));
    });
  });
}

class CdpClient {
  constructor(ws) {
    this.ws = ws;
    this.seq = 0;
    this.pending = new Map();
    this.listeners = new Map();
    this.errors = [];
    ws.addEventListener("message", (ev) => {
      const msg = JSON.parse(String(ev.data));
      if (msg.id && this.pending.has(msg.id)) {
        const { resolve, reject } = this.pending.get(msg.id);
        this.pending.delete(msg.id);
        if (msg.error) reject(new Error(msg.error.message || JSON.stringify(msg.error)));
        else resolve(msg.result);
      } else if (msg.method && this.listeners.has(msg.method)) {
        for (const fn of this.listeners.get(msg.method)) fn(msg.params);
      }
    });
  }

  on(method, fn) {
    if (!this.listeners.has(method)) this.listeners.set(method, []);
    this.listeners.get(method).push(fn);
  }

  send(method, params = {}) {
    const id = ++this.seq;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.ws.send(JSON.stringify({ id, method, params }));
    });
  }

  async eval(expression) {
    const res = await this.send("Runtime.evaluate", {
      expression,
      awaitPromise: true,
      returnByValue: true,
    });
    if (res.exceptionDetails) {
      throw new Error(
        `Browser eval exception: ${res.exceptionDetails.exception?.description || res.exceptionDetails.text}`,
      );
    }
    return res.result?.value;
  }

  async waitFor(expression, label, timeoutMs = 4000) {
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
      const value = await this.eval(expression);
      if (value) return value;
      await new Promise((r) => setTimeout(r, 50));
    }
    const diag = await this.eval(
      `({ title: document.title, hydrated: document.querySelectorAll('[data-frosh-hydrated="1"]').length, heroHtml: document.querySelector('[data-frosh-key="hero-counter"]')?.outerHTML })`,
    );
    throw new Error(
      `Timed out waiting for ${label}. Diagnostics: ${JSON.stringify(diag)}\nBrowser errors:\n${this.errors.join("\n")}`,
    );
  }
}

async function connectPage(port) {
  const targets = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json();
  const page = targets.find((t) => t.type === "page");
  assert.ok(page && page.webSocketDebuggerUrl, "missing Chrome page target");
  const ws = new WebSocket(page.webSocketDebuggerUrl);
  await new Promise((resolve, reject) => {
    ws.addEventListener("open", resolve, { once: true });
    ws.addEventListener("error", reject, { once: true });
  });
  return new CdpClient(ws);
}

// Runs the app as `frosh dev` does: with a file for the page version, which
// changes with every edit.
class DevApp {
  static async create(dir) {
    const app = new DevApp();
    app.versionFile = path.join(dir, "page-version");
    const probe = net.createServer();
    await new Promise((resolve) => probe.listen(0, "127.0.0.1", resolve));
    app.port = probe.address().port;
    await new Promise((resolve) => probe.close(resolve));
    return app;
  }

  setVersion(version) {
    fs.writeFileSync(`${this.versionFile}.new`, version);
    fs.renameSync(`${this.versionFile}.new`, this.versionFile);
  }

  start(version) {
    this.setVersion(version);
    this.proc = spawn(process.env.DEV_APP_BIN, ["--exact", "serve_dev_app"], {
      env: {
        ...process.env,
        DEV_APP_PORT: String(this.port),
        FROSH_DEV_PAGE_VERSION_FILE: this.versionFile,
      },
      stdio: "ignore",
    });
  }

  stop() {
    if (!this.proc || this.proc.exitCode !== null) return undefined;
    const exited = new Promise((resolve) => this.proc.once("exit", resolve));
    this.proc.kill("SIGKILL");
    return exited;
  }
}

const userDataDir = fs.mkdtempSync(path.join(os.tmpdir(), "frosh-chrome-"));
const { proc, port } = await launchChrome(userDataDir);
const devApp = await DevApp.create(userDataDir);

try {
  const cdp = await connectPage(port);
  const errors = cdp.errors;

  await cdp.send("Page.enable");
  // A display that goes to sleep hides every page, and a hidden page neither
  // reloads nor animates.
  await cdp.send("Emulation.setFocusEmulationEnabled", { enabled: true });
  await cdp.send("Runtime.enable");
  await cdp.send("Log.enable");

  cdp.on("Runtime.exceptionThrown", (ev) => {
    const { exception, text } = ev.exceptionDetails ?? {};
    errors.push(`RuntimeException: ${exception?.description || exception?.value || text}`);
  });
  cdp.on("Runtime.consoleAPICalled", (ev) => {
    if (ev.type === "error" || ev.type === "warning") {
      errors.push(`Console(${ev.type}): ${(ev.args || []).map((a) => a.value ?? a.description).join(" ")}`);
    }
  });
  cdp.on("Log.entryAdded", (ev) => {
    if (ev.entry?.level === "error") {
      errors.push(`LogError: ${ev.entry.text}`);
    }
  });

  await checkWasmTests(cdp, BASE_URL, WASM_TESTED);

  await cdp.send("Page.navigate", { url: `${BASE_URL}/` });

  // Wait for WASM boot + all initial islands (including slot-nested Counter) to hydrate
  await cdp.waitFor(
    `document.querySelectorAll('[data-frosh-hydrated="1"]').length >= 6 && typeof window.__froshHydrateRoot === 'function'`,
    "initial WASM island hydration",
    15000,
  );

  // 1. Hero Counter live click hydration
  assert.equal(
    await cdp.eval(`document.querySelector('[data-frosh-key="hero-counter"] button').textContent.trim()`),
    "Count: 3",
  );
  await cdp.eval(`document.querySelector('[data-frosh-key="hero-counter"] button').click()`);
  await cdp.waitFor(
    `document.querySelector('[data-frosh-key="hero-counter"] button').textContent.trim() === "Count: 4"`,
    "hero counter increment 3 -> 4",
  );
  await cdp.eval(`document.querySelector('[data-frosh-key="hero-counter"] button').click()`);
  await cdp.waitFor(
    `document.querySelector('[data-frosh-key="hero-counter"] button').textContent.trim() === "Count: 5"`,
    "hero counter increment 4 -> 5",
  );

  // 2. Cross-island IslandSignal reactive sync
  assert.equal(
    await cdp.eval(`document.querySelector('.signal-display span').textContent.trim()`),
    "Shared: 10",
  );
  await cdp.eval(`document.querySelector('[data-frosh-island="SignalTrigger"] button').click()`);
  await cdp.waitFor(
    `document.querySelector('.signal-display span').textContent.trim() === "Shared: 11"`,
    "cross-island IslandSignal update 10 -> 11",
  );
  assert.equal(
    await cdp.eval(`document.querySelector('[data-frosh-island="SignalTrigger"] button').textContent.trim()`),
    "Bump (11)",
  );

  // 3. Slot revival preserves server children AND hydrates nested island
  const slotOk = await cdp.eval(`(() => {
    const shell = document.querySelector('[data-frosh-island="SlotShell"]');
    const btn = shell?.querySelector('[data-frosh-island="Counter"] button');
    return Boolean(shell && shell.textContent.includes('Server slot body') && btn && btn.textContent.trim() === 'Count: 11');
  })()`);
  assert.equal(slotOk, true, "SlotShell should preserve server prose and nested Counter");
  await cdp.eval(`document.querySelector('[data-frosh-island="SlotShell"] [data-frosh-island="Counter"] button').click()`);
  await cdp.waitFor(
    `document.querySelector('[data-frosh-island="SlotShell"] [data-frosh-island="Counter"] button').textContent.trim() === "Count: 12"`,
    "nested slot Counter increment 11 -> 12",
  );

  // 4. Custom wrapper="tbody" stays inside <table> without foster-parenting
  assert.equal(
    await cdp.eval(`document.querySelector('table > tbody[data-frosh-island="TableRows"] td').textContent.trim()`),
    "row-alpha",
  );

  // 4b. Text that looks like markup stays text, and <Head> finds its place without a <head>
  assert.deepEqual(
    await cdp.eval(`(async () => {
      const frame = document.createElement('iframe');
      frame.src = '/quoted-markup';
      await new Promise((loaded) => { frame.onload = loaded; document.body.append(frame); });
      const page = frame.contentDocument;
      const link = page.querySelector('header a');
      const seen = {
        images: page.images.length,
        title: link.title,
        current: link.getAttribute('aria-current'),
        head: page.head.innerHTML,
        mode: page.compatMode,
      };
      frame.remove();
      return seen;
    })()`),
    {
      images: 0,
      title: "a > b <img src=/none>",
      current: "page",
      head: "<title>Quoted</title>",
      mode: "CSS1Compat",
    },
  );

  // 5. f-client-nav + f-partial live swap without full page reload + partial island hydration
  await cdp.eval(`window.__froshNoReload = true`);
  await cdp.eval(`document.querySelector('#load-partial').click()`);
  await cdp.waitFor(
    `document.querySelector('[data-frosh-key="inside-partial"][data-frosh-hydrated="1"] button') !== null`,
    "partial swap and hydration of inside-partial Counter",
  );
  assert.equal(await cdp.eval(`window.__froshNoReload`), true, "partial nav must not reload page");
  assert.equal(await cdp.eval(`document.title`), "Partials View");
  assert.equal(
    await cdp.eval(`document.querySelector('#feed-box').textContent.includes('Initial feed item')`),
    true,
    "append mode must keep initial feed item",
  );
  assert.equal(
    await cdp.eval(`document.querySelector('[data-frosh-key="hero-counter"] button').textContent.trim()`),
    "Count: 5",
    "outside island state must survive partial swap",
  );
  await cdp.eval(`document.querySelector('[data-frosh-key="inside-partial"] button').click()`);
  await cdp.waitFor(
    `document.querySelector('[data-frosh-key="inside-partial"] button').textContent.trim() === "Count: 3"`,
    "swapped partial Counter increment 2 -> 3",
  );

  const buttonText = (selector) =>
    cdp.eval(`document.querySelector(${JSON.stringify(selector)})?.textContent.trim() ?? null`);
  const click = (selector) => cdp.eval(`document.querySelector(${JSON.stringify(selector)}).click()`);
  const waitForText = (selector, text, label) =>
    cdp.waitFor(
      `document.querySelector(${JSON.stringify(selector)})?.textContent.trim() === ${JSON.stringify(text)}`,
      label,
    );

  // 6. Client navigation to a streamed page swaps in its resolved boundary
  await click("#load-stream");
  await cdp.waitFor(
    `document.querySelector('#feed-box [data-frosh-key="late-counter"][data-frosh-hydrated="1"]') !== null`,
    "partial swap of a streamed page",
    6000,
  );
  assert.equal(await cdp.eval(`document.querySelector('#late-fallback')`), null);
  await click('#feed-box [data-frosh-key="late-counter"] button');
  await waitForText('#feed-box [data-frosh-key="late-counter"] button', "Count: 43", "streamed partial island");

  // 7. A streamed page's shell islands work while its boundary is pending
  await cdp.send("Page.navigate", { url: `${BASE_URL}/stream-islands` });
  const shellCounter = '[data-frosh-key="shell-counter"] button';
  await cdp.waitFor(
    `document.querySelector('[data-frosh-key="shell-counter"][data-frosh-hydrated="1"]') !== null`,
    "streamed shell hydration",
  );
  assert.deepEqual(
    await cdp.eval(`performance.getEntriesByType("resource")
      .filter((e) => /\\/_frosh\\/client(_bg)?\\.[0-9a-f]{16}\\.(js|wasm)$/.test(e.name))
      .map((e) => e.transferSize)`),
    [0, 0],
    "a second page must take hashed client assets from the cache without a request",
  );
  await click(shellCounter);
  await waitForText(shellCounter, "Count: 8", "streamed shell island increment");
  await click('[data-frosh-island="SignalTrigger"] button');
  await waitForText('[data-frosh-island="SignalTrigger"] button', "Bump (2)", "shell signal increment");
  assert.equal(
    await cdp.eval(`document.querySelector('#late') === null && document.querySelector('#late-fallback') !== null`),
    true,
    "the shell must hydrate before the boundary resolves",
  );

  // 8. The boundary's islands hydrate with their own props and the live signal
  await cdp.waitFor(
    `document.querySelectorAll('#late [data-frosh-hydrated="1"]').length === 4`,
    "streamed boundary hydration",
  );
  assert.equal(await buttonText('[data-frosh-key="late-counter"] button'), "Count: 42");
  await click('[data-frosh-key="late-counter"] button');
  await waitForText('[data-frosh-key="late-counter"] button', "Count: 43", "boundary island increment");
  await click('#late [data-frosh-island="SlotShell"] [data-frosh-island="Counter"] button');
  await waitForText(
    '#late [data-frosh-island="SlotShell"] [data-frosh-island="Counter"] button',
    "Count: 71",
    "boundary slot island increment",
  );
  assert.equal(await buttonText(shellCounter), "Count: 8", "shell island must keep its state");
  await waitForText('#late [data-frosh-island="SignalTrigger"] button', "Bump (2)", "live signal in a late island");
  await waitForText("#late [data-frosh-js-island] button", "JS: 2", "live signal in a late JS island");
  await click('#late [data-frosh-island="SignalTrigger"] button');
  await waitForText('[data-frosh-island="SignalTrigger"] button', "Bump (3)", "late island updates the shell's");

  // 9. A swap keeps keyed islands, those in their slots too, and replaces the rest
  await cdp.send("Page.navigate", { url: `${BASE_URL}/swap?page=1` });
  await cdp.waitFor(
    `document.querySelectorAll('[data-frosh-hydrated="1"]').length === 6 && window.__liveProbes === 1`,
    "swap page hydration",
  );
  const kept = '[data-frosh-key="kept"] button';
  const keptNested = '[data-frosh-key="kept-shell"] [data-frosh-island="Counter"] button';
  await click(kept);
  await click(keptNested);
  await waitForText(kept, "Count: 6", "kept island increment");
  await waitForText(keptNested, "Count: 12", "kept slot island increment");
  await click("#swap-2");
  await waitForText("#swap-page", "page 2", "swap to page 2");
  await click(kept);
  await click(keptNested);
  await waitForText(kept, "Count: 7", "kept island after the swap");
  await waitForText(keptNested, "Count: 13", "kept slot island after the swap");
  assert.equal(await buttonText('[data-frosh-key="panel"] button'), "Bump (20)", "a key belongs to a component");
  assert.equal(await cdp.eval(`document.querySelector('[data-frosh-key="kept-probe"]').textContent`), "probe 1");
  assert.equal(await cdp.eval(`window.__liveProbes`), 1);
  await click('[data-frosh-island="RecordId"] button');
  await waitForText('[data-frosh-island="RecordId"] button', "Record 9007199254740993", "an id beyond 2^53");

  // 10. A navigation replaces the page's head elements and restores the shell's title
  const headOf = () =>
    cdp.eval(`({
      title: document.title,
      sheets: document.querySelectorAll('link[rel="stylesheet"]').length,
      refresh: [...document.querySelectorAll('meta[http-equiv="refresh"]')].map((meta) => meta.content),
    })`);
  assert.deepEqual(await headOf(), { title: "Swap 2", sheets: 1, refresh: ["2000"] });
  await click("#swap-3");
  await waitForText("#swap-page", "page 3", "swap to an untitled page");
  assert.equal((await headOf()).title, "Frosh Default");

  // 11. Islands swapped in before the WASM module loads hydrate with their own state
  let heldRequests = [];
  const resume = (requestId) => cdp.send("Fetch.continueRequest", { requestId });
  cdp.on("Fetch.requestPaused", ({ requestId }) => {
    if (heldRequests) heldRequests.push(requestId);
    else void resume(requestId);
  });
  await cdp.send("Fetch.enable", { patterns: [{ urlPattern: "*_bg*.wasm*" }] });
  await cdp.send("Page.navigate", { url: `${BASE_URL}/swap?page=1` });
  await cdp.waitFor(`location.search === "?page=1" && window.__froshWasm !== undefined`, "a boot waiting for WASM");
  await click("#swap-2");
  await waitForText("#swap-page", "page 2", "swap before WASM");
  assert.equal(await cdp.eval(`document.querySelector('[data-frosh-hydrated]')`), null);
  const released = heldRequests;
  heldRequests = null;
  await Promise.all(released.map(resume));
  await cdp.waitFor(
    `document.querySelectorAll('[data-frosh-hydrated="1"]').length === 6`,
    "hydration of the page swapped in before WASM",
    15000,
  );
  await click('[data-frosh-key="page-2"] button');
  await waitForText('[data-frosh-key="page-2"] button', "Count: 201", "an island swapped in before WASM");
  await click('[data-frosh-key="panel"] button');
  await waitForText('[data-frosh-key="panel"] button', "Bump (21)", "another component under the same id");
  await cdp.send("Fetch.disable");

  // 9. A signal that only a JS island uses arrives with its value
  await cdp.send("Page.navigate", { url: `${BASE_URL}/signals` });
  await waitForText("#js-only button", "JS: 42", "a signal without Rust islands");

  // 10. Client navigation replaces a value changed before WASM was loaded
  const expectTexts = async (texts, label) => {
    for (const [selector, text] of Object.entries(texts)) {
      await waitForText(selector, text, `${label} in ${selector}`);
    }
  };
  await click("#kept-js button");
  await waitForText("#kept-js button", "JS: 6", "JS signal increment");
  await click("#next-count");
  await cdp.waitFor(
    `document.querySelector('#new-unnamed [data-frosh-hydrated="1"]') !== null`,
    "islands reached from a page without WASM",
  );
  await click("#new-unnamed button");
  await expectTexts(
    {
      "#new-unnamed button": "Bump (11)",
      "#kept-js button": "JS: 10",
      "#new-js button": "JS: 10",
      "#new-named span": "Shared: 10",
    },
    "the first server value",
  );
  await click("#kept-js button");
  await expectTexts({ "#new-js button": "JS: 11", "#new-named span": "Shared: 11" }, "a JS write");

  // 11. Client navigation takes the server's signal values, in kept islands too
  await cdp.send("Page.navigate", { url: `${BASE_URL}/signals/0` });
  await cdp.waitFor(
    `document.querySelectorAll('[data-frosh-hydrated="1"], [data-frosh-js-hydrated="1"]').length === 6`,
    "signal page hydration",
  );
  assert.equal(await cdp.eval(`document.querySelector('#new-named strong')`), null);
  await cdp.eval(`window.__unnamedSignals = () => {
    const { signals } = JSON.parse(document.querySelector("#__FROSH_STATE__").textContent);
    return Object.keys(signals).filter((id) => id.startsWith("sig_") && __froshSignals.get(id) !== undefined);
  }`);
  await click("#new-unnamed button");
  await waitForText("#new-unnamed button", "Bump (1)", "an unnamed signal of the first page");
  assert.equal(await cdp.eval(`window.__unnamedSignals().length`), 2);
  await click("#kept-named button");
  await click("#kept-unnamed button");
  await expectTexts(
    {
      "#kept-named button": "Bump (1)",
      "#kept-unnamed button": "Bump (101)",
      "#kept-js button": "JS: 1",
      "#new-js button": "JS: 1",
      "#new-named span": "Shared: 1",
    },
    "a changed signal",
  );
  await click("#next-count");
  await cdp.waitFor(
    `document.querySelector('#new-js button')?.textContent.trim() === "JS: 10" && document.querySelector('#new-unnamed [data-frosh-hydrated="1"]') !== null`,
    "signal page navigation",
  );
  await click("#new-unnamed button");
  await waitForText("#new-unnamed button", "Bump (11)", "an unnamed signal of the new page");
  assert.equal(await cdp.eval(`window.__unnamedSignals().length`), 0, "the JS hub must not grow");
  await click("#kept-unnamed button");
  await expectTexts(
    {
      "#kept-named button": "Bump (10)",
      "#kept-unnamed button": "Bump (102)",
      "#kept-js button": "JS: 10",
      "#new-named span": "Shared: 10",
      "#new-named strong": "positive",
    },
    "the server's value",
  );
  await click("#kept-named button");
  await expectTexts(
    { "#kept-js button": "JS: 11", "#new-js button": "JS: 11", "#new-named span": "Shared: 11" },
    "a write after navigation",
  );

  // 18. Data that looks like a signal stays data, on every way between the hubs
  await cdp.send("Page.navigate", { url: `${BASE_URL}/comments` });
  const comment = '{"$frosh_signal":"ks_comment_count","initial":666}';
  const expectThread = (count, edited, label) =>
    expectTexts(
      {
        '[data-frosh-island="SignalTrigger"] button': `Bump (${count})`,
        '[data-frosh-island="CommentThread"] button': `${comment} ${comment} ${JSON.stringify(edited)}`,
        "[data-frosh-js-island] button": `[${comment},${comment}] ${count} ${edited}`,
      },
      label,
    );
  await cdp.waitFor(`document.querySelectorAll('[data-frosh-hydrated="1"]').length === 2`, "comment page");
  await expectThread(1, null, "a comment");
  await click('[data-frosh-island="CommentThread"] button');
  await expectThread(1, "Rust", "a comment sent from Rust to JS");
  await click('[data-frosh-island="SignalTrigger"] button');
  await click("[data-frosh-js-island] button");
  await expectThread(2, "JS", "a comment sent from JS to Rust");

  // 9. A boundary in an island's slot shows its content, whether it arrives
  // before or after the island hydrates
  await cdp.send("Page.navigate", { url: `${BASE_URL}/stream-slots` });
  const earlyCounter = '[data-frosh-island="SlotShell"] [data-frosh-key="early-counter"] button';
  await cdp.waitFor(
    `document.querySelector('[data-frosh-key="early-counter"][data-frosh-hydrated="1"]') !== null`,
    "island in a boundary in a shell island's slot",
  );
  assert.equal(await cdp.eval(`document.querySelector("#early-fallback")`), null);
  await click(earlyCounter);
  await waitForText(earlyCounter, "Count: 21", "island in a boundary in a slot increment");

  // 10. A slot built in the shell hydrates inside a boundary
  const shellSlotCounter = '[data-frosh-key="shell-slot-counter"] button';
  await cdp.waitFor(
    `document.querySelector('[data-frosh-key="shell-slot-counter"][data-frosh-hydrated="1"]') !== null`,
    "island in a shell slot used by a boundary",
  );
  await click(shellSlotCounter);
  await waitForText(shellSlotCounter, "Count: 91", "island in a shell slot increment");
  // The slot that held the first boundary, shown again outside an island
  const earlyAgain = "#early-again [data-frosh-hydrated] button";
  await waitForText(earlyAgain, "Count: 20", "a boundary shown again after it arrived");
  await click(earlyAgain);
  await waitForText(earlyAgain, "Count: 21", "island in a boundary shown again increment");
  const nestedCounter = '[data-frosh-key="nested-counter"] button';
  await cdp.waitFor(
    `document.querySelector('[data-frosh-key="nested-counter"][data-frosh-hydrated="1"]') !== null`,
    "island in a boundary inside a boundary",
  );
  assert.equal(await cdp.eval(`document.querySelector("#nested-fallback")`), null);
  await click(nestedCounter);
  await waitForText(nestedCounter, "Count: 61", "island in a nested boundary increment");

  // 11. Client navigation enabled by a boundary hydrates the next page's islands
  await cdp.send("Page.navigate", { url: `${BASE_URL}/stream-nav` });
  await cdp.waitFor(`typeof window.__froshLoadWasm === "function"`, "late client navigation");
  await click("#late-nav");
  await cdp.waitFor(
    `document.querySelector('[data-frosh-key="inside-partial"][data-frosh-hydrated="1"]') !== null`,
    "island hydration after late client navigation",
  );

  // 19. HTML from a user cannot stand in for the page's own state, slots and hooks
  await cdp.send("Page.navigate", { url: `${BASE_URL}/user-html` });
  await cdp.waitFor(
    `document.querySelectorAll('[data-frosh-hydrated="1"]').length === 2 && window.__liveProbes === 1`,
    "hydration beside user HTML",
  );
  await click('[data-frosh-key="own-1"] button');
  await waitForText('[data-frosh-key="own-1"] button', "Count: 11", "an island with its own props");
  await cdp.waitFor(
    `document.querySelector('[data-frosh-island="SlotShell"]').textContent.includes("own slot 1")`,
    "an island with its own slot",
  );
  await click("#user-html-2");
  await waitForText("#user-text", "page 2", "a swap past user HTML");
  await cdp.waitFor(
    `document.querySelector('[data-frosh-key="own-2"][data-frosh-hydrated="1"]') !== null &&
     document.querySelector('[data-frosh-key="own-probe-2"]').textContent.startsWith("probe")`,
    "hydration of the swapped page",
  );
  await click('[data-frosh-key="own-2"] button');
  await waitForText('[data-frosh-key="own-2"] button', "Count: 21", "a swapped island with its own props");
  await cdp.waitFor(
    `document.querySelector('[data-frosh-island="SlotShell"]').textContent.includes("own slot 2")`,
    "a swapped island with its own slot",
  );
  assert.equal(await cdp.eval(`document.querySelector(".forged")`), null);
  assert.equal(await cdp.eval(`document.title`), "Frosh Default");

  await checkNavigation(cdp, BASE_URL);

  for (const check of Object.values({ ...labChecks, ...colocatedChecks })) await check(cdp, BASE_URL);

  // 12. A shell island that cannot hydrate leaves the boundaries' islands alone
  assert.deepEqual(errors, [], `Browser reported errors:\n${errors.join("\n")}`);
  await cdp.send("Page.addScriptToEvaluateOnNewDocument", {
    source: `new MutationObserver((_, observer) => {
      const shell = document.querySelector('[data-frosh-island="SlotShell"]');
      if (!shell?.nextSibling) return;
      shell.querySelector("h3").remove();
      observer.disconnect();
    }).observe(document, { childList: true, subtree: true });`,
  });
  await cdp.send("Page.navigate", { url: `${BASE_URL}/stream-slots` });
  await cdp.waitFor(
    `document.querySelector('[data-frosh-key="shell-slot-counter"][data-frosh-hydrated="1"]') !== null`,
    "boundary hydration beside a broken shell island",
  );
  const [broken, island, ...others] = errors.splice(0);
  assert.match(broken, /^Console\(error\): Hydration failed: the HTML is not/);
  assert.match(island, /island `SlotShell` failed to hydrate: Hydration failed: the HTML is not/);
  assert.deepEqual(others, [], `Browser reported errors:\n${others.join("\n")}`);

  // 9. Media can seek ahead of what has loaded, which takes range requests. A seek
  // itself would also have to wait for the audio output of the machine.
  assert.equal(
    await cdp.eval(`new Promise((resolve) => {
      const audio = new Audio("/silence.wav");
      audio.onloadedmetadata = () => resolve(audio.seekable.end(0));
      audio.onerror = () => resolve(audio.error.message);
      setTimeout(() => resolve("the file never loaded"), 10000);
    })`),
    240,
    "Chrome must take the whole file for seekable",
  );
  assert.deepEqual(
    await cdp.eval(`fetch("/silence.wav", { headers: { Range: "bytes=17640044-17640047" } })
      .then(async (r) => [r.status, r.headers.get("content-range"), (await r.arrayBuffer()).byteLength])`),
    [206, "bytes 17640044-17640047/21168044", 4],
    "and the server sends the part it is asked for",
  );

  // 16. Client navigation swaps a <Partial> that lives in a layout
  await cdp.send("Page.navigate", { url: `${BASE_URL}/tabs/one` });
  await cdp.waitFor(
    `document.querySelector('#tab')?.textContent === "First tab" && document.readyState === "complete"`,
    "the first tab",
  );
  await cdp.eval(`window.__froshNoReload = document.querySelector('nav')`);
  const currentTabs = () =>
    cdp.eval(`[...document.querySelectorAll('nav [aria-current="page"]')].map((link) => link.id)`);
  assert.deepEqual(await currentTabs(), ["tab-one"], "the server must mark the full path");
  const inBody = `[...document.querySelectorAll("body > *")].map((el) => el.id || el.rel || el.localName)`;
  const left = (await cdp.eval(inBody)).filter((name) => /^(misplaced|icon|stylesheet|title|style)$/.test(name));
  assert.deepEqual(left, ["misplaced"], "only the element that the head cannot hold is out of it");
  for (const [tab, text, title, color] of [
    ["two", "Second tab", "Tabs", "rgb(0, 0, 0)"],
    ["one", "First tab", "Tab one", "rgb(1, 2, 3)"],
  ]) {
    await click(`#tab-${tab}`);
    await waitForText("#tab", text, `tab ${tab}`);
    assert.equal(await cdp.eval(`location.pathname`), `/tabs/${tab}`);
    assert.equal(await cdp.eval(`document.title`), title);
    const style = `getComputedStyle(document.querySelector("#tab")).color`;
    assert.equal(await cdp.eval(style), color, "the styles of the tab, and of no other");
    assert.deepEqual(await currentTabs(), [`tab-${tab}`]);
  }
  assert.equal(
    await cdp.eval(`window.__froshNoReload === document.querySelector('nav')`),
    true,
    "the layout around the region must stay in place",
  );
  assert.equal(
    await cdp.eval(`document.head.querySelectorAll('link[rel="stylesheet"]').length`),
    1,
    "a layout's <Head> must not add its stylesheet again",
  );

  // 17. A redirect to a path with non-ASCII letters arrives
  assert.equal(
    await cdp.eval(`fetch("/to-search").then(async (r) => decodeURI(r.url) + " " + (await r.text()))`),
    `${BASE_URL}/søk?q=blåbær blåbær`,
  );

  assert.deepEqual(errors, [], `Browser reported errors:\n${errors.join("\n")}`);

  // The error checks end here: the pages below name no icon, and Chrome logs the
  // missing favicon.ico.

  // 13. Scripts run under the policies of both an app and its mounted sub-app
  await cdp.send("Page.navigate", { url: `${BASE_URL}/admin/settings` });
  const adminCounter = '[data-frosh-key="admin-counter"]';
  await cdp.waitFor(
    `document.querySelector('${adminCounter}[data-frosh-hydrated="1"]') !== null`,
    "island hydration under two policies",
  );
  await click(`${adminCounter} button`);
  await waitForText(`${adminCounter} button`, "Count: 8", "island under two policies");

  // 14. A form with <CsrfInput> passes a required token, whatever its encoding
  for (const enctype of ["application/x-www-form-urlencoded", "multipart/form-data"]) {
    await cdp.send("Page.navigate", { url: `${BASE_URL}/admin/settings` });
    await cdp.waitFor(`document.forms.length === 1`, "form page");
    await cdp.eval(`document.forms[0].enctype = ${JSON.stringify(enctype)}`);
    await click('button[type="submit"]');
    await cdp.waitFor(`document.body?.textContent.startsWith("saved ")`, `${enctype} submission`);
    assert.match(await cdp.eval(`document.body.textContent`), /Frosh/, "the handler must get the form");
  }

  // 15. Every page gets a token of its own, and one from an earlier page still works
  const pageToken = () =>
    cdp.eval(`fetch("/admin/settings")
      .then((response) => response.text())
      .then((html) => new DOMParser().parseFromString(html, "text/html").forms[0]._frosh_csrf.value)`);
  const earlier = await pageToken();
  assert.notEqual(await pageToken(), earlier);
  const post = (token) =>
    cdp.eval(`fetch("/admin/settings", {
      method: "POST",
      headers: { "x-csrf-token": ${JSON.stringify(token)} },
      body: "from a script",
    }).then((response) => response.status)`);
  assert.equal(await post(earlier), 200);
  assert.equal(await post(earlier.replace(/^./, (c) => (c === "0" ? "1" : "0"))), 403);

  // 19. The islands of a debug build work, with all of them in one module
  const heroCounter = '[data-frosh-key="hero-counter"]';
  await cdp.send("Page.navigate", { url: DEBUG_URL });
  await cdp.waitFor(
    `document.querySelector('${heroCounter}[data-frosh-hydrated="1"]') !== null`,
    "island hydration in a debug build",
    15000,
  );
  await click(`${heroCounter} button`);
  await waitForText(`${heroCounter} button`, "Count: 4", "an island of a debug build");

  // 20. Below a base path, a page still finds its scripts, stylesheet and islands
  await cdp.send("Page.navigate", { url: BASE_PATH_URL });
  await cdp.waitFor(
    `document.querySelector('${heroCounter}[data-frosh-hydrated="1"]') !== null`,
    "island hydration below a base path",
    15000,
  );
  await click(`${heroCounter} button`);
  await waitForText(`${heroCounter} button`, "Count: 4", "island below a base path");
  assert.equal(await cdp.eval(`getComputedStyle(document.body).marginTop`), "32px");
  const { pathname: basePath, origin } = new URL(BASE_PATH_URL);
  assert.deepEqual(
    await cdp.eval(`performance.getEntriesByType("resource")
      .filter((entry) => /\\.(js|css|wasm)/.test(entry.name))
      .map((entry) => entry.name)
      .filter((url) => !url.startsWith("${origin}${basePath}/"))`),
    [],
    "scripts and styles must load from below the base path",
  );

  // 21. Under `frosh dev` a page reloads for an edited static file, and once a
  // restarted server answers
  const until = async (probe, label) => {
    const deadline = Date.now() + 20000;
    // An evaluation fails when the page goes away under it.
    while (!(await probe().catch(() => false))) {
      assert.ok(Date.now() < deadline, `${label}\nBrowser errors:\n${errors.join("\n")}`);
      await new Promise((resolve) => setTimeout(resolve, 50));
    }
  };
  const showsVersion = (version) => async () =>
    (await cdp.eval(`document.querySelector("script[data-version]")?.dataset.version`)) === version;
  const devUrl = `http://127.0.0.1:${devApp.port}`;
  devApp.start("1");
  await until(() => fetch(devUrl), "the dev app answers");
  await cdp.send("Page.navigate", { url: `${devUrl}/stream-islands` });
  await until(showsVersion("1"), "a streamed page has the live reload script");
  devApp.setVersion("2");
  await until(showsVersion("2"), "an edited static file reloads the page");
  await devApp.stop();
  devApp.start("3");
  await until(showsVersion("3"), "a restarted server reloads the page");
  console.log("ALL HEADLESS CHROME E2E CHECKS PASSED!");
  cdp.ws.close();
} finally {
  await devApp.stop();
  proc.kill("SIGKILL");
  try {
    fs.rmSync(userDataDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 });
  } catch {
    // Ignore transient Chrome profile flush races on shutdown.
  }
}
process.exit(0);
