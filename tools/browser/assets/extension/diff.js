// 以元素编号匹配变更，重复的纯文本按出现次数匹配。新页面和显式快照始终完整返回。
const history = new Map();
export function clearHistory() {
  history.clear();
}

function linesByKey(lines) {
  const seen = new Map();
  const out = new Map();
  for (const line of lines) {
    const base = line.match(/\[ref=(e\d+)\]/)?.[1] || line;
    const n = (seen.get(base) || 0) + 1;
    seen.set(base, n);
    out.set(base + "#" + n, line);
  }
  return out;
}

export function describeChanges(session, args, text) {
  const found = /^Tab (t\d+): (.+) — (.+)\n(\d+ refs[^\n]*)\n\n/m.exec(text);
  if (!found || (args.action === "snapshot" && (args.interactive || args.ref || args.maxChars))) return text;
  const [head, tab, , url] = found;
  const prefix = text.slice(0, found.index);
  const doc = url.split("#")[0];
  const body = text.slice(found.index + head.length);
  if (!body || /已截断|cut at|truncated|more characters|[.…]{3} more/i.test(body)) return text;
  const key = session + "/" + tab;
  const before = history.get(key);
  const after = { doc, lines: body.split("\n"), changes: 0 };
  history.delete(key);
  history.set(key, after);
  if (history.size > 48) history.delete(history.keys().next().value);
  if (args.action === "snapshot" || before?.doc !== doc || before.changes >= 12) return text;
  const old = linesByKey(before.lines);
  const delta = [];
  for (const [k, line] of linesByKey(after.lines)) {
    if (!old.has(k)) delta.push("+ " + line);
    else if (old.get(k) !== line) delta.push("~ " + line);
    old.delete(k);
  }
  for (const line of old.values()) delta.push("- " + line);
  if (!delta.length && before.lines.join("\n") !== body) return text;
  const summary = delta.length ? delta.join("\n") : "页面内容未变化。";
  if (delta.length && summary.length >= body.length) return text;
  after.changes = before.changes + 1;
  return prefix + head + summary;
}
