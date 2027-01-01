import { fault } from "./debugger.js";

// Chromium 的修饰键位按 Alt、Control、Meta、Shift 排列。
const flags = ["Alt", "Control", "Meta", "Shift"];
export function mask(names = []) {
  let value = 0;
  for (const name of names) {
    const index = flags.indexOf(name);
    if (index < 0) throw fault("BAD_ARGS", "未知修饰键 " + name);
    value |= 1 << index;
  }
  return value;
}

const named = new Map([
  [8, "Backspace"],
  [9, "Tab"],
  [13, "Enter"],
  [16, "Shift"],
  [17, "Control"],
  [18, "Alt"],
  [19, "Pause"],
  [20, "CapsLock"],
  [27, "Escape"],
  [32, "Space"],
  [33, "PageUp"],
  [34, "PageDown"],
  [35, "End"],
  [36, "Home"],
  [37, "ArrowLeft"],
  [38, "ArrowUp"],
  [39, "ArrowRight"],
  [40, "ArrowDown"],
  [45, "Insert"],
  [46, "Delete"],
  [91, "Meta"],
]);
for (let i = 1; i <= 24; i++) named.set(111 + i, "F" + i);

const punctuation = [
  ["Semicolon", ";:", 186],
  ["Equal", "=+", 187],
  ["Comma", ",<", 188],
  ["Minus", "-_", 189],
  ["Period", ".>", 190],
  ["Slash", "/?", 191],
  ["Backquote", "\x60~", 192],
  ["BracketLeft", "[{", 219],
  ["Backslash", "\\|", 220],
  ["BracketRight", "]}", 221],
  ["Quote", "'\"", 222],
];

function keyInfo(name, shift) {
  if (name === " ") name = "Space";
  for (const [number, label] of named) {
    if (label.toLowerCase() !== name.toLowerCase()) continue;
    const key = label === "Space" ? " " : label;
    const code = flags.includes(label) ? label + "Left" : label;
    return { key, code, number };
  }
  if (/^[a-z]$/i.test(name)) {
    const letter = name.toUpperCase();
    return { key: shift ? letter : name, code: "Key" + letter, number: letter.charCodeAt(0) };
  }
  const symbols = ")!@#$%^&*(";
  if (/^[0-9]$/.test(name) || (name.length === 1 && symbols.includes(name))) {
    const n = symbols.includes(name) ? symbols.indexOf(name) : Number(name);
    return { key: shift ? symbols[n] : name, code: "Digit" + n, number: 48 + n };
  }
  if (Array.from(name).length === 1) {
    for (const [code, pair, number] of punctuation)
      if (pair.includes(name)) return { key: shift ? pair[1] : name, code, number };
    return { key: name, code: "", number: 0 };
  }
  throw fault("BAD_ARGS", "无法识别按键 " + name + "，请使用 Enter、ArrowDown、Control+a 等。");
}

export async function press(page, chord) {
  const words = chord === " " ? [" "] : chord.trim().split(/\s*\+\s*(?=.)/);
  const last = words.pop();
  const modifiers = mask(words);
  const { key, code, number } = keyInfo(last, !!(modifiers & 8));
  const params = { key, code, windowsVirtualKeyCode: number, modifiers };
  const text = key === "Enter" ? "\r" : Array.from(key).length === 1 ? key : "";
  const typing = text && !(modifiers & 7);
  const down = typing ? { type: "keyDown", text } : { type: "rawKeyDown" };
  if (key.toLowerCase() === "a" && (modifiers === 2 || modifiers === 4)) down.commands = ["selectAll"];
  await page.command("Input.dispatchKeyEvent", { ...params, ...down });
  await page.command("Input.dispatchKeyEvent", { ...params, type: "keyUp" });
}
