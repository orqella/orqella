# Updates and restore recovery

`orqella update apply` keeps the previous executable next to the installed
one while checking the new daemon. Confirmation requires a successful local
`/healthz` response identifying `Orqella`, with `ok: true` and the exact
release version. A failed launch or health check restores the old executable
and attempts to restart it. Check `<data>/update.json` for the result and the
previous binary's location if recovery failed.

If an unmanaged daemon is already running, the command reports
`pending_restart`. Restart the daemon yourself, then run `orqella update apply`
again to confirm it offline. Until confirmation, the previous executable
is retained and the applied-version record is unchanged. After confirmation,
the new executable refreshes only existing standard Orqella skill copies
with `skill --install --dir <directory>`. Errors appear in the update log.

The installer uses stable `vMAJOR.MINOR.PATCH` and
`desktop-vMAJOR.MINOR.PATCH` releases by default. If the website manifest
is unavailable or inconsistent, GitHub discovery needs `jq` or `python3`
to read release flags. An explicit `--version` or `--desktop-version`
overrides automatic selection.

Stop the daemon before `orqella backup restore`. A backup includes installed
modules, runtime data, host storage, and `retained-modules/` from previous
uninstalls. The restore replaces these trees rather than merging them. It
validates typed stores, stages beside each destination, and keeps displaced
files until all swaps succeed. If interrupted with `<data>/restore-journal.json`
present, leave that file and all `.restore-*` directories intact. Orqella
uses them to roll back the whole operation. If recovery reports a filesystem
error, correct it and retry before using the installation.

Support archives include module manifests, diagnostics and redacted log tails
by default. Explicitly including module source can expose private instructions
in files such as `TASK.md` or `AGENTS.md`. Review the preview and inspect the
archive before sharing. Runtime data, retained data and Git metadata are
excluded even when source is requested.
