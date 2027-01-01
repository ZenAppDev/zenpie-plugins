import { box, element, reveal } from "./elements.js";
import { fault, sleep } from "./debugger.js";

export const viewport = (args) =>
  ["width", "height", "mobile", "scale"].some((key) => args[key] !== undefined);
function checkSize(width, height, scale) {
  if (Math.ceil(width * scale) * Math.ceil(height * scale) > 40000000)
    throw fault("BAD_ARGS", "截图超过 4000 万像素，请降低倍率或使用局部截图。");
}

async function region(page, args) {
  const target = args.ref ? element(page, args.ref) : null;
  if (target) await reveal(page, target);
  const metrics = await page.command("Page.getLayoutMetrics");
  const view = metrics.cssVisualViewport;
  let clip;
  if (target) {
    const rect = await box(page, target);
    clip = { ...rect, x: rect.x + view.pageX, y: rect.y + view.pageY, scale: 1 };
  } else if (args.fullPage) {
    clip = { ...metrics.cssContentSize, scale: 1 };
  }
  const width = clip?.width ?? view.clientWidth;
  const height = clip?.height ?? view.clientHeight;
  const { result } = await page.command("Runtime.evaluate", {
    expression: "devicePixelRatio",
    returnByValue: true,
  });
  checkSize(width, height, result.value || 1);
  return clip;
}

export async function capture(page, args) {
  const override = viewport(args);
  const format = args.png ? "png" : "jpeg";
  let casting = false,
    resized = false;
  try {
    // 让后台标签也能合成新帧，避免切换用户正在查看的标签。
    await page.command("Page.startScreencast", { format: "jpeg", maxWidth: 64, maxHeight: 64 });
    casting = true;
    if (override) {
      const { cssVisualViewport: view } = await page.command("Page.getLayoutMetrics");
      const width = args.width ?? Math.ceil(view.clientWidth);
      const height = args.height ?? Math.ceil(view.clientHeight);
      const deviceScaleFactor = args.scale ?? 1;
      checkSize(width, height, deviceScaleFactor);
      await page.command("Emulation.setDeviceMetricsOverride", {
        mobile: args.mobile ?? false,
        width,
        height,
        deviceScaleFactor,
      });
      resized = true;
      await sleep(80);
    }
    const clip = await region(page, args);
    const options = { format, fromSurface: true, captureBeyondViewport: !!clip };
    if (clip) options.clip = clip;
    if (!args.png) options.quality = 82;
    const { data } = await page.command("Page.captureScreenshot", options);
    if (data.length > 6 * 1024 * 1024 - 1024)
      throw fault("IMAGE_TOO_LARGE", "截图超过传输限制，请改用 JPEG 或指定 ref 截图。");
    return { type: "image", data, mimeType: "image/" + format };
  } finally {
    if (resized) await page.command("Emulation.clearDeviceMetricsOverride").catch(() => {});
    if (casting) await page.command("Page.stopScreencast").catch(() => {});
  }
}
