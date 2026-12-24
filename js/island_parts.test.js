import test from "node:test";
import assert from "node:assert/strict";

import { installIslandParts } from "./island_parts.js";

const files = {
  Cart: ["islands/Cart.a1.wasm", "islands/shared-0.b2.wasm"],
  Tabs: ["islands/Tabs.c3.wasm", "islands/shared-0.b2.wasm"],
};

function openPage(answer) {
  const page = { requests: [], instantiated: [] };
  const main = { memory: "the memory of the main module" };
  page.env = {
    fetch: async (url) => {
      page.requests.push(String(url));
      return answer(String(url));
    },
    WebAssembly: {
      instantiate: async (code, imports) => {
        page.instantiated.push([new TextDecoder().decode(code), imports.__wasm_split === main]);
      },
    },
  };
  installIslandParts(page.env, () => main, "https://app.example/base/_frosh/client.d4.js", files);
  return page;
}

// [spec:frosh:req:islands.load-on-use/test]
test("an island loads its code and what it shares, each once", async () => {
  const page = openPage((url) => new Response(url.split("/").at(-1)));
  const load = page.env.__froshLoadIsland;
  assert.equal(load("InMain"), undefined, "an island in the main module has nothing to load");
  assert.equal(load("toString"), undefined);
  await Promise.all([load("Cart"), load("Cart"), load("Tabs")]);
  await load("Tabs");
  assert.deepEqual(page.requests, [
    "https://app.example/base/_frosh/islands/Cart.a1.wasm",
    "https://app.example/base/_frosh/islands/shared-0.b2.wasm",
    "https://app.example/base/_frosh/islands/Tabs.c3.wasm",
  ]);
  assert.deepEqual(page.instantiated.sort(), [
    ["Cart.a1.wasm", true],
    ["Tabs.c3.wasm", true],
    ["shared-0.b2.wasm", true],
  ]);
});

// [spec:frosh:req:islands.load-on-use/test]
test("only the islands whose code is missing fail to load, until it is there", async () => {
  let status = 404;
  const page = openPage((url) => new Response("code", { status: url.includes("Cart") ? status : 200 }));
  const load = page.env.__froshLoadIsland;
  await assert.rejects(load("Cart"), /Cart\.a1\.wasm answered with 404/);
  await load("Tabs");
  status = 200;
  await load("Cart");
  await load("Cart");
  const files = page.instantiated.length;
  assert.equal(files, 3, "each file that arrived was instantiated once");
});
