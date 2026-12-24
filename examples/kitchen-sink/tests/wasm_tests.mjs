import assert from "node:assert/strict";

// Does what wasm-bindgen's test runner does for a browser, but over the
// connection that is open already. The runner needs a WebDriver installed.
export async function checkWasmTests(cdp, baseUrl, crates) {
  for (const name of crates) {
    await cdp.send("Page.navigate", { url: `${baseUrl}/async-page` });
    await cdp.waitFor(
      `location.pathname === "/async-page" && document.readyState === "complete"`,
      "page for WASM tests",
    );
    const { passed, count, report } = await cdp.eval(`(async () => {
      document.body.innerHTML = "<pre id=output></pre>";
      const output = document.body.firstChild;
      window.__wbg_test_invoke = (run) => run();
      const module = await import("/wasm-tests/${name}/tests.js");
      // A plain #[test] runs while the module loads, and cannot say why it fails.
      const wasm = await module.default();
      const tests = Object.keys(wasm).filter((key) => key.startsWith("__wbgt_"));
      const passed = await new module.WasmBindgenTestContext(false).run(tests.map((key) => wasm[key]));
      return { passed, count: tests.length, report: output.textContent };
    })()`);
    assert.ok(count > 0, `${name} has no WASM tests`);
    assert.ok(passed, `WASM tests of ${name} failed:\n${report}`);
  }
  const errors = cdp.errors.splice(0);
  const isExpected = (error) => /island `(Broken|Unknown)`|: Hydration failed:|`Outer` has started again/.test(error);
  const unexpected = errors.filter((error) => !isExpected(error));
  assert.deepEqual(unexpected, [], "WASM tests must only report the islands they break");
}
