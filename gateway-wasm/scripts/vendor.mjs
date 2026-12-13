// Vendors the pinned @tailscale/connect package without adding node_modules
// or a 40 MB WASM binary to git. The resulting files are ignored by git.
import { execFileSync } from "node:child_process";
import { cpSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const VERSION = "1.105.194-ta967b7d81-ged5f6de49";
const root = fileURLToPath(new URL("..", import.meta.url));
const vendor = join(root, "vendor");
const work = mkdtempSync(join(tmpdir(), "orqella-tailscale-"));

try {
  const tarball = execFileSync(
    "npm",
    ["pack", `@tailscale/connect@${VERSION}`, "--silent", "--ignore-scripts"],
    { cwd: work, encoding: "utf8" },
  ).trim().split(/\r?\n/).pop();
  if (!tarball) throw new Error("npm pack did not produce a tarball");
  execFileSync("tar", ["-xzf", join(work, tarball), "-C", work], {
    stdio: "inherit",
  });

  rmSync(vendor, { recursive: true, force: true });
  mkdirSync(vendor, { recursive: true });
  for (const file of [
    "pkg.js",
    "pkg.css",
    "pkg.d.ts",
    "main.wasm",
    "README.md",
  ]) {
    cpSync(join(work, "package", file), join(vendor, file));
  }
  writeFileSync(
    join(vendor, "VERSION"),
    `@tailscale/connect ${VERSION}\n`,
    "utf8",
  );
  console.log(`vendored @tailscale/connect ${VERSION} into ${vendor}`);
  console.log("The website build copies vendor/ into the deployed gateway.");
} finally {
  rmSync(work, { recursive: true, force: true });
}
