# 1.0 experience prototype

Companion to [the implementation plan](../PLAN.md).

Open `index.html` in a browser. It uses plain HTML/CSS/JavaScript and local
assets only. No dependencies, hub access, authentication or production writes.

## Try it

1. Open **Settings**. Navigate the sidebar; search for “theme”, “permissions”,
   “fleet” or “hashes”. Browser Back returns to the previous page.
2. Choose **Appearance → Daybreak** to preview a light palette.
3. At a phone width, **‹ Settings** opens the settings index. A selected page
   uses the full width.
4. Open **Home → Files** and **Overview**. Each is an ordinary new tab with a
   stable sample URL. Closing Home does not close either tab.
5. Type a draft. Select **3-second interruption**. The same editor stays
   mounted and editable; sample Save is paused until the simulation ends.
6. Try **Session expired** and sign in in place, then **Access revoked**.
   The latter deliberately has no automatic sign-in/recovery button.
7. **Cold launch** previews one opening canvas without intermediary messages.

All states and numbers are samples. Drafts and setting changes live only in
memory and disappear on reload. The cold-launch delay is a presentation
simulation, not a performance measurement. The editor is a stand-in, not the
Files module. These tabs do not prove native, authenticated or PWA independence.

## Validation

Checked on 30 December 2026:

| Check | Result |
|---|---|
| JavaScript syntax (`node --check app.js`) | Passed |
| Sidebar navigation, browser Back, search aliases and light-theme preview | Passed in Chromium |
| Phone settings index → page → Back | Passed at 390 px |
| All 12 settings/detail destinations at 320, 390, 700 and 1280 px | 48 cases; no document horizontal overflow |
| Open sample Files + board, close Home, then close Files | Both drafts survived Home closing; the board survived Files closing |
| New app tab has no opener dependency | `window.opener === null` |
| Simulated interruption | Same editor node and draft retained; Save paused; zero submissions |
| Simulated expiration / sign-in | Draft retained in the same document |
| Simulated revocation | Work area concealed; no automatic sign-in offered |
| Fresh standalone/lifecycle and responsive runs | No JavaScript page errors |
| Local Markdown links | All 12 resolved when checked |

The initial combined check used the wrong viewport setup for its phone page.
The corrected phone run and a separate complete standalone-view run passed.
These are prototype interaction checks, not production lifecycle tests.

Screenshots: [desktop](desktop.png) · [phone-width](mobile.png).
Physical-device, screen-reader, real-authentication and transport tests remain
in the implementation plan.

The in-app workspace-file preview was unavailable in this session. For browser
review, the prototype was served at `http://127.0.0.1:18379/` using a loopback-only
static server restricted to this directory.
