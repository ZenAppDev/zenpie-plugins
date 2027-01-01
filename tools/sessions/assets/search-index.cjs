// 内存里的每个会话只保存字符与相邻字符对的位图，不保存消息、检索词或磁盘副本。
// 位冲突只会多读文件。返回命中之前仍需逐条解码并核对会话。
const MAX_SESSIONS = 2048;
const WORDS = 1024;

function grams(lower, visit) {
  let previous;
  for (const char of lower) {
    const code = char.codePointAt(0);
    if (!visit(code)) return false;
    if (previous !== undefined && !visit(Math.imul(previous, 65599) ^ code)) return false;
    previous = code;
  }
  return true;
}

function position(value) {
  return Math.imul(value, 0x9e3779b1) >>> 17;
}

function searchIndex() {
  const entries = new Map();
  return (file, words) => {
    const key = JSON.stringify([file.agent, file.full, file.kind, file.id]);
    const version = [file.version ?? file.stamp, ...(file.guards ?? []).map((x) => x.stamp)].join("/");
    const old = entries.get(key);
    if (old?.version === version) {
      entries.delete(key);
      entries.set(key, old);
      return {
        skip: !words.every((word) =>
          grams(word, (value) => {
            const pos = position(value);
            return (old.bits[pos >>> 5] & (1 << (pos & 31))) !== 0;
          })
        ),
      };
    }
    entries.delete(key);
    const bits = new Uint32Array(WORDS);
    return {
      add(text) {
        grams(text.toLowerCase(), (value) => {
          const pos = position(value);
          bits[pos >>> 5] |= 1 << (pos & 31);
          return true;
        });
      },
      complete() {
        if (entries.size >= MAX_SESSIONS) entries.delete(entries.keys().next().value);
        entries.set(key, { version, bits });
      },
    };
  };
}

module.exports = { searchIndex };
