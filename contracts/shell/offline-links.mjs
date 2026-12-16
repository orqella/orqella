// Validate the actual staged layout, including links rewritten by archive.sh.
import { readFile, readdir } from "node:fs/promises";
import { dirname, join, relative, resolve } from "node:path";

const root = resolve(process.argv[2]);
const pages = new Map();
for (const file of await readdir(root, { recursive: true })) {
  if (!file.endsWith(".md")) continue;
  const text = await readFile(join(root, file), "utf8");
  const anchors = new Set();
  for (const [, title] of text.matchAll(/^#{1,6} +(.+)$/gm)) {
    anchors.add(title.toLowerCase().trim().replace(/[^\p{L}\p{N} _-]/gu, "").replaceAll(" ", "-"));
  }
  pages.set(file, { text, anchors });
}
for (const [file, { text }] of pages) {
  for (const [, target] of text.matchAll(/\]\(([^)\s]+)\)/g)) {
    if (/^https?:\/\//.test(target)) continue;
    const [path, anchor] = target.split("#");
    const linked = path ? relative(root, resolve(root, dirname(file), path)) : file;
    if (!pages.has(linked) || (anchor && !pages.get(linked).anchors.has(anchor))) {
      throw new Error(`Broken offline link in ${file}: ${target}`);
    }
  }
}
console.log(`Checked offline links in ${pages.size} Markdown files.`);
