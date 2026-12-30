# Implementation evidence

## 30 December 2026 — kickoff and normal boot presentation

Owner decisions D001/D002 are accepted: built-in independent hosting; this
is a major-release redesign without a backward-compatibility requirement.

### Completed in this slice

- Recorded the settings control inventory and page/editor-lifetime constraints.
- Verified the pending private-connectivity PR heads and open/draft status.
- Separated normal Core controller presentation from explicit recovery:
  server-rendered title/status, concealed recovery controls on successful
  opening, optional help, and in-place actionable sign-in/error states.
- Added a real-daemon browser test that holds the product response to inspect
  the opening state, then completes the launch. It also checks explicit
  recovery, a fresh local sign-in and an unavailable session endpoint.

### Verification

Working tree: `platform-demulsification-core`. Build artifacts are isolated
under `/tmp/opencode/platform-demulsification-target`.

| Command/check | Result |
| --- | --- |
| `cargo fmt --all --check` | Passed |
| `CARGO_TARGET_DIR=/tmp/opencode/platform-demulsification-target cargo test --workspace` | 520 passed, 0 failed, 2 existing Minisign-CLI-dependent tests ignored |
| `CARGO_TARGET_DIR=/tmp/opencode/platform-demulsification-target cargo clippy --workspace --all-targets -- -D warnings` | Passed |
| `node --check src/assets/control.js` and the new browser test | Passed |
| `node --test shell-kit/conformance/opening.test.mjs shell-kit/conformance/recovery.test.mjs` with the newly built daemon and local Chromium/Playwright | 8 passed, 0 failed, 0 skipped |

Browser command environment:

```sh
TMPDIR=/tmp/opencode \
PLAYWRIGHT_MODULE=/home/eolu/Projects/orqella/orqella-shell/node_modules/playwright/index.mjs \
CHROMIUM_PATH=/usr/bin/chromium \
ORQELLA_TEST_DAEMON=/tmp/opencode/platform-demulsification-target/debug/orqella \
node --test shell-kit/conformance/opening.test.mjs shell-kit/conformance/recovery.test.mjs
```

The new test initially had two fixture-expectation errors: the generated
shell's HTML title remains “My shell” regardless of its product label, and
an HTTP 503 during initial session verification currently reports a verification
error rather than a transport-error label. Corrected expectations pass against
the unchanged fixture semantics.

### Still open

No M0–M5 milestone is complete yet. The settings pages, retained-editor
lifecycle, built-in Surface Host, client connection ownership, durable
standalone enrollment and physical-device experiments remain implementation
work. This slice removes the normal chooser flash; it does not establish
end-to-end native startup continuity or eliminate the subsequent shell's loader.
