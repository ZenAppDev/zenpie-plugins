import { offscreen } from "./scripts.js";

const sessions = new Map();
export function clearRecordings() {
  sessions.clear();
}
const text = (s) => ({ content: [{ type: "text", text: s }], isError: false });
const sizeLimit = 12 * 1024 * 1024;

function expire() {
  for (const [k, v] of sessions) if (Date.now() - v.updated > 30 * 60 * 1000) sessions.delete(k);
}
setInterval(expire, 60000);

export function recording(session) {
  expire();
  return sessions.has(session) && !sessions.get(session).full;
}

export async function record(session, args) {
  expire();
  if (args.action === "record_start") {
    if (sessions.has(session)) throw new Error("正在录制。请先调用 record_stop 导出上一段录像。");
    if (sessions.size >= 4) throw new Error("同时最多录制 4 个会话。");
    sessions.set(session, { shots: [], size: 0, full: false, updated: Date.now() });
    return text("正在录制，每次页面操作后保留一帧。调用 record_stop 导出 MP4 或 GIF。");
  }
  const rec = sessions.get(session);
  if (!rec) throw new Error("未开始录制，请先调用 record_start。");
  if (!rec.shots.length) throw new Error("还没有录到画面，请先执行改变页面的操作。");
  const format = args.format || "mp4";
  const { data } = await offscreen({ type: "encode", shots: rec.shots, format });
  sessions.delete(session);
  return { ...text("录像已生成。"), download: { data, format, frames: rec.shots.length, full: rec.full } };
}

async function resized(data, width, label) {
  const bytes = Uint8Array.fromBase64
    ? Uint8Array.fromBase64(data)
    : Uint8Array.from(atob(data), (c) => c.charCodeAt(0));
  const bitmap = await createImageBitmap(new Blob([bytes], { type: "image/jpeg" }));
  const factor = Math.min(1, width / bitmap.width, 1200 / bitmap.height);
  const w = Math.max(2, Math.round(bitmap.width * factor)) & ~1;
  const h = Math.max(2, Math.round(bitmap.height * factor)) & ~1;
  const canvas = new OffscreenCanvas(w, h + (label ? 30 : 0));
  const ctx = canvas.getContext("2d");
  ctx.drawImage(bitmap, 0, 0, canvas.width, h);
  bitmap.close();
  if (label) {
    // 只标动作名，不把输入的文字、脚本、文件名或 URL 附在画面下。
    ctx.fillStyle = "#18202a";
    ctx.fillRect(0, h, w, 30);
    ctx.fillStyle = "#edf5fc";
    ctx.font = "14px monospace";
    ctx.fillText(label, 12, h + 20);
  }
  const blob = await canvas.convertToBlob({ type: "image/jpeg", quality: 0.8 });
  return base64(new Uint8Array(await blob.arrayBuffer()));
}

function base64(bytes) {
  if (bytes.toBase64) return bytes.toBase64();
  let result = "";
  for (let i = 0; i < bytes.length; i += 24576)
    result += btoa(String.fromCharCode(...bytes.subarray(i, i + 24576)));
  return result;
}

export async function thumbnail(data) {
  return { type: "image", mimeType: "image/jpeg", data: await resized(data, 960) };
}

export async function remember(session, action, data) {
  const rec = sessions.get(session);
  if (!rec || rec.full) return;
  const image = await resized(data, 800, rec.shots.length + 1 + "   " + action);
  rec.size += image.length;
  rec.updated = Date.now();
  if (rec.size > sizeLimit || rec.shots.length >= 300) rec.full = true;
  else rec.shots.push(image);
}
