// Keyboard key and chord definitions for CDP Input.dispatchKeyEvent.

const NAMED_KEYS = {
  Enter: { key: "Enter", code: "Enter", keyCode: 13, text: "\r" },
  Tab: { key: "Tab", code: "Tab", keyCode: 9 },
  Escape: { key: "Escape", code: "Escape", keyCode: 27 },
  Esc: { key: "Escape", code: "Escape", keyCode: 27 },
  Backspace: { key: "Backspace", code: "Backspace", keyCode: 8 },
  Delete: { key: "Delete", code: "Delete", keyCode: 46 },
  Space: { key: " ", code: "Space", keyCode: 32, text: " " },
  " ": { key: " ", code: "Space", keyCode: 32, text: " " },
  ArrowUp: { key: "ArrowUp", code: "ArrowUp", keyCode: 38 },
  ArrowDown: { key: "ArrowDown", code: "ArrowDown", keyCode: 40 },
  ArrowLeft: { key: "ArrowLeft", code: "ArrowLeft", keyCode: 37 },
  ArrowRight: { key: "ArrowRight", code: "ArrowRight", keyCode: 39 },
  Home: { key: "Home", code: "Home", keyCode: 36 },
  End: { key: "End", code: "End", keyCode: 35 },
  PageUp: { key: "PageUp", code: "PageUp", keyCode: 33 },
  PageDown: { key: "PageDown", code: "PageDown", keyCode: 34 },
  Insert: { key: "Insert", code: "Insert", keyCode: 45 },
  Alt: { key: "Alt", code: "AltLeft", keyCode: 18 },
  Control: { key: "Control", code: "ControlLeft", keyCode: 17 },
  Meta: { key: "Meta", code: "MetaLeft", keyCode: 91 },
  Shift: { key: "Shift", code: "ShiftLeft", keyCode: 16 },
};

for (let i = 1; i <= 12; i++) {
  NAMED_KEYS[`F${i}`] = { key: `F${i}`, code: `F${i}`, keyCode: 111 + i };
}

const MODIFIER_ALIASES = {
  alt: { name: "Alt", bit: 1 },
  option: { name: "Alt", bit: 1 },
  control: { name: "Control", bit: 2 },
  ctrl: { name: "Control", bit: 2 },
  meta: { name: "Meta", bit: 4 },
  cmd: { name: "Meta", bit: 4 },
  command: { name: "Meta", bit: 4 },
  shift: { name: "Shift", bit: 8 },
};

export function modifierBitmask(modifiers) {
  let mask = 0;
  for (const raw of modifiers || []) {
    const info = MODIFIER_ALIASES[String(raw || "").trim().toLowerCase()];
    if (info) mask |= info.bit;
  }
  return mask;
}

export function describeKey(rawKey) {
  const key = String(rawKey || "").trim();
  if (!key) return null;
  if (NAMED_KEYS[key]) return NAMED_KEYS[key];
  const ci = Object.keys(NAMED_KEYS).find((k) => k.toLowerCase() === key.toLowerCase());
  if (ci) return NAMED_KEYS[ci];
  if (key.length === 1) {
    const ch = key;
    const upper = ch.toUpperCase();
    const code =
      ch >= "a" && ch <= "z"
        ? `Key${upper}`
        : ch >= "A" && ch <= "Z"
          ? `Key${ch}`
          : ch >= "0" && ch <= "9"
            ? `Digit${ch}`
            : "";
    return {
      key: ch,
      code,
      keyCode: upper.charCodeAt(0),
      text: ch,
    };
  }
  return { key, code: key, keyCode: 0 };
}

export async function dispatchKeyChord(send, tabId, rawSpec, extraModifiers = []) {
  const parts = String(rawSpec || "")
    .split("+")
    .map((p) => p.trim())
    .filter(Boolean);
  if (parts.length === 0) {
    throw Object.assign(new Error("key must not be empty"), { code: "BAD_ARGS" });
  }

  const held = [];
  let mask = modifierBitmask(extraModifiers);
  const mainPart = parts[parts.length - 1];

  for (let i = 0; i < parts.length - 1; i++) {
    const mod = MODIFIER_ALIASES[parts[i].toLowerCase()];
    if (mod) {
      mask |= mod.bit;
      held.push(NAMED_KEYS[mod.name]);
    }
  }

  const main = describeKey(mainPart);
  if (!main) {
    throw Object.assign(new Error(`unsupported key: ${rawSpec}`), { code: "BAD_ARGS" });
  }

  for (const mod of held) {
    await send(tabId, "Input.dispatchKeyEvent", {
      type: "rawKeyDown",
      key: mod.key,
      code: mod.code,
      windowsVirtualKeyCode: mod.keyCode,
      nativeVirtualKeyCode: mod.keyCode,
      modifiers: mask,
    });
  }

  const hasText = Boolean(main.text) && (mask & (1 | 2 | 4)) === 0;
  await send(tabId, "Input.dispatchKeyEvent", {
    type: hasText ? "keyDown" : "rawKeyDown",
    key: main.key,
    code: main.code,
    windowsVirtualKeyCode: main.keyCode,
    nativeVirtualKeyCode: main.keyCode,
    text: hasText ? main.text : undefined,
    unmodifiedText: hasText ? main.text : undefined,
    modifiers: mask,
  });

  await send(tabId, "Input.dispatchKeyEvent", {
    type: "keyUp",
    key: main.key,
    code: main.code,
    windowsVirtualKeyCode: main.keyCode,
    nativeVirtualKeyCode: main.keyCode,
    modifiers: mask,
  });

  for (let i = held.length - 1; i >= 0; i--) {
    const mod = held[i];
    await send(tabId, "Input.dispatchKeyEvent", {
      type: "keyUp",
      key: mod.key,
      code: mod.code,
      windowsVirtualKeyCode: mod.keyCode,
      nativeVirtualKeyCode: mod.keyCode,
      modifiers: 0,
    });
  }
}
