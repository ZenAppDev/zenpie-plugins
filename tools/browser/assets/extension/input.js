// 通过浏览器原生输入事件保留焦点、表单校验和键盘快捷键。
import { sleep } from "./debugger.js";

const mouse = (t, type, params) => t.command("Input.dispatchMouseEvent", { type, ...params });

export async function move(t, x, y, modifiers = 0) {
  await mouse(t, "mouseMoved", { x, y, modifiers });
}

export async function click(t, x, y, { button, double, modifiers }) {
  await move(t, x, y, modifiers);
  const buttons = { left: 1, right: 2, middle: 4 }[button];
  for (let clickCount = 1; clickCount <= (double ? 2 : 1); clickCount++) {
    const params = { x, y, button, modifiers, clickCount };
    await mouse(t, "mousePressed", { ...params, buttons });
    await mouse(t, "mouseReleased", { ...params, buttons: 0 });
  }
}

export async function drag(t, from, to) {
  await move(t, from.x, from.y);
  await mouse(t, "mousePressed", { ...from, button: "left", buttons: 1, clickCount: 1 });
  try {
    for (let i = 1; i <= 12; i++) {
      await mouse(t, "mouseMoved", {
        x: from.x + ((to.x - from.x) * i) / 12,
        y: from.y + ((to.y - from.y) * i) / 12,
        button: "left",
        buttons: 1,
      });
      await sleep(16);
    }
  } finally {
    await mouse(t, "mouseReleased", { ...to, button: "left", buttons: 0, clickCount: 1 });
  }
}

export async function wheel(t, x, y, deltaX, deltaY) {
  await mouse(t, "mouseWheel", { x, y, deltaX, deltaY });
}

export async function type(t, text, slowly) {
  if (!slowly) return t.command("Input.insertText", { text });
  for (const char of text) {
    await t.command("Input.insertText", { text: char });
    await sleep(60);
  }
}
