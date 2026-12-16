# Moving to Shell Kit 0.1.0

## Compatibility

This is the first independently distributed contract. Use bundle schema 2,
adapter 1, HTTP 1.1, dashboard document 3 and module SDK/broker 1. There
is no schema 1 loader. Upgrade the daemon, clients and shell together at
this boundary. Peers may have fewer features; check before writing.

## Migration

1. Save pending edits and back up the hub. Unowned browser edits and caches
   do not transfer. Keep an offline copy of the previous daemon and its data.
2. Start with the embedded UI. Recover at `/__orqella/recovery`, or run
   `orqella shell reset` if the daemon is stopped. Use `orqella shell import`
   for an old package: verify and review the staged conversion, then approve
   that exact local digest. Keep the original. A converted copy has no
   publisher trust; review a signed channel separately.
3. Rebuild custom shells around the [wire guide](../WIRE.md), including
   the private module channel, session verification and client adapter.
   Replace the old full-agent, module configuration, permission and pin
   writes with `config.agentEdit`, `nodes.config.checked`,
   `nodes.permissions.reviewed` and `pins.save`. Read revisions before
   editing; on 409 or 428 refresh and review. Never fall back to an
   unchecked endpoint. Use exact reviewed IDs for updates. Agent Harness
   owns conversation settings; the hub agent controls Build.
4. Test a temporary selection before changing the default. Use the compiled
   official copy if a client cannot run that product. For a daemon downgrade
   stop it and restore a matching pre-upgrade backup in a separate home;
   don't point older code at the upgraded store.

## Verification

Verify both packages, then test recovery with the hub offline, both
profiles of a shared dashboard, denied permissions, a peer with missing
capabilities and a module with the previous SDK. Compare selections,
grants and shared state after switching back. The public extraction has
`conformance/{recovery,roundtrip,wire,lifecycle}.test.mjs` for these checks.

For later releases, run `node conformance/compare.mjs OLD_DIR NEW_DIR`
on extractions verified against the official signature and exact checksum.
For a local candidate, build from reviewed source. The comparison conservatively flags
additions and declaration changes too. Review the listed operations, check
backward compatibility and exercise both versions. Record the results in
`docs/shell/migrations/OLD-to-NEW.md` using the three headings above.
After review, include the exact `Reviewed contract: <digest>` line printed
by the comparison. A changed contract invalidates that review.
