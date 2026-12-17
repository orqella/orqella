# Dashboard compatibility and support

The [0.21.0 results](dashboard-results/0.21.0/README.md) distinguish
packaged dashboard checks, adapter simulations and installed client trials.
For a blank dashboard, open `/__orqella/recovery` on the same hub and
choose **Open official UI once**. See [offline recovery](RECOVERY.md#dashboard-releases).

## Maintenance policy

Effective **2026-12-17**, only the latest stable dashboard contract and
Shell Kit line receive maintenance and security fixes. The initial baseline
is bundle schema 2, HTTP API 1.1 under `/api/v1`, adapter 1, module SDK and
broker 1, dashboard document 3 and Shell Kit 0.1.0.

When a new stable line replaces one of these, maintenance of the replaced
line ends on the successor's publication date. There is no guaranteed
overlap or backport period. Record the affected interfaces, deprecation and
retirement dates, replacement and migration steps in the release notes.
No retirement date is scheduled for the initial baseline.

Maintenance and runtime compatibility are separate. A kit patch does not
change the supported wire contract by itself. Keep HTTP 1.1 additive.
Check the served descriptor, negotiated protocols and current capabilities
on each target before using optional features. An absent feature on a peer
is not permission to issue an unchecked write.

## Publishing a change

1. Compare the candidate with the last authenticated stable kit using
   [the release check](../contracts/shell/released.sh). Review additions
   as well as removals and behavior changes. Record the exact contract
   digest and migration tests as described in the
   [comparison guide](shell/migrations/cutover.md#verification).
2. Test the packaged examples, independent wire host, official dashboard,
   fallback and affected adapters. Update the pinned versions, commit and
   hashes in the [published walkthrough](../.github/workflows/published-author.yml)
   when the supported baseline changes. Run it against public downloads
   and publish the checked results with explicit gaps.
3. For a security fix, identify affected kit versions and modules, publish
   an advisory and a new signed kit with its fixed version and hashes.
   Do not replace existing release assets. Coordinate affected publishers;
   a daemon update cannot patch a copy of the kit inside a dashboard.
4. Each dashboard publisher must verify the signed checksum, replace the
   vendored runtime and matching declarations together, update any locks,
   rerun conformance and regenerate Connect evidence for the final files.
   Sign and release a new dashboard version under its own identity. For
   embedded code, follow the [standalone verification and daemon release
   sequence](RELEASE.md). Check the actual published downloads.

Hub owners can review the [signed update](SHELL.md#cli) for each installation.
If you cannot obtain a trusted fix, use the unaffected embedded dashboard
or another approved product and revoke the affected installation in
**Shells and recovery**. If the embedded copy is affected, install a fixed
daemon before relying on it for recovery.
