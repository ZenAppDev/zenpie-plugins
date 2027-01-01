import { mp4 } from "./mp4.js";
import { gif } from "./gif.js";

// 按需解码，避免一次持有几百张未压缩的截图。尺寸跟随第一帧。
async function* frames(shots) {
  let canvas;
  for (const data of shots) {
    const bytes = Uint8Array.fromBase64
      ? Uint8Array.fromBase64(data)
      : Uint8Array.from(atob(data), (c) => c.charCodeAt(0));
    const bitmap = await createImageBitmap(new Blob([bytes], { type: "image/jpeg" }));
    canvas ??= new OffscreenCanvas(bitmap.width, bitmap.height);
    const ctx = canvas.getContext("2d", { willReadFrequently: true });
    // 在同一段录像中切换手机和桌面尺寸时，保持各帧的原始比例。
    const factor = Math.min(canvas.width / bitmap.width, canvas.height / bitmap.height);
    const w = bitmap.width * factor,
      h = bitmap.height * factor;
    ctx.fillStyle = "#18202a";
    ctx.fillRect(0, 0, canvas.width, canvas.height);
    ctx.drawImage(bitmap, (canvas.width - w) / 2, (canvas.height - h) / 2, w, h);
    bitmap.close();
    yield canvas;
  }
}

export async function encode({ shots, format }) {
  const stream = frames(shots);
  const blob = format === "gif" ? await gif(stream, shots.length) : await mp4(stream, shots.length);
  if (blob.size > 16 * 1024 * 1024) throw new Error("录像超过 16 MiB，请改用 MP4 或缩短录制时长。");
  const reader = new FileReader();
  return new Promise((resolve, reject) => {
    reader.onload = () => resolve({ data: reader.result.split(",")[1] });
    reader.onerror = () => reject(reader.error);
    reader.readAsDataURL(blob);
  });
}
