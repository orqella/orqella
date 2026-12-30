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

## D003 — remembered standalone approval lasts until revoked

**Accepted by the owner, 30 December 2026.**

An explicitly remembered device/app or device/board approval has no inactivity
expiry. Live sessions remain short-lived and are revalidated. Ordinary expiry
and hub restart renew without opening Home, provided the approval, identity,
reviewed scope and independently usable transport remain valid.

Explicit disconnect, owner revocation and relevant identity/permission changes
stop renewal or require fresh review. Closing a window is not revocation.
Application-owned sign-out remains separate from Orqella approval.

## Decisions still needed

- Which mobile/PWA transport modes receive the independent-launch promise,
  informed by physical-device experiments.
- Release/distribution actions after implementation and platform acceptance.
