# Connect browser fixture · suite 1

Use this snapshot with the `connect-shared-origin` profile of Shell Kit
0.1.11. From this directory in the reviewed core revision:

```sh
sha256sum --strict -c SHA256SUMS
export ORQELLA_CONNECT_SITE="$PWD"
```

The runner serves these files on loopback with two disposable hubs. It
supplies its own `transport.js` and `vendor/pkg.js`. This checks the actual
controller, adapter and service worker, not live Tailscale or a deployed
site. Do not deploy this directory.

`SOURCE` identifies the website revision. The browser files are unmodified
exports under the accompanying LICENSE and NOTICE. The snapshot is independent
of the daemon and kit pins. Pin its full core commit and check `SOURCE`
against the Connect revision selected for the dashboard.

To refresh, review the browser file list in `tests/connect-fixture.sh`,
run `bash tests/connect-fixture.sh WEBSITE_CHECKOUT FULL_COMMIT EMPTY_OUTPUT`
from core, and compare the output to this directory (excluding this README).
Review changes before updating the snapshot and consumer pins. Re-run each
product's Connect checks on its final archive.
