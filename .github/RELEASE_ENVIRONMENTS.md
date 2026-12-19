# Signing environments

Keep release publishers in tag-only environments with required review.
The native `release` environment is separate from software update signing.

| Environment | Repositories | Tag patterns | Secrets |
| --- | --- | --- | --- |
| `core-signing` | Core and Kit | `v*`, `shell-kit-v*` | `MINISIGN_PRIVATE_KEY`, `MINISIGN_PASSWORD` |
| `desktop-signing` | Core (Desktop) | `desktop-v*` | `DESKTOP_MINISIGN_KEY_B64`, `DESKTOP_MINISIGN_PASSWORD` |
| `dashboard-signing` | orqella-shell | `shell-v*` | `MINISIGN_SECRET_KEY`, `MINISIGN_PASSWORD` |
| `atlas-signing` | orqella-atlas | `shell-v*` | `ATLAS_MINISIGN_KEY_B64`, `ATLAS_MINISIGN_PASSWORD` |

Use base64 of the complete encrypted key file. Dashboard and Kit share the
Core publisher. Desktop and Atlas have independent publishers. See the
[public inventory](../docs/RELEASE.md#publisher-migration).

For manual reruns select the reviewed tag as the workflow ref and supply
the same tag as input. Check the commit and all signing scripts before
approving. Never use a release tag as a test.
