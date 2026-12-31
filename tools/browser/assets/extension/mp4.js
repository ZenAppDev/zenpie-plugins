// 用浏览器的 WebCodecs 编码 H.264，所有帧独立可寻址。时间轴每帧一秒，最后一帧三秒。
const zero = (n) => new Uint8Array(n);
const str = (s) => new TextEncoder().encode(s);
const u16 = (n) => new Uint8Array([n >> 8, n]);
const u32 = (n) => new Uint8Array([n >>> 24, n >>> 16, n >>> 8, n]);
function box(type, ...parts) {
  const body = new Blob(parts);
  return new Blob([u32(body.size + 8), str(type), body]);
}
const full = (type, ...parts) => box(type, u32(0), ...parts);
const matrix = [u32(65536), zero(12), u32(65536), zero(12), u32(1 << 30)];

function movie(width, height, avcc, chunks) {
  const n = chunks.length;
  const ftyp = box("ftyp", str("isom"), u32(512), str("isomiso2avc1mp41"));
  const duration = u32((n + 2) * 1000);
  const time = [zero(8), u32(1000), duration];
  const mvhd = full("mvhd", ...time, u32(65536), u16(256), zero(10), ...matrix, zero(24), u32(2));
  const tkhd = box(
    "tkhd",
    u32(7),
    zero(8),
    u32(1),
    zero(4),
    duration,
    zero(16),
    ...matrix,
    u32(width << 16),
    u32(height << 16)
  );
  const mdhd = full("mdhd", ...time, u16(0x55c4), zero(2));
  const hdlr = full("hdlr", zero(4), str("vide"), zero(12), str("ZenPie Browser\0"));
  const vmhd = box("vmhd", u32(1), zero(8));
  const dinf = box("dinf", full("dref", u32(1), box("url ", u32(1))));
  const avc1 = box(
    "avc1",
    zero(6),
    u16(1),
    zero(16),
    u16(width),
    u16(height),
    u32(72 << 16),
    u32(72 << 16),
    zero(4),
    u16(1),
    zero(32),
    u16(24),
    u16(0xffff),
    box("avcC", avcc)
  );
  const stsd = full("stsd", u32(1), avc1);
  const stts =
    n === 1
      ? full("stts", u32(1), u32(1), u32(3000))
      : full("stts", u32(2), u32(n - 1), u32(1000), u32(1), u32(3000));
  const stsc = full("stsc", u32(1), u32(1), u32(n), u32(1));
  const stsz = full("stsz", zero(4), u32(n), ...chunks.map((c) => u32(c.length)));
  const stco = full("stco", u32(1), u32(ftyp.size + 8));
  const stbl = box("stbl", stsd, stts, stsc, stsz, stco);
  const mdia = box("mdia", mdhd, hdlr, box("minf", vmhd, dinf, stbl));
  const moov = box("moov", mvhd, box("trak", tkhd, mdia));
  return new Blob([ftyp, box("mdat", ...chunks), moov], { type: "video/mp4" });
}

export async function mp4(frames, count) {
  const chunks = [];
  let width,
    height,
    config,
    failure,
    index = 0,
    bytes = 0;
  if (!globalThis.VideoEncoder) throw new Error("此浏览器不支持 H.264 编码，请改用 GIF。");
  const encoder = new VideoEncoder({
    output(chunk, meta) {
      bytes += chunk.byteLength;
      if (bytes > 16 * 1024 * 1024) {
        failure = new Error("录像超过 16 MiB，请缩短录制时长。");
        return;
      }
      config ??= meta?.decoderConfig?.description;
      const data = new Uint8Array(chunk.byteLength);
      chunk.copyTo(data);
      chunks.push(data);
    },
    error(e) {
      failure = e;
    },
  });
  try {
    for await (const canvas of frames) {
      if (index === 0) {
        ({ width, height } = canvas);
        encoder.configure({
          codec: "avc1.420028",
          avc: { format: "avc" },
          width,
          height,
          latencyMode: "realtime",
          bitrate: 2000000,
          framerate: 1,
        });
      }
      const frame = new VideoFrame(canvas, { timestamp: index++ * 1000000 });
      try {
        encoder.encode(frame, { keyFrame: true });
      } finally {
        frame.close();
      }
      if (encoder.encodeQueueSize > 4) await encoder.flush();
      if (failure) throw failure;
    }
    await encoder.flush();
    if (failure) throw failure;
    if (!config || chunks.length !== count) throw new Error("缺少视频帧。");
    return movie(width, height, config, chunks);
  } catch (e) {
    throw new Error("MP4 编码失败，可重试 record_stop 并指定 gif。" + e.message, { cause: e });
  } finally {
    if (encoder.state !== "closed") encoder.close();
  }
}
