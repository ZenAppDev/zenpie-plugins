// 两个浏览器都包含 Chromium 品牌，且 Edge 的传统 UA 里也会出现 Chrome。
export function browserName({ userAgentData, userAgent, brave }) {
  const edge = userAgentData?.brands?.some(({ brand }) => brand === "Microsoft Edge");
  if (edge || /\bEdg\//.test(userAgent)) return "Edge";
  return brave ? "Brave" : "Chrome";
}
