# Module repositories

Orqella modules are independent git repositories. A module is never stored
inside the main Orqella checkout. Git must be installed and on `PATH` for
module development, git URL installs, updates, and checkpoints. Archive-backed
index installs do not need Git: the install succeeds without it, and Git only
becomes necessary when you want repository state, updates, or checkpoints. The
daemon keeps an installed checkout under its data directory:

```text
~/.local/share/orqella/modules/<module-id>/   # Linux
~/Library/Application Support/orqella/modules/<module-id>/
%LOCALAPPDATA%\orqella\modules\<module-id>    # Windows
```

Those directories are real git working trees when Git is available. Runtime
state lives in `data/` and is ignored by the repository. This gives each module
its own history, upstream, and release cadence while keeping the daemon source
tree small.

Local and peer inventory requests share Git status for up to two seconds per
checkout. Replacing, removing or checkpointing a module invalidates its entry;
a rescan clears all entries. The catalog checks for customizations against the
installed distribution independently of this cache, and update approval uses
fresh checkout state. Permissions, sidecar state and WebSocket credentials are
not part of the Git cache.

## Install from the module index

Choose the **destination machine** first, then open **Settings → General →
Install module**. The default index is:

```text
https://raw.githubusercontent.com/orqella/orqella-module-index/main/index.json
```

Use **Add another index** to save a source on that machine. Choose **Git
repository** for an HTTPS clone URL with `index.json` at the root of the
default branch (Git required), or **HTTPS endpoint** for a static file or
service returning the same schema-1 JSON, up to 2 MiB. Use URLs without
credentials, query strings or fragments. Orqella validates the document
before saving. The index publisher controls which code is offered; add only
sources you trust. Removing a source leaves installed code in place and
stops updates from it. Matching IDs elsewhere require a source switch.

Select an index and a module. The destination daemon
resolves the newest version compatible with its platform and module API, then
verifies one of:

- a git `commit` plus the SHA-256 digest of the module tree;
- a release archive `sha256`, extracted tree digest, and (implicitly) its
  platform-specific backend files.

Git and HTTPS index installs do not require a publisher signature because the index pins the
exact tree digest. Permission review is unchanged: sensitive grants still start
pending in **Settings → Modules**.

`config.toml` also supports a default override and additional indexes:

```toml
[modules]
index_url = "https://example.com/orqella/index.json"
indexes = ["git+https://example.com/team/catalog.git", "https://example.org/api/modules"]
```

The index format and first-party entries live in
[`orqella/orqella-module-index`](https://github.com/orqella/orqella-module-index).

### Share a development module between machines

1. Build or edit a module on the source. For standalone development, run
   `orqella module check .` and `orqella module dev .` after editing the
   external source folder. A managed job installs the result itself.
2. Choose **Local modules** on the source to see the current installed
   builds and customizations. Refresh reads the live store, including
   uncommitted code; removing a module drops it from the next listing.
   Clean copies installed from other indexes are not republished.
3. On the destination, select the source machine in the **Module index**
   picker. It must be reachable via the destination's authenticated Orqella
   fleet or paired route. Compare the fingerprint to `orqella module key`
   run on the source. To trust that publisher, run
   `orqella module trust <public-key-hex> --label "Workshop"` on the
   destination with the full public key, then refresh.
4. Review and confirm the selected version, source and digest. The
   destination verifies the signed export again on apply. Runtime data,
   settings, Git history and grants are excluded. Review permissions in
   **Settings → Modules**. Keep secrets out of the code tree.

Refresh that machine's index to review later edits, even at the same version.
There is no background push, public upload or separate listener. An offline
source does not prevent browsing other indexes.

## Install from a URL or path

```bash
orqella module install /path/to/module
orqella module install https://github.com/acme/orqella-weather
orqella module install git@github.com:acme/orqella-weather.git --branch main
```

Git URL installs verify the module's publisher signature before the checkout is
accepted. An unsigned repository is rejected unless you pass
`--allow-unsigned` or confirm the dashboard's unsigned-install prompt. Local
folder installs are not signature-gated.

The daemon accepts a local folder, git URL, or module index ID through
`POST /api/v1/modules/install`:

```json
{ "path": "/path/to/module" }
{ "url": "https://github.com/acme/weather", "branch": "main", "allow_unsigned": false }
{ "index_id": "system", "index_version": "" }
```

`GET /api/v1/module-index` returns the index filtered for the daemon's host
platform, module API version, and installed module versions. The dashboard uses
the machine selector: `GET /api/v1/nodes/{node}/module-index` and
`POST /api/v1/nodes/{node}/modules/lifecycle` read installed state and install on
the selected machine, including a Tailscale peer. The hub forwards those requests to
the peer's `/api/v1/peer/module-index` and `/api/v1/peer/modules/lifecycle`
endpoints with its peer token.

Settings → Modules follows the same selector. Enable/disable, permissions,
config, remove, export, sidecar restart and log, and git update/checkpoint use
`/api/v1/nodes/{node}/modules/{id}/...`. A peer receives the matching
`/api/v1/peer/modules/{id}/...` request with the hub's peer token, so module
management does not silently apply to the hub.

A local folder gets a fresh repository on install when it is not already a
checkout. URL installs clone the repository and keep their origin. A same-source
update preserves runtime and host data. A different source starts with fresh
settings, no previous grants and no access to the previous data.

## Develop

```bash
orqella module new ~/Projects/orqella/modules/weather
cd ~/Projects/orqella/modules/weather
# edit module.toml and ui/
orqella module dev .
```

`module new` initializes a repository and commits the scaffold when git is
available. Managed builds create new IDs only. Edits check the original digest
under the install lock and commit against the installed history. Neither an
edit nor a checkpoint changes the last installed upstream digest.

## Update

```bash
orqella module update weather
```

Git updates fast-forward an isolated copy from `origin`. Local edits and
commits require review; committing alone does not make a customization safe
to overwrite. The updated tree must also pass the publisher-signature check;
unsigned updates require `--allow-unsigned` or the dashboard confirmation.

Modules installed from the module index are checked out at the index's pinned
commit or verified archive and use `index:<id>` as their source (a custom
index also records its URL). **Settings → General → Install module** offers
**Update** only for a newer compatible version from the same source.
**Switch source** and **Customized — compare** require individual review.
Fleet bulk updates skip these changes, unfamiliar or unsigned releases and
signer changes. The dashboard checks each preview again before grouping it
for confirmation. Each machine reports its own outcome. An installed version
with a startup error counts as installed; inspect the sidecar log there.
For an unconfirmed write, inspect the inventory and history before retrying.
At the same Git source a change between signing keys, signed and unsigned,
or an unknown baseline keeps data and settings but clears every permission.
See [release review](SIGNING.md#git-installs-and-updates).
An installation with no recorded baseline is
treated as customized until reviewed.

Settings → Modules shows the selected machine's installed modules and the
selected module's remote, branch, short commit, and dirty state.
It exposes **Update from git** and **Checkpoint**. The daemon routes are:

- `POST /api/v1/modules/{id}/update`
- `POST /api/v1/modules/{id}/checkpoint` with `{ "message": "..." }`

## Review, uninstall and recovery

Use **Settings → Modules → History & recovery** on the selected machine.
Disable keeps everything installed. **Uninstall and keep data** removes the
active checkout, settings and grants. It moves `data/` and host storage
(`module-data/<id>.json`) into a private `retained-modules/<id>/<snapshot>/`
under the daemon data directory. A source switch also separates both stores.
Reinstalling or restoring code never automatically attaches retained data.
**Restore data** requires confirming both sources, including when they match.
It retains any current data separately first. **Delete data** permanently
deletes one retained copy, never the active stores.

Five previous code versions per module are kept under
`backups/modules/<id>/<snapshot>/`. These include Git history. Each change
stages and validates the new checkout before stopping the sidecar; failed
data moves or state writes undo the directory swaps. A sidecar startup
failure after publication needs attention; check its log. **Restore code**
does not undo data migrations. Export is code only. Use `orqella backup create`
before updating if you need a full backup including live module data.

With the serving hub selected, use **Settings → General → Install module →
Import a signed ZIP on this hub**. The dashboard accepts up to 64 MiB. The
hub checks the signature and publisher trust, rejects an existing module ID,
and installs only code, with no inherited settings, grants or runtime data.
To update an existing installation, use its reviewed update workflow.

With the daemon running, use `--preview` on `module install` or `module update`
and pass the returned `confirmation` to `--confirm` on the same command. Use
the exact snapshot IDs and sources listed on the target machine:

```bash
orqella module update weather --preview
orqella module update weather --confirm "$DIGEST"
orqella module history
orqella module restore weather "$SNAPSHOT"                     # preview
orqella module restore weather "$SNAPSHOT" --confirm "$DIGEST"
orqella module restore-data weather "$SAVED" --source "$FROM" --target-source "$TO"
orqella module delete-data weather "$SAVED" --source "$FROM"  # permanent
```

The privileged `POST /api/v1/modules/lifecycle` (also under
`/api/v1/nodes/{node}/modules/lifecycle`) accepts a JSON `action`:

- On targets advertising `modules.index.sources`, `index_sources` lists
  `sources` with a `source` selector and display `name`. `index_add` and
  `index_remove` take `index_source` (HTTPS or `git+https://…`) and return
  the refreshed list. `index_catalog` takes the selector as `index_source`;
  `local` is read-only. For machine installs use the returned `source`
  (machine ID and signer) rather than the picker value. Send `index_source`,
  `index_id`, `index_version` and the item's `index_digest` unchanged for
  preview and confirmation. `index_local` is the code metadata read used
  by authenticated peers. Legacy catalog reads still use the default.
- `install` with the install fields above, `update` with `id` and optional
  `allow_unsigned`, or `restore` with `id` and `snapshot`: first send
  `preview: true`, then repeat without preview with `confirmation` from
  `plan.confirmation`. The daemon recomputes the plan under lock and rejects
  stale confirmations. The response includes `module` and `sidecar_error`.
- For a dashboard check target feature `modules.lifecycle.release-review`
  before preview. Send `review_git: true` for Git installs and all updates.
  Git plans include `git_revision`, `publisher` (`signed`, `trusted`, verified
  `public_key` and `fingerprint`, null for unsigned), `git_signer`,
  `previous_signer` and `signer_changed`. Only after individual approval
  send `approve_once` on apply: the exact fingerprint for an unfamiliar
  signer or `"unsigned"` for unsigned code. Omit it for trusted releases.
  Never combine this with `allow_unsigned`. A different machine, daemon restart,
  revision, signing identity, trust status, tree or installation invalidates
  the review. Never retry through `/install` or `/update`.
- Include the selected module's `config_revision` for `remove` and `restore_data`
  to reject intervening reinstallation or settings changes.
- `remove` with `id` retains data, as does `DELETE /api/v1/modules/{id}`.
- `history` returns `code` and `retained` arrays with `id`, `snapshot`,
  `source`, `version` and `at`.
- `restore_data` takes `id`, `snapshot`, `source` and the installed
  `target_source`. `delete_data` takes `id`, `snapshot` and `source`.

## Checkpoint

A checkpoint commits the current module tree to its own repository without
pushing:

```bash
orqella module checkpoint weather "Add hourly forecast"
```

Push the repository with ordinary git tooling when you want to share it. The
daemon does not manage GitHub accounts, repositories, or publish tokens.

## First-party modules

First-party modules live in sibling repositories, for example:

```text
~/Projects/orqella/modules/system
~/Projects/orqella/modules/agent-harness
~/Projects/orqella/modules/vm-lab
~/Projects/orqella/modules/voice-assistant
~/Projects/orqella/modules/terminal
~/Projects/orqella/modules/home-assistant
~/Projects/orqella/modules/workspace-picker
```

They are installed like any other module:

```bash
orqella module install ~/Projects/orqella/modules/system
```

A module only appears in the public index after its repository or release
archive is publicly installable. Private first-party modules remain local-only
until they are published.

The main Orqella repository no longer tracks a `modules/` directory. The
`/modules/` path is ignored so a local checkout cannot silently reintroduce
first-party module source into the daemon repository.

## Migration from a zip or an older install

Old installs that are plain folders are imported into a new repository the first
time the daemon scans them. Existing `data/` is ignored, not deleted. Importing
a signed `.orqella-module.zip` still verifies the publisher signature before the
files are installed into a repository.

## Security notes

- Installing a module is code execution; the sidecar runs as the logged-in
  user. Review permissions before enabling a backend.
- Git hooks from a remote clone are not copied into an install.
- A module repository can be public or private. Private repositories need
  credentials available to git itself, such as an SSH agent or a URL that
  already carries the token; the daemon disables credential helpers and
  terminal prompts.
