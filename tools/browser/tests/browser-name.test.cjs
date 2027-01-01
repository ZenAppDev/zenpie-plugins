const { test } = require("node:test");
const assert = require("node:assert/strict");

test("通过品牌识别 Edge，兼容缺少品牌信息的扩展环境", async () => {
  const { browserName } = await import("../assets/extension/browser-name.js");
  const userAgent = "Mozilla/5.0 Chrome/159.0.0.0 Safari/537.36";
  const brands = [{ brand: "Chromium" }, { brand: "Not_A Brand" }];
  const hints = (brand) => ({ userAgent, userAgentData: { brands: [...brands, { brand }] } });
  assert.equal(browserName(hints("Microsoft Edge")), "Edge");
  assert.equal(browserName({ userAgent: userAgent + " Edg/159.0.0.0" }), "Edge");
  assert.equal(browserName(hints("Google Chrome")), "Chrome");
  assert.equal(browserName({ userAgent }), "Chrome");
  assert.equal(browserName({ userAgent, brave: {} }), "Brave");
});
