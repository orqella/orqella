# Windows release signing

Orqella signs Windows release artifacts with **Azure Artifact Signing**
(previously Azure Trusted Signing). The private key stays in Microsoft's
FIPS-validated HSM; CI sends only the file digest and receives a short-lived
signature.

## What is signed

| Workflow | Artifact | Signed by |
| --- | --- | --- |
| `release.yml` | `orqella-<version>-windows-x86_64.zip` (`orqella.exe`) | `scripts/sign-windows.ps1` before the zip is created |
| `release.yml` | `Orqella-Setup-<version>-windows-x86_64.exe` | `scripts/sign-windows.ps1` after NSIS builds it |
| `release-desktop.yml` | `Orqella.Desktop_<version>_x64-setup.exe`, MSI, app exe, uninstaller | Tauri `bundle.windows.signCommand` via `scripts/sign-windows.ps1` |

The Tauri updater `.sig` files are generated after the installers are signed, so
they cover the signed bytes. Every signature is timestamped with
`http://timestamp.acs.microsoft.com`; Artifact Signing certificates are valid
for only three days, so the timestamp is what keeps old releases verifiable.

## Review the Desktop pair

Each daemon release requires one tested Windows Desktop installer. First
publish the reviewed stable Desktop release. Test its signed x64 NSIS setup
with the candidate daemon on a clean Windows machine, including Atlas,
official and offline recovery. Verify the signer and timestamp as below and
compare the installer's SHA-256 with the tested build and `SHA256SUMS.txt`.

Commit **one** checksum line in `release/windows-desktop/<daemon-version>.sha256`
before tagging the daemon. Use the daemon version without `v` for the file
and the independent Desktop version in the asset name. From a directory
containing the exact tested setup, for example:

```bash
mkdir -p "$CORE/release/windows-desktop"
sha256sum "Orqella.Desktop_${DESKTOP_VERSION}_x64-setup.exe" \
  > "$CORE/release/windows-desktop/${DAEMON_VERSION}.sha256"
```

Review that change alongside the Windows test record. A newer Desktop
release never changes the pair. From the core root, `pwsh -File
scripts/windows-desktop.ps1 -Version "$DAEMON_VERSION" -Check` validates
the pin format. Run `pwsh -File tests/windows-desktop.ps1` for an offline
rehearsal with synthetic assets and signature results.

The Windows job downloads only that stable tag's named setup and checksums.
It requires one matching checksum, the committed digest and valid timestamped
Authenticode before compiling. The publish job checks the combined installer's
digest against the Windows signing job. Missing, changed or unverifiable
inputs block the daemon release on **every** platform.

## Azure setup

1. Create the Artifact Signing account, complete identity validation, and create
   a **Public Trust** certificate profile. The portal flow is documented at
   <https://learn.microsoft.com/en-us/azure/artifact-signing/quickstart>.
2. Note the account endpoint for the account's region, for example East US is
   `https://eus.codesigning.azure.net`. The endpoint, account name, and profile
   name must all come from the same region/account.
3. Create an Entra app registration for CI, for example
   `orqella-windows-signing`, and a service principal for it.
4. Add a **federated credential** to that app registration:
   - Scenario: GitHub Actions deploying Azure resources
   - Organization: `orqella`
   - Repository: `orqella`
   - Entity type: **Environment**
   - Environment: `release`

   This produces the subject
   `repo:orqella/orqella:environment:release`. The signing jobs declare
   `environment: release`. Entra matches the environment name. In GitHub,
   restrict that environment to the two tag patterns `v*` and `desktop-v*`
   and allow no branches.
5. Assign the app registration the **Artifact Signing Certificate Profile
   Signer** role at the certificate profile scope:

   ```bash
   SCOPE="/subscriptions/<subscription-id>/resourceGroups/<resource-group>/providers/Microsoft.CodeSigning/codeSigningAccounts/<account>/certificateProfiles/<profile>"
   az role assignment create \
     --assignee <app-client-id> \
     --role "Artifact Signing Certificate Profile Signer" \
     --scope "$SCOPE"
   ```

6. Add these secrets to the **`release` environment** (Settings →
   Environments → `release` → Environment secrets):

   | Secret | Value |
   | --- | --- |
   | `AZURE_CLIENT_ID` | App registration client ID |
   | `AZURE_TENANT_ID` | Entra tenant ID |
   | `AZURE_SUBSCRIPTION_ID` | Subscription containing the signing account |

7. Add these **environment variables** to the same environment:

   | Variable | Example |
   | --- | --- |
   | `ARTIFACT_SIGNING_ENDPOINT` | `https://eus.codesigning.azure.net` |
   | `ARTIFACT_SIGNING_ACCOUNT` | `orqella-signing` |
   | `ARTIFACT_SIGNING_PROFILE` | `orqella-public-trust` |

## Current Orqella configuration

These are the non-secret values currently used by the release workflows:

| Setting | Value |
| --- | --- |
| Azure signing account | `Orqella` |
| Certificate profile | `Orqella` |
| Endpoint | `https://eus.codesigning.azure.net` |
| Entra app registration | `orqella-windows-signing` |
| GitHub environment | `release` |
| Allowed deployment tags | `v*`, `desktop-v*` |
| Federated credential subject | `repo:orqella/orqella:environment:release` |

## How CI signs

The Windows jobs run `azure/login` with OIDC, then invoke
`scripts/sign-windows.ps1`. The script:

- locates a recent `signtool.exe` from the Windows SDK,
- downloads the pinned `Microsoft.ArtifactSigning.Client` NuGet package when
  needed,
- writes a temporary `metadata.json` for the account/profile,
- signs with SHA-256 and the Microsoft timestamp authority,
- verifies the signature before returning.

The desktop build loads
`client/desktop/src-tauri/tauri.windows-signing.conf.json` through Tauri's
`--config` flag. That overlay installs the signing command only for CI; local
Tauri builds remain unsigned and do not need Azure credentials.

## Signing smoke test

`windows-signing-check.yml` is a manual diagnostic workflow. It compiles a
disposable unsigned executable, signs it, verifies the signature and timestamp,
and does not publish anything. After changing credentials or workflow wiring,
select a reviewed Core or Desktop tag containing the workflow you want to
test. A branch dispatch cannot enter the signing environment. For example:

```bash
gh workflow run windows-signing-check.yml --repo orqella/orqella --ref v0.28.1
gh run list --repo orqella/orqella --workflow windows-signing-check.yml
```

## Failure behavior

Windows release jobs fail closed. If the environment, secrets, variables, or
Azure permissions are missing, the job stops instead of publishing unsigned
binaries. `scripts/sign-windows.ps1 -Check` validates the three signing
variables before a build starts.

## Verifying a release

On Windows:

```powershell
Get-AuthenticodeSignature .\orqella.exe | Format-List
signtool verify /pa /v .\orqella.exe
```

The signer should be the Artifact Signing certificate for the validated
identity, and the signature should include a timestamp. SmartScreen reputation
is separate from a valid signature and builds with clean download history; a
new release can still show a warning initially.

## Troubleshooting

- **403 Forbidden / `SignerSign()` failure**: check that the endpoint matches
  the account and certificate profile region, and that the signer role is
  assigned at the certificate profile scope. New role assignments can take a
  few minutes to propagate.
- **Missing configuration**: confirm the `release` environment exists and the
  federated credential subject is
  `repo:orqella/orqella:environment:release`.
- **`signtool` not found**: install a current Windows 10/11 SDK. The legacy
  20348 SDK is not supported by the Artifact Signing dlib.
- **MSI/NSIS signing fails**: the Tauri sign command signs the app exe, the
  NSIS uninstaller, and both installer formats. Check the Tauri build log for
  the exact file that failed.
- **No kernel-mode driver support**: Artifact Signing signs user-mode binaries
  and installers, not kernel drivers. Drivers need EV signing through the
  Microsoft Partner Center.
