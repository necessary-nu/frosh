import assert from "node:assert/strict";

const buttonIn = (selector) => `document.querySelector(${JSON.stringify(`${selector} button`)})`;

async function clickThrough(cdp, selector, texts) {
  for (const [index, text] of texts.entries()) {
    if (index > 0) await cdp.eval(`${buttonIn(selector)}.click()`);
    await cdp.waitFor(`${buttonIn(selector)}?.textContent.trim() === ${JSON.stringify(text)}`, `${selector}: ${text}`);
  }
}

export async function checkIslandsBesideRoutes(cdp, base) {
  for (const [url, island, texts] of [
    ["/blog/beside", "LikeButton", ["0 likes", "1 like", "2 likes"]],
    ["/about", "Newsletter", ["Subscribe", "Welcome!"]],
  ]) {
    const response = await fetch(base + url);
    assert.ok((await response.text()).includes(texts[0]), `${url} must render its island on the server`);
    await cdp.send("Page.navigate", { url: base + url });
    const selector = `[data-frosh-island="${island}"]`;
    await cdp.waitFor(`document.querySelector('${selector}[data-frosh-hydrated="1"]') !== null`, `hydration of ${island}`, 15000);
    await clickThrough(cdp, selector, texts);
  }
  await clickThrough(cdp, '[data-frosh-js-island="marketing_islands/Ticker"]', ["FROSH: 0", "FROSH: 1"]);
}

export async function checkUnusualIslandName(cdp, base) {
  await cdp.send("Page.navigate", { url: `${base}/about` });
  await cdp.waitFor(
    `document.querySelector('[data-frosh-js-island="marketing_islands/chunk C#"]')?.textContent === "Hello, C#"`,
    "a JS island whose name is no URL",
  );
}
