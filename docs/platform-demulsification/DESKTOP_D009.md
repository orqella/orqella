# Desktop D009 evidence

## Verification

- Desktop workspace tests: **105 passed, 0 failed, 4 existing ignored**.
- Focused Desktop gateway app-view tests: **13 passed, 0 failed**; parent
  independently reran the focused 13-test gateway suite
  (`/tmp/opencode/platform-demulsification-integration/desktop-d009-parent-focused.log`).
- Desktop adapter tests: **20 passed, 0 failed, 0 skipped**.
- Isolated native Linux Desktop/Sway journey: **passed**, independently
  rerun by the parent; log at
  `/tmp/opencode/platform-demulsification-integration/desktop-d009-wayland-final.log`.

Native command:

```sh
cd /home/eolu/Projects/orqella/worktrees/platform-demulsification-core
ORQELLA_TEST_SYSROOT=/tmp/opencode/platform-demulsification-native-sysroot \
TMPDIR=/tmp/opencode \
bash tests/desktop-wayland.sh \
  /tmp/opencode/platform-demulsification-target/release/orqella \
  /tmp/opencode/platform-demulsification-client-target/debug/orqella-desktop \
  /tmp/opencode/platform-demulsification-pregrant-atlas/dist/orqella-shell-0.1.6.tar.gz \
  > /tmp/opencode/platform-demulsification-integration/desktop-d009-wayland-final.log 2>&1
```

## Native journey coverage

The disposable bwrap/Sway test runs with no host display or checkout access and
checks actual GTK/WebView windows:

- An ordinary root launch focuses the exact accepted destination before grant
  issuance: unchanged `con_id`, no additional upstream document or sign-in
  request, and Kit-visible `grant 0` with `focus 1`.
- A same-origin sibling `/panel` launch with no handoff uses the existing login
  cookie and creates a second saved window with a distinct `con_id`.
- Both live app documents retain distinct unsent drafts (`Draft alpha` /
  `Draft beta`) through native focus switches.
- Closing the newest saved window via Ctrl+W preserves the oldest document,
  draft, close callback, and cookie-authenticated reload.
- An explicit `duplicate: true` saved root launch bypasses focus, opens a
  separate window using the saved root panel, and closing it preserves the
  oldest window and shared login.
- App login persistence is shared through the same app storage directory and
  localStorage marker (`login-stamp`) across sibling and duplicate documents.
- Existing private peer ordering, ownership, restart/reload, sign-out, native
  notification/owner, and gateway lifetime checks remain covered.

## Gateway binding guard

A new launch on an existing same-origin live view requires the exact destination
key to match across live siblings; a mismatch returns `409` without disturbing
original views. Focused tests `changed_destination_same_origin_is_refused_until_last_close`
and `legacy_none_group_forbids_mixing_modern_destination_on_same_origin` cover
the refusal and preservation behavior.

## Limitations

This completes the D009 evidence for **forwarded apps only**. General module and
board independent destinations, secure renewal/restoration of forwarded apps,
and physical-platform acceptance (Linux desktop beyond the disposable Sway test,
macOS/Windows/mobile hardware) remain incomplete.
