// Builds the patched tsconnect WASM bridge used by the browser gateway.
//
// The patch adds two APIs to the Tailscale browser client:
//
//   ipn.dialTLS(host, port, { onData, onClose })
//   ipn.dialTCP(host, port, { onData, onClose })
//
// They expose TLS and plain TCP streams through Tailscale's netstack. The JS
// transport in transport.js uses them to implement HTTP/1.1 and WebSocket
// without putting a second networking stack in the page.
//
// This is intentionally a build-time patch, not a vendored 37 MB binary. The
// generated WASM and build directory are gitignored.
import { execFileSync } from "node:child_process";
import {
  chmodSync,
  copyFileSync,
  mkdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const TAILSCALE_GO_VERSION = "v1.106.4";
const root = fileURLToPath(new URL("..", import.meta.url));
const build = join(root, ".build");
const vendor = join(root, "vendor");
const patch = join(root, "wasm-dial-tls.patch");

function run(command, args, options = {}) {
  execFileSync(command, args, { cwd: build, stdio: "inherit", ...options });
}

mkdirSync(build, { recursive: true });
mkdirSync(vendor, { recursive: true });
rmSync(build, { recursive: true, force: true });
mkdirSync(build, { recursive: true });

// Download the exact Tailscale source used by the patch, then copy the
// upstream WASM entrypoint and apply our narrow bridge patch.
run("go", ["mod", "download", `tailscale.com@${TAILSCALE_GO_VERSION}`]);
const modCache = execFileSync("go", ["env", "GOMODCACHE"], {
  encoding: "utf8",
}).trim();
const source = join(
  modCache,
  `tailscale.com@${TAILSCALE_GO_VERSION}`,
  "cmd/tsconnect/wasm/wasm_js.go",
);
copyFileSync(source, join(build, "wasm_js.go"));
chmodSync(join(build, "wasm_js.go"), 0o644);
run("patch", ["-p1", "-i", patch]);

writeFileSync(
  join(build, "go.mod"),
  `module orqella.test/tswasm

go 1.27

require tailscale.com ${TAILSCALE_GO_VERSION}
`,
);
run("go", ["mod", "tidy"]);
run("go", ["build", "-trimpath", "-o", join(vendor, "main.wasm"), "."], {
  env: { ...process.env, GOOS: "js", GOARCH: "wasm" },
});
rmSync(join(vendor, "LICENSE.tailscale"), { force: true });
copyFileSync(
  join(modCache, `tailscale.com@${TAILSCALE_GO_VERSION}`, "LICENSE"),
  join(vendor, "LICENSE.tailscale"),
);
console.log(`built patched Tailscale ${TAILSCALE_GO_VERSION} wasm -> vendor/main.wasm`);
