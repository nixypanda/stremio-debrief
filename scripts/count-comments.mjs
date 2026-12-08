import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";

const root = process.argv[2] ?? process.cwd();
const verbose = process.argv.includes("--verbose");

function collect(dir) {
  const out = [];
  let entries;
  try {
    entries = readdirSync(dir, { withFileTypes: true });
  } catch {
    return out;
  }
  for (const entry of entries) {
    const path = join(dir, entry.name);
    if (entry.isDirectory()) {
      out.push(...collect(path));
    } else {
      out.push(path);
    }
  }
  return out;
}

function kindOf(path) {
  if (path.endsWith(".rs")) return "rust";
  if (path.endsWith(".sql")) return "sql";
  if (path.endsWith(".sh")) return "shell";
  if (path.endsWith(".nix")) return "nix";
  if (path.endsWith(".mjs")) return "js";
  if (path.endsWith(".js")) return "js";
  return null;
}

function lineEnd(text, start) {
  let j = start;
  while (j < text.length && text[j] !== "\n") j++;
  return j;
}

function blockEnd(text, start) {
  let depth = 1;
  let j = start + 2;
  while (j < text.length && depth > 0) {
    if (text[j] === "/" && text[j + 1] === "*") {
      depth++;
      j += 2;
      continue;
    }
    if (text[j] === "*" && text[j + 1] === "/") {
      depth--;
      j += 2;
      continue;
    }
    j++;
  }
  return j;
}

function quotedEnd(text, start, quote, escapes) {
  let j = start + 1;
  while (j < text.length) {
    if (escapes && text[j] === "\\") {
      j += 2;
      continue;
    }
    if (text[j] === quote) return j + 1;
    j++;
  }
  return text.length;
}

function rawEnd(text, start) {
  if (text[start] !== "r") return -1;
  let j = start + 1;
  while (text[j] === "#") j++;
  if (text[j] !== '"') return -1;
  const closing = '"' + "#".repeat(j - start - 1);
  const found = text.indexOf(closing, j + 1);
  return found < 0 ? text.length : found + closing.length;
}

function charEnd(text, start) {
  if (text[start] !== "'") return -1;
  if (text[start + 1] === "\\") {
    let j = start + 1;
    while (j < text.length) {
      if (text[j] === "\\") {
        j += 2;
        continue;
      }
      if (text[j] === "'") return j + 1;
      j++;
    }
    return text.length;
  }
  if (text[start + 1] !== undefined && text[start + 2] === "'" && text[start + 1] !== "\n") {
    return start + 3;
  }
  return -1;
}

function advance(text, start, end, line) {
  let next = line;
  for (let j = start; j < end; j++) {
    if (text[j] === "\n") next++;
  }
  return [end, next];
}

function shellCommentStart(text, index) {
  if (text[index] !== "#") return false;
  if (index === 0) return true;
  const previous = text[index - 1];
  return (
    previous === " " ||
    previous === "\t" ||
    previous === "\n" ||
    previous === ";" ||
    previous === "|" ||
    previous === "&" ||
    previous === "(" ||
    previous === ")"
  );
}

function scan(text, lang) {
  const hits = [];
  let index = 0;
  let line = 1;
  while (index < text.length) {
    const c = text[index];

    if (c === "\n") {
      line++;
      index++;
      continue;
    }

    if (line === 1 && c === "#" && text[index + 1] === "!") {
      const end = lineEnd(text, index);
      [index, line] = advance(text, index, end, line);
      continue;
    }

    if (lang === "rust" && c === "/" && text[index + 1] === "/") {
      hits.push(line);
      const end = lineEnd(text, index);
      [index, line] = advance(text, index, end, line);
      continue;
    }

    if (lang === "rust" && c === "/" && text[index + 1] === "*") {
      hits.push(line);
      const end = blockEnd(text, index);
      [index, line] = advance(text, index, end, line);
      continue;
    }

    if (lang === "js" && c === "/" && text[index + 1] === "/") {
      hits.push(line);
      const end = lineEnd(text, index);
      [index, line] = advance(text, index, end, line);
      continue;
    }

    if (lang === "js" && c === "/" && text[index + 1] === "*") {
      hits.push(line);
      const end = blockEnd(text, index);
      [index, line] = advance(text, index, end, line);
      continue;
    }

    if (lang === "sql" && c === "-" && text[index + 1] === "-") {
      hits.push(line);
      const end = lineEnd(text, index);
      [index, line] = advance(text, index, end, line);
      continue;
    }

    if (lang === "nix" && c === "#") {
      hits.push(line);
      const end = lineEnd(text, index);
      [index, line] = advance(text, index, end, line);
      continue;
    }

    if (lang === "shell" && shellCommentStart(text, index)) {
      hits.push(line);
      const end = lineEnd(text, index);
      [index, line] = advance(text, index, end, line);
      continue;
    }

    if (lang === "rust") {
      const raw = rawEnd(text, index);
      if (raw >= 0) {
        [index, line] = advance(text, index, raw, line);
        continue;
      }
      if (c === '"') {
        const end = quotedEnd(text, index, '"', true);
        [index, line] = advance(text, index, end, line);
        continue;
      }
      if (c === "'") {
        const end = charEnd(text, index);
        if (end >= 0) {
          [index, line] = advance(text, index, end, line);
          continue;
        }
      }
    }

    if (lang === "js" && (c === '"' || c === "'" || c === "`")) {
      const end = quotedEnd(text, index, c, true);
      [index, line] = advance(text, index, end, line);
      continue;
    }

    if (lang === "shell" && c === "'") {
      const end = quotedEnd(text, index, "'", false);
      [index, line] = advance(text, index, end, line);
      continue;
    }

    if (lang === "shell" && (c === '"' || c === "`")) {
      const end = quotedEnd(text, index, c, true);
      [index, line] = advance(text, index, end, line);
      continue;
    }

    if (lang === "nix" && c === "'" && text[index + 1] === "'") {
      let j = index + 2;
      while (j < text.length) {
        if (text[j] === "'" && text[j + 1] === "'") {
          j += 2;
          break;
        }
        j++;
      }
      [index, line] = advance(text, index, j, line);
      continue;
    }

    if (lang === "nix" && c === '"') {
      const end = quotedEnd(text, index, '"', true);
      [index, line] = advance(text, index, end, line);
      continue;
    }

    if (lang === "sql" && (c === "'" || c === '"')) {
      const end = quotedEnd(text, index, c, false);
      [index, line] = advance(text, index, end, line);
      continue;
    }

    index++;
  }
  return hits;
}

const files = [];
for (const dir of ["src", "tests", "migrations", "scripts"]) {
  files.push(...collect(join(root, dir)));
}
files.push(join(root, "flake.nix"));

const hits = [];
for (const file of files) {
  const lang = kindOf(file);
  if (lang === null) continue;
  const text = readFileSync(file, "utf8");
  for (const line of scan(text, lang)) {
    const shown = file.startsWith(root + "/") ? file.slice(root.length + 1) : file;
    hits.push(`${shown}:${line}`);
  }
}

if (verbose) {
  for (const hit of hits) console.error(hit);
}

console.log(String(hits.length));
