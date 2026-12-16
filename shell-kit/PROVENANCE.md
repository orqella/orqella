# Shell Kit release inputs

The version is in `package.json`. The public source is
https://github.com/orqella/orqella at the matching `shell-kit-v<version>`
tag. `LICENSE` and `NOTICE` apply to this distribution. The checksum and
its detached signature cover the entire kit, including the runner, tests,
examples and documentation. [Verify before extracting](README.md#verify-a-release).

| Distributed files | Source in the tagged checkout |
| --- | --- |
| Browser modules, declarations, starter and conformance runner | `shell-kit/`; the starter uses a copy of `kit.js` |
| Schemas, operation and protocol inventories, generated clients and types | `contracts/shell/compile.mjs` and its source records |
| Atlas application and navigation driver | `examples/atlas/` |
| Reference pages and migration notes | `docs/` and `docs/shell/`, with offline paths adjusted by `shell-kit/archive.sh` |

The browser runtime uses native ES modules. No third-party JavaScript
packages, browser binaries, daemons, signing material or native clients are
bundled. Rebuild with `sh shell-kit/archive.sh` from the core root using
Node 22, GNU tar, gzip and GNU coreutils. Compare the complete archive
against the signed checksum. A source rebuild alone is not a publisher
signature.

## Separately supplied test inputs

- The offline runner uses the supplied daemon, Node 22 and Playwright
  1.64.1 (`playwright` on npm) with Chromium. Record the daemon digest,
  Node and browser versions from its JSON report. Adapter simulations do
  not replace real device tests.
- Maintainer checks additionally use TypeScript 5.9.3 (`typescript` on npm)
  for declaration checks and Python `jsonschema` 4.25.1 from PyPI for
  live OpenAPI validation. These are not required to run a dashboard.
- `conformance/products.json` records the independent product repositories,
  commits and tree hashes used by the optional real-module matrix. None of
  those module sources are part of this kit. Connect tests use a separately
  supplied checkout of https://github.com/orqella/orqella.io.

For an independent build, start with the [author guide](shell/AUTHOR.md).
For compatibility and recovery checks, use the [runner](README.md#run-a-candidate-offline)
and the [device script](conformance/DEVICES.md).
