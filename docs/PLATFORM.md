# Choose what to build

| Goal | Start here | Authority | Try it and recover |
| --- | --- | --- | --- |
| Arrange existing cards | [Board](https://orqella.io/docs/#/guides/dashboard) | Shared hub layout, existing grants | Create a test board and add System. Remove the test board when done. Export a recipe before changing an existing board. |
| Change colors or typography | [Theme](THEME.md) | Applied to clients following this hub | Preview Daybreak on this device. Keep the old selection or apply it again. Back up any personal override separately. |
| Add a tool | [Module](MODULE_AGENT.md) | Isolated UI and declared host calls; a [helper](HELPERS.md) can run local code | Try the card below. Disable the app or withdraw the grant in Settings. |
| Expose an existing web UI | [App mount and launcher](HOST_API.md) | The hub proxies the configured service. Launch, mount management and the service login are distinct. | Try [Home Assistant](https://github.com/orqella/orqella-home-assistant) with an existing mount. Revoke launcher access and remove the dedicated mount separately. |
| Replace navigation | [Shell and Atlas example](shell/AUTHOR.md) | Full dashboard authority, including other modules | Use a disposable hub and **Use once**. Return via `/__orqella/recovery` and choose the embedded UI. |

## Preview trusted local source

Use a CLI whose `module check --help` lists these options. Get Node, Chromium
and Playwright locally. Set `PLAYWRIGHT_MODULE` to the absolute path of your
trusted Playwright `index.mjs` and `CHROMIUM_PATH` to the Chromium executable.
Keep both outside the module. From an empty working directory:

```sh
orqella module new sample --surface both
orqella module check sample
orqella module check sample --interactions
orqella module check sample --preview
```

Use `--surface card` for just a card. Add `settings = "ui/settings.html"` at
the top level of `module.toml` and create that file to test custom settings.
The first check validates files and reports helper platform support. A helper
can still lack a runtime or grant. The browser checks render each declared
surface at 320 CSS pixels with a long computer name. In preview use Alt+1
through Alt+7 for denied grants, slow response, empty data, offline, return,
restricted icon and changed installation. Close all preview tabs to exit.

This runs the module's UI code in a fresh browser with intercepted local
assets, simulated host calls and no hub login or helper. Use only code you
trust. The fixture implements a subset of host calls. Its installation marker
is synthetic; a real host can retire the entire frame. Findings are heuristics:
inspect slow pages by hand, test keyboard and screen reader use, then verify
real permissions, restart and device support in a separate portable
`ORQELLA_HOME`. `module dev` installs into a running hub.

### Reproduce and fix a failure

Put this in the sample settings file:

```html
<button></button><button>Download</button>
<label style="display:block;width:30px">instances.export:disk.summary.v1</label>
<div class="spinner">Loading…</div>
```

`--interactions` exits unsuccessfully: unnamed control, restricted download,
overflow and persistent loading. Replace the file with this empty state:

```html
<p>No files available.</p><button aria-label="Refresh">↻</button>
```

Run the same check again. Expect zero findings on the scaffold. For real
data wire Refresh to a read, wrap long labels, end loading on errors and show
download only when the host and grants permit it. An entirely empty `<main>`
also fails. See `tests/module-interactions.mjs`.

## Compatibility exercise

Run the [packaged Atlas commands](shell/AUTHOR.md#test-the-same-bytes).
The December source build passed the nine requested profiles on Linux x86-64
in Chromium 159 with a second portable hub. That includes actual page, card,
settings, remote, handoff, board, Build and administration workflows.
Shared-origin Connect and physical WebViews need their own tests.

With the same environment, run `node --test kit/conformance/session.test.mjs`.
The availability example uses an adapter 1 Android fixture missing optional
fullscreen and verified handoff operations. It checks the adapter, advertised
features, exact target and current grants using reads only. Unknown peer
support stays unknown. In the Core source tree, set `ORQELLA_TEST_DAEMON`
to the absolute binary path, unset `ORQELLA_TEST_WEB` and run
`node --test tests/module-development.mjs`. The older embedded Dashboard
0.8.2 still opens the page; use **Edit → Cards** for card placement. With
the updated Dashboard, `/?card=sample` can locate the card. Treat these
versions as test observations. Check capabilities before offering an action.
