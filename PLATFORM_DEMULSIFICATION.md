# Platform demulsification — Core, Desktop and Shell Kit

Branch: `platform-demulsification` · PR target: `main`

[Program tracker](docs/platform-demulsification/README.md) ·
[Full plan](docs/platform-demulsification/PLAN.md) ·
[Presentation prototype](docs/platform-demulsification/prototype/README.md)

This branch spans research, prototypes, implementation, integration and
completion of the 1.0 experience plan. Initial status: prepared, awaiting the
owner's implementation `/goal`.

## Responsibilities

- M0/P1/P2: instrument real startup/resume and prove independent work views.
- M2: separate normal bootstrap from recovery; coordinate typed session
  outcomes, retained documents and client connection ownership.
- M3: define capability-negotiated destinations and Surface Host contracts;
  move Desktop windows and deep links off the main document's lifetime.
- M4: separate persistent scoped approval from live sessions; support
  independent renewal and explicit revocation/logout semantics.
- M5: module checkpoint hooks, compatibility, migration and platform evidence.

Keep the Core API additive and enforce existing module permissions and origin
boundaries. Shared Kit runtime changes originate here; downstream consumers
update their verified Kit copies and pins together.

## Initial contents

The first commit preserves the existing investigation and presentation-only
prototype, and establishes the cross-repository tracker. Product implementation
will begin with the later goal. Use the full plan's acceptance journeys and
record unavailable physical-platform checks as pending.
