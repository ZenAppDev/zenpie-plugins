import { send, sleep } from "./cdp.js";

const rand = (a, b) => a + Math.random() * (b - a);
function gauss(mean, sd) {
  let u = 0;
  let v = 0;
  while (!u) u = Math.random();
  while (!v) v = Math.random();
  return mean + sd * Math.sqrt(-2 * Math.log(u)) * Math.cos(2 * Math.PI * v);
}
const clamp = (x, a, b) => Math.min(b, Math.max(a, x));

function abortIfStopped(t) {
  if (t.stoppedByUser) {
    throw new Error("the user stopped ZenPie Browser in this tab (Cancel on Chrome's bar)");
  }
  if (t.dialog || !t.attached || (t.inputSignal && t.inputSignal.aborted)) {
    const e = new Error("input aborted");
    e.aborted = true;
    throw e;
  }
}

export async function pace(t) {
  if (t.dialog || t.stoppedByUser) return;
  const since = Date.now() - (t.lastInput || 0);
  const want = clamp(gauss(750, 250), 350, 1600);
  if (since < want) await sleep(want - since);
}

export function done(t) {
  t.lastInput = Date.now();
}

export function aim(x0, y0, x1, y1) {
  const w = x1 - x0;
  const h = y1 - y0;
  const fx = clamp(gauss(0.5, 0.12), 0.25, 0.75);
  const fy = clamp(gauss(0.5, 0.1), 0.3, 0.7);
  return { x: x0 + w * fx, y: y0 + h * fy };
}

const ease = (s) => (s < 0.5 ? 2 * s * s : 1 - Math.pow(-2 * s + 2, 2) / 2);

export async function move(t, x, y, opts = {}) {
  const buttons = opts.buttons || 0;
  const modifiers = opts.modifiers || 0;
  let from = t.mouse;
  if (!from) {
    const m = await send(t.tabId, "Page.getLayoutMetrics").catch(() => null);
    const vw = (m && (m.cssVisualViewport || m.layoutViewport)) || { clientWidth: 1000, clientHeight: 700 };
    from = {
      x: clamp(x + rand(-260, 260), 2, vw.clientWidth - 2),
      y: clamp(y + rand(120, 260) * (Math.random() < 0.5 ? -1 : 1), 2, vw.clientHeight - 2),
    };
  }
  const dx = x - from.x;
  const dy = y - from.y;
  const dist = Math.hypot(dx, dy);
  const steps = clamp(Math.round(dist / rand(18, 30)), dist < 3 ? 1 : 4, 40);
  const side = Math.random() < 0.5 ? -1 : 1;
  const bend = clamp(dist * rand(0.05, 0.2), 0, 120) * side;
  const nx = dist ? -dy / dist : 0;
  const ny = dist ? dx / dist : 0;
  const c1 = { x: from.x + dx * 0.3 + nx * bend, y: from.y + dy * 0.3 + ny * bend };
  const c2 = { x: from.x + dx * 0.7 + nx * bend * 0.6, y: from.y + dy * 0.7 + ny * bend * 0.6 };

  for (let i = 1; i <= steps; i++) {
    abortIfStopped(t);
    const s = ease(i / steps);
    const r = 1 - s;
    let px = r * r * r * from.x + 3 * r * r * s * c1.x + 3 * r * s * s * c2.x + s * s * s * x;
    let py = r * r * r * from.y + 3 * r * r * s * c1.y + 3 * r * s * s * c2.y + s * s * s * y;
    if (i < steps) {
      px += rand(-0.7, 0.7);
      py += rand(-0.7, 0.7);
    }
    await send(t.tabId, "Input.dispatchMouseEvent", {
      type: "mouseMoved",
      x: Math.round(px * 100) / 100,
      y: Math.round(py * 100) / 100,
      modifiers,
      button: buttons ? "left" : "none",
      buttons,
      ...(buttons ? { force: 0.5 } : {}),
    });
    t.mouse = { x: px, y: py };
    await sleep(rand(7, 17));
  }
  t.mouse = { x, y };
}

const BUTTONS = { left: "left", right: "right", middle: "middle" };
const BUTTON_BIT = { left: 1, right: 2, middle: 4 };

export async function click(t, x, y, opts = {}) {
  const button = BUTTONS[opts.button] || "left";
  const modifiers = opts.modifiers || 0;
  const count = opts.double ? 2 : 1;
  await move(t, x, y, { modifiers });
  await sleep(clamp(gauss(110, 40), 45, 260));
  for (let i = 1; i <= count; i++) {
    abortIfStopped(t);
    await send(t.tabId, "Input.dispatchMouseEvent", {
      type: "mousePressed",
      x,
      y,
      button,
      buttons: BUTTON_BIT[button],
      clickCount: i,
      modifiers,
      force: 0.5,
    });
    await sleep(clamp(gauss(80, 22), 40, 150));
    if (t.attached && !t.dialog) {
      await send(
        t.tabId,
        "Input.dispatchMouseEvent",
        {
          type: "mouseReleased",
          x,
          y,
          button,
          buttons: 0,
          clickCount: i,
          modifiers,
        },
        undefined,
        2000,
      ).catch(() => {});
    }
    if (i < count) await sleep(rand(70, 130));
  }
}

export async function drag(t, p, q) {
  await move(t, p.x, p.y);
  await sleep(rand(80, 160));
  abortIfStopped(t);
  await send(t.tabId, "Input.dispatchMouseEvent", {
    type: "mousePressed",
    x: p.x,
    y: p.y,
    button: "left",
    buttons: 1,
    clickCount: 1,
    force: 0.5,
  });
  try {
    await sleep(rand(90, 180));
    await move(t, q.x, q.y, { buttons: 1 });
    await sleep(rand(80, 160));
  } finally {
    if (t.attached && !t.dialog) {
      await send(
        t.tabId,
        "Input.dispatchMouseEvent",
        {
          type: "mouseReleased",
          x: q.x,
          y: q.y,
          button: "left",
          buttons: 0,
          clickCount: 1,
        },
        undefined,
        2000,
      ).catch(() => {});
    }
  }
}

export async function wheel(t, x, y, dx, dy) {
  if (!t.mouse || Math.hypot(t.mouse.x - x, t.mouse.y - y) > 40) await move(t, x, y);
  const total = Math.abs(dx) + Math.abs(dy);
  const notch = 100;
  const n = Math.max(1, Math.round(total / notch));
  let left = { x: dx, y: dy };
  for (let i = 0; i < n; i++) {
    abortIfStopped(t);
    const last = i === n - 1;
    const sx = last ? left.x : Math.round(dx / n);
    const sy = last ? left.y : Math.round(dy / n);
    left = { x: left.x - sx, y: left.y - sy };
    await send(t.tabId, "Input.dispatchMouseEvent", { type: "mouseWheel", x, y, deltaX: sx, deltaY: sy });
    await sleep(i % 4 === 3 ? rand(120, 260) : rand(28, 70));
  }
}

const SHIFTED = {
  "!": "1", "@": "2", "#": "3", "$": "4", "%": "5", "^": "6", "&": "7", "*": "8", "(": "9", ")": "0",
  "_": "-", "+": "=", "{": "[", "}": "]", "|": "\\", ":": ";", "\"": "'", "<": ",", ">": ".", "?": "/", "~": "`",
};
const PUNCT = {
  "-": ["Minus", 189], "=": ["Equal", 187], "[": ["BracketLeft", 219], "]": ["BracketRight", 221],
  "\\": ["Backslash", 220], ";": ["Semicolon", 186], "'": ["Quote", 222], ",": ["Comma", 188],
  ".": ["Period", 190], "/": ["Slash", 191], "`": ["Backquote", 192], " ": ["Space", 32],
};

export function keyOf(ch) {
  let base = ch;
  let shift = false;
  if (/^[A-Z]$/.test(ch)) {
    base = ch.toLowerCase();
    shift = true;
  } else if (SHIFTED[ch]) {
    base = SHIFTED[ch];
    shift = true;
  }
  if (/^[a-z]$/.test(base)) return { key: ch, code: "Key" + base.toUpperCase(), keyCode: base.toUpperCase().charCodeAt(0), shift };
  if (/^[0-9]$/.test(base)) return { key: ch, code: "Digit" + base, keyCode: base.charCodeAt(0), shift };
  if (PUNCT[base]) return { key: ch, code: PUNCT[base][0], keyCode: PUNCT[base][1], shift };
  return null;
}

const IME = /[぀-ヿ㐀-䶿一-鿿豈-﫿가-힯　-〿＀-￯]/;

async function shiftKey(t, down) {
  await send(
    t.tabId,
    "Input.dispatchKeyEvent",
    {
      type: down ? "rawKeyDown" : "keyUp",
      key: "Shift",
      code: "ShiftLeft",
      location: 1,
      windowsVirtualKeyCode: 16,
      modifiers: down ? 8 : 0,
    },
    undefined,
    down ? undefined : 2000,
  );
}

function gap(ch, scale) {
  let ms = clamp(gauss(105, 38), 38, 260);
  if (ch === " ") ms += rand(10, 70);
  else if (/[.,!?;:，。！？；：、]/.test(ch)) ms += rand(60, 220);
  if (Math.random() < 0.035) ms += rand(250, 700);
  return Math.max(10, ms * scale);
}

const TYPE_LONGEST_MS = 240000;
export const typingTime = (text) => [...String(text)].length * 165;

export async function type(t, text, opts = {}) {
  const chars = [...String(text)];
  const est = typingTime(text);
  const scale = est > TYPE_LONGEST_MS ? TYPE_LONGEST_MS / est : 1;
  const progress = opts.progress || {};
  progress.of = chars.length;
  progress.done = 0;
  const newline = opts.newline ?? "Shift+Enter";
  let held = false;

  try {
    for (let i = 0; i < chars.length; i++) {
      progress.done = i;
      abortIfStopped(t);
      const ch = chars[i];
      if (ch === "\r") continue;
      if (ch === "\n") {
        if (held) {
          await shiftKey(t, false);
          held = false;
        }
        if (newline) await opts.press(newline);
        await sleep(gap(ch, scale));
        continue;
      }
      if (IME.test(ch)) {
        if (held) {
          await shiftKey(t, false);
          held = false;
        }
        let run = ch;
        const len = Math.round(rand(1, 4));
        while (run.length < len && i + 1 < chars.length && IME.test(chars[i + 1])) run += chars[++i];
        await compose(t, run, scale);
        await sleep(gap(run.slice(-1), scale) * 1.5);
        continue;
      }
      const k = keyOf(ch);
      if (!k) {
        if (held) {
          await shiftKey(t, false);
          held = false;
        }
        await send(t.tabId, "Input.insertText", { text: ch });
        await sleep(gap(ch, scale) * 2);
        continue;
      }
      if (k.shift !== held) {
        await shiftKey(t, k.shift);
        held = k.shift;
        await sleep(rand(15, 45) * scale);
      }
      const mods = held ? 8 : 0;
      await send(t.tabId, "Input.dispatchKeyEvent", {
        type: "keyDown",
        key: k.key,
        code: k.code,
        windowsVirtualKeyCode: k.keyCode,
        text: ch,
        unmodifiedText: ch,
        modifiers: mods,
      });
      await sleep(clamp(gauss(55, 18), 18, 120) * Math.max(scale, 0.3));
      if (t.attached && !t.dialog) {
        await send(
          t.tabId,
          "Input.dispatchKeyEvent",
          {
            type: "keyUp",
            key: k.key,
            code: k.code,
            windowsVirtualKeyCode: k.keyCode,
            modifiers: mods,
          },
          undefined,
          2000,
        ).catch(() => {});
      }
      const next = chars[i + 1];
      if (held && !(next && keyOf(next) && keyOf(next).shift)) {
        await sleep(rand(10, 40) * scale);
        await shiftKey(t, false);
        held = false;
      }
      await sleep(gap(ch, scale));
    }
    progress.done = chars.length;
  } finally {
    if (held) {
      held = false;
      if (t.attached && !t.dialog) {
        await shiftKey(t, false).catch(() => {});
      }
    }
  }
}

async function compose(t, run, scale) {
  const ime = (type) => send(t.tabId, "Input.dispatchKeyEvent", { type, key: "Process", code: "", windowsVirtualKeyCode: 229 });
  let ok = true;
  for (let j = 1; j <= run.length && ok; j++) {
    abortIfStopped(t);
    await ime("rawKeyDown");
    const part = run.slice(0, j);
    ok = await send(t.tabId, "Input.imeSetComposition", { text: part, selectionStart: part.length, selectionEnd: part.length }).then(
      () => true,
      () => false,
    );
    await sleep(clamp(gauss(50, 15), 20, 100) * Math.max(scale, 0.3));
    await ime("keyUp");
    await sleep(clamp(gauss(140, 50), 50, 320) * scale);
  }
  abortIfStopped(t);
  await ime("rawKeyDown");
  await send(t.tabId, "Input.insertText", { text: run });
  await sleep(rand(20, 60) * Math.max(scale, 0.3));
  await ime("keyUp");
}
