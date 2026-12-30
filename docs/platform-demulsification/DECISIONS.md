# Product decisions

## D001 — built-in independent views

**Accepted by the owner, 30 December 2026.**

Independent module and board hosting ships with Orqella and works on a fresh
installation. Opening an app must not require installing Focus or returning to
an optional dashboard product. Reuse useful Focus/Kit mechanics while keeping
alternative interfaces optional.

Implications:

- Core delivers a default trusted Surface Host alongside the control center.
- Clients launch stable destinations, not a selected dashboard's markup.
- Independent views have their own lifecycle and do not depend on Home.
- Scoped standalone authority remains distinct from full control-center access.

## D002 — major-release redesign

**Accepted by the owner, 30 December 2026.**

The epic is part of the first major milestone release. Backward compatibility
with old clients, APIs and interface contracts is not required. Prefer coherent
new contracts over compatibility wrappers and legacy navigation aliases.

This supersedes the original plan's additive-only API requirement, old-client
fallback matrix and mandatory legacy URL compatibility. Version any changed
public contracts honestly, and update all eight repositories together.

Existing user content is still user content: preserve boards, app data,
settings and drafts through deliberate data migration. This decision does not
authorize silently deleting data or bypassing existing permission checks.

## Decisions still needed

- Remembered standalone-access lifetime and renewal policy (before M4).
- Which mobile/PWA transport modes receive the independent-launch promise,
  informed by physical-device experiments.
- Release/distribution actions after implementation and platform acceptance.
