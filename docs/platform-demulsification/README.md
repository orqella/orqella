# Platform demulsification

**Status: active — settings acceptance and initial built-in Surface Host implementation.**

This is the cross-repository home for Orqella's 1.0 experience program.
Use `platform-demulsification` in every participating repository throughout
research, prototyping, development, integration and completion.

- [Complete experience plan](PLAN.md)
- [Interactive presentation prototype and prior validation](prototype/README.md)
- [Repository responsibilities](../../PLATFORM_DEMULSIFICATION.md)
- [Product decisions](DECISIONS.md)
- [Settings migration inventory](SETTINGS_MAP.md)
- [Implementation progress and verification](PROGRESS.md)
- [Built-in Surface Host implementation and remaining work](SURFACE_HOST.md)
- [Browser-owned PWA findings and D006 scope decision](PWA_TRANSPORT_FINDINGS.md)
- [Remembered scoped approval and renewal contract](RENEWAL.md)

## Repository map

All branches start at the fetched `origin/main` on 30 December 2026.
The worktree column is relative to the local multi-repository workspace.

| Area | Repository | Starting commit | Worktree |
| --- | --- | --- | --- |
| Core, Desktop, Shell Kit, built-in Surface Host | [orqella](https://github.com/orqella/orqella/tree/platform-demulsification) | `c8d64c2` | `worktrees/platform-demulsification-core` |
| Dashboard/control center | [orqella-shell](https://github.com/orqella/orqella-shell/tree/platform-demulsification) | `5894ab8` | `worktrees/platform-demulsification-dashboard` |
| Android, iOS, native bridge | [mobile](https://github.com/orqella/mobile/tree/platform-demulsification) | `d3ec3a2` | `worktrees/platform-demulsification-mobile` |
| Optional Focus interface | [orqella-focus](https://github.com/orqella/orqella-focus/tree/platform-demulsification) | `5799b31` | `worktrees/platform-demulsification-focus` |
| Website, Connect | [orqella.io](https://github.com/orqella/orqella.io/tree/platform-demulsification) | `d3c6ef7` | `worktrees/platform-demulsification-website` |
| Files state restoration | [files](https://github.com/orqella/files/tree/platform-demulsification) | `faf32fd` | `worktrees/platform-demulsification-files` |
| Terminal reattachment | [orqella-terminal](https://github.com/orqella/orqella-terminal/tree/platform-demulsification) | `e4975ef` | `worktrees/platform-demulsification-terminal` |
| Conversation drafts/settings | [orqella-agent-harness](https://github.com/orqella/orqella-agent-harness/tree/platform-demulsification) | `2168a93` | `worktrees/platform-demulsification-agent-harness` |

Core owns Desktop and Shell Kit; they are not separate repositories.
Atlas and other modules remain compatibility participants. Add a branch and
draft PR if implementation establishes a concrete change in another repository.

## Draft pull requests

All eight PRs target `main` from `platform-demulsification`. Keep these as the
program's integration/review threads through completion.

| Area | Draft PR |
| --- | --- |
| Core, Desktop, Shell Kit | [orqella#12](https://github.com/orqella/orqella/pull/12) |
| Dashboard | [orqella-shell#2](https://github.com/orqella/orqella-shell/pull/2) |
| Mobile | [mobile#7](https://github.com/orqella/mobile/pull/7) |
| Focus | [orqella-focus#1](https://github.com/orqella/orqella-focus/pull/1) |
| Website / Connect | [orqella.io#5](https://github.com/orqella/orqella.io/pull/5) |
| Files | [files#1](https://github.com/orqella/files/pull/1) |
| Terminal | [orqella-terminal#1](https://github.com/orqella/orqella-terminal/pull/1) |
| Agent Harness | [orqella-agent-harness#1](https://github.com/orqella/orqella-agent-harness/pull/1) |

## Program checklist

- [x] Preserve the research plan and presentation prototype in version control.
- [ ] M0: capture real startup/resume evidence, inventory settings, settle contracts.
- [ ] M1: sidebar settings, small scoped pages, search and form retention.
- [ ] M2: unified launch presentation and retained-view lifecycle.
- [ ] M3: independent browser/desktop app and board views.
- [ ] M4: independently renewable scoped mobile/PWA access.
- [ ] M5: restoration, compatibility, platform validation and completion evidence.

The presentation prototype is an initial P0 artifact, not proof of native
independence or approval of every design decision. Record decisions, experiments,
exact integration pins and platform results here as the program progresses.
Check off milestones only against the acceptance journeys in the full plan.

## Integration baseline

Private-connectivity work is pending in separate draft PRs:
[Core #11](https://github.com/orqella/orqella/pull/11),
[Dashboard #1](https://github.com/orqella/orqella-shell/pull/1),
[Mobile #6](https://github.com/orqella/mobile/pull/6),
[Website #4](https://github.com/orqella/orqella.io/pull/4).
At M0, check their current state and record how their changes will be integrated.
These program branches begin from main rather than importing that entire pending
stack into the initial draft. Preserve its opt-in behavior and platform gates.

M0 check on 30 December: all four remain open drafts. Current heads are Core
`8394e2c`, Dashboard `7e4e129`, Mobile `7df9f26`, Website `b4ffa6e`.

## Handoff

The owner has activated the complete-program `/goal`. Use these worktrees as
the integration branches and stop for major product decisions. Keep the draft
PRs updated with evidence and cross-repository dependencies through completion.
The decisions log supersedes the original plan where requirements have changed.

The original investigation included workspace-only historical reports. The
versioned plan labels those references and links public source contracts
directly. Reproduce source/platform findings during M0 rather than treating
historical prose as current validation.

## Preparation validation

- All new documentation's local links resolve; patch whitespace checks pass.
- Copied prototype JavaScript passes its syntax check. Its prior browser
  results remain documented in the prototype README.
- Dashboard's required baseline checks: syntax passed; 49 tests passed and
  142 skipped because Playwright is unavailable in the new worktree.
- Agent Harness's required baseline checks: 140 backend tests and 6 UI common
  tests passed.
- Native builds, real-authentication renewal and physical-device acceptance
  are subsequent program work, not claims of this documentation seed.
