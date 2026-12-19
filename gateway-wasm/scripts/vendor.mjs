// Vendors the pinned @tailscale/connect package without adding node_modules
// or a 40 MB WASM binary to git. The resulting files are ignored by git.
import { execFileSync } from "node:child_process";
import { cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createHash } from "node:crypto";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const VERSION = "1.107.198-t833ca5098-gff28f835a";
const SHA512 = "JEDFwJKn4RPTSjeXoo51VHY4fc5b+FVl8zzXjB0/I+iHWYjkl2M0WoI3fzoIzvRXBrDrVPepiFC2o0W9SMvN7g==";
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
  if (createHash("sha512").update(readFileSync(join(work, tarball))).digest("base64") !== SHA512) {
    throw new Error("unexpected @tailscale/connect archive digest");
  }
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
