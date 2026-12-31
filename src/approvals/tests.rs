use super::*;

fn scope() -> Scope {
    Scope {
        owner: Owner {
            principal: [7; 32],
            device: Uuid::new_v4(),
            transport: Transport::Tailnet {
                node: "device-node".into(),
            },
        },
        target: Target {
            machine: "hub-machine".into(),
            transport: Transport::Local,
        },
        resource: Resource::Module {
            id: "editor".into(),
            approval: "a".repeat(64),
        },
    }
}

#[tokio::test]
async fn remembers_across_restart_but_rebuilds_live_leases_and_never_exposes_credentials() {
    let root = tempfile::tempdir().unwrap();
    let store = ApprovalStore::open(root.path(), "hub-machine").unwrap();
    let scope = scope();
    let credential = ApprovalStore::new_credential();
    let action = Uuid::new_v4();
    let receipt = store
        .remember(action, scope.clone(), "Editor".into(), &credential)
        .unwrap();
    let lease = store.renew(receipt, &credential, &scope).unwrap().unwrap();
    assert!(lease.valid());
    assert_eq!(
        store
            .remember(action, scope.clone(), "Renamed".into(), &credential)
            .unwrap(),
        receipt
    );
    assert_eq!(store.list().unwrap().len(), 1);
    let view = serde_json::to_string(&store.list().unwrap()).unwrap();
    let disk = std::fs::read_to_string(root.path().join(FILE)).unwrap();
    assert!(!view.contains(&credential));
    assert!(!view.contains(&hash(&credential)));
    assert!(!disk.contains(&credential));
    assert!(disk.contains(&hash(&credential)));
    assert!(ApprovalStore::open(root.path(), "hub-machine").is_err());
    drop(store);
    assert!(!lease.valid());
    tokio::time::timeout(Duration::from_secs(1), lease.revoked())
        .await
        .unwrap();
    let store = ApprovalStore::open(root.path(), "hub-machine").unwrap();
    assert!(
        store
            .renew(receipt, &credential, &scope)
            .unwrap()
            .unwrap()
            .valid()
    );
    assert_eq!(
        store
            .remember(action, scope.clone(), "Editor".into(), &credential)
            .unwrap(),
        receipt
    );
    let mut lease = store.renew(receipt, &credential, &scope).unwrap().unwrap();
    lease.expires = Instant::now();
    assert!(!lease.valid());
    // Expiry retires only a view; it does not expire remembered authority.
    assert!(
        store
            .renew(receipt, &credential, &scope)
            .unwrap()
            .unwrap()
            .valid()
    );
}

#[test]
fn fresh_identity_scope_and_generation_must_all_match() {
    let root = tempfile::tempdir().unwrap();
    let store = ApprovalStore::open(root.path(), "hub-machine").unwrap();
    let scope = scope();
    let credential = ApprovalStore::new_credential();
    let receipt = store
        .remember(Uuid::new_v4(), scope.clone(), "".into(), &credential)
        .unwrap();
    assert!(
        store
            .renew(receipt, &ApprovalStore::new_credential(), &scope)
            .unwrap()
            .is_none()
    );
    let mut changed = scope.clone();
    changed.owner.principal = [8; 32];
    assert!(
        store
            .renew(receipt, &credential, &changed)
            .unwrap()
            .is_none()
    );
    changed = scope.clone();
    changed.owner.device = Uuid::new_v4();
    assert!(
        store
            .renew(receipt, &credential, &changed)
            .unwrap()
            .is_none()
    );
    changed = scope.clone();
    changed.owner.transport = Transport::Tailnet {
        node: "replacement-node".into(),
    };
    assert!(
        store
            .renew(receipt, &credential, &changed)
            .unwrap()
            .is_none()
    );
    changed = scope.clone();
    changed.target.machine = "replacement-machine".into();
    assert!(
        store
            .renew(receipt, &credential, &changed)
            .unwrap()
            .is_none()
    );
    changed = scope.clone();
    changed.target.transport = Transport::Tailnet {
        node: "remote-node".into(),
    };
    assert!(
        store
            .renew(receipt, &credential, &changed)
            .unwrap()
            .is_none()
    );
    changed = scope.clone();
    changed.resource = Resource::Module {
        id: "editor".into(),
        approval: "b".repeat(64),
    };
    assert!(
        store
            .renew(receipt, &credential, &changed)
            .unwrap()
            .is_none()
    );
    changed.resource = Resource::App {
        mount: "editor".into(),
        binding: "a".repeat(64),
    };
    assert!(
        store
            .renew(receipt, &credential, &changed)
            .unwrap()
            .is_none()
    );
    let mut stale = receipt;
    stale.generation = Uuid::new_v4();
    assert!(!store.revoke(stale).unwrap());
    assert!(store.renew(stale, &credential, &scope).unwrap().is_none());
    stale = receipt;
    stale.installation = Uuid::new_v4();
    assert!(store.renew(stale, &credential, &scope).unwrap().is_none());
    assert!(
        store
            .renew(receipt, &credential, &scope)
            .unwrap()
            .unwrap()
            .valid()
    );
}

#[tokio::test]
async fn revocation_is_durable_and_reapproval_cannot_revive_a_previous_lease_or_action() {
    let root = tempfile::tempdir().unwrap();
    let store = ApprovalStore::open(root.path(), "hub-machine").unwrap();
    let scope = scope();
    let credential = ApprovalStore::new_credential();
    let receipt = store
        .remember(Uuid::new_v4(), scope.clone(), "".into(), &credential)
        .unwrap();
    let lease = store.renew(receipt, &credential, &scope).unwrap().unwrap();
    assert!(store.revoke(receipt).unwrap());
    assert!(store.revoke(receipt).unwrap());
    assert!(!lease.valid());
    tokio::time::timeout(Duration::from_secs(1), lease.revoked())
        .await
        .unwrap();
    assert!(
        store
            .remember(receipt.action, scope.clone(), "".into(), &credential)
            .is_err()
    );
    // A fresh review also needs a fresh secret, not the revoked credential.
    assert!(
        store
            .remember(Uuid::new_v4(), scope.clone(), "".into(), &credential)
            .is_err()
    );
    let next_credential = ApprovalStore::new_credential();
    let next = store
        .remember(Uuid::new_v4(), scope.clone(), "".into(), &next_credential)
        .unwrap();
    assert_ne!(next.generation, receipt.generation);
    drop(store);
    let store = ApprovalStore::open(root.path(), "hub-machine").unwrap();
    assert!(store.renew(receipt, &credential, &scope).unwrap().is_none());
    assert!(
        store
            .renew(next, &next_credential, &scope)
            .unwrap()
            .unwrap()
            .valid()
    );
}

#[test]
fn quota_refusal_preserves_existing_approvals_and_revocation_frees_active_capacity() {
    let root = tempfile::tempdir().unwrap();
    let store = ApprovalStore::open(root.path(), "hub-machine").unwrap();
    let scope = scope();
    let credential = ApprovalStore::new_credential();
    let first = store
        .remember(Uuid::new_v4(), scope.clone(), "".into(), &credential)
        .unwrap();
    // Populate the capacity boundary in one transaction rather than hundreds
    // of fsyncs. Exercise public mutation and renewal at that boundary.
    {
        let mut state = store.state.lock().unwrap();
        let original = state.data.records[0].clone();
        for _ in 1..MAX_ACTIVE {
            let mut record = original.clone();
            record.approval.receipt.id = Uuid::new_v4();
            record.approval.receipt.generation = Uuid::new_v4();
            record.approval.receipt.action = Uuid::new_v4();
            record.credential_hash = hash(&ApprovalStore::new_credential());
            state.data.records.push(record);
        }
        state.data.save(&store.path).unwrap();
        state.activate();
    }
    let lease = store.renew(first, &credential, &scope).unwrap().unwrap();
    let before = std::fs::read(&store.path).unwrap();
    assert!(
        store
            .remember(
                Uuid::new_v4(),
                scope.clone(),
                "".into(),
                &ApprovalStore::new_credential()
            )
            .is_err()
    );
    assert_eq!(std::fs::read(&store.path).unwrap(), before);
    assert!(lease.valid());
    assert_eq!(store.list().unwrap().len(), MAX_ACTIVE);
    store.revoke(first).unwrap();
    store
        .remember(
            Uuid::new_v4(),
            scope,
            "".into(),
            &ApprovalStore::new_credential(),
        )
        .unwrap();
    assert_eq!(store.list().unwrap().len(), MAX_ACTIVE + 1);
}

#[test]
fn failed_revocation_stops_live_access_and_an_explicit_retry_persists_denial() {
    let root = tempfile::tempdir().unwrap();
    let store = ApprovalStore::open(root.path(), "hub-machine").unwrap();
    let scope = scope();
    let credential = ApprovalStore::new_credential();
    let receipt = store
        .remember(Uuid::new_v4(), scope.clone(), "".into(), &credential)
        .unwrap();
    let lease = store.renew(receipt, &credential, &scope).unwrap().unwrap();
    // A directory at the destination reliably refuses atomic replacement,
    // including on builders whose effective user can ignore file modes.
    let retained = root.path().join("retained.json");
    std::fs::rename(&store.path, &retained).unwrap();
    std::fs::create_dir(&store.path).unwrap();
    assert!(store.revoke(receipt).is_err());
    assert!(!lease.valid());
    assert!(store.list().is_err());
    assert!(store.renew(receipt, &credential, &scope).is_err());
    std::fs::remove_dir(&store.path).unwrap();
    std::fs::rename(&retained, &store.path).unwrap();
    assert!(store.revoke(receipt).unwrap());
    assert!(!lease.valid());
    drop(store);
    let store = ApprovalStore::open(root.path(), "hub-machine").unwrap();
    assert!(store.renew(receipt, &credential, &scope).unwrap().is_none());
    assert!(store.list().unwrap()[0].revoked_at.is_some());
}

#[test]
fn malformed_or_foreign_storage_is_never_replaced_with_an_empty_store() {
    for contents in ["{".to_owned(), r#"{"version":2}"#.into()] {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(FILE);
        std::fs::write(&path, &contents).unwrap();
        assert!(ApprovalStore::open(root.path(), "hub-machine").is_err());
        assert_eq!(std::fs::read_to_string(path).unwrap(), contents);
    }
    let root = tempfile::tempdir().unwrap();
    let store = ApprovalStore::open(root.path(), "hub-machine").unwrap();
    drop(store);
    let original = std::fs::read(root.path().join(FILE)).unwrap();
    assert!(ApprovalStore::open(root.path(), "different-hub").is_err());
    assert_eq!(std::fs::read(root.path().join(FILE)).unwrap(), original);
    let mut data: Data = serde_json::from_slice(&original).unwrap();
    data.version = 2;
    let bytes = serde_json::to_vec(&data).unwrap();
    std::fs::write(root.path().join(FILE), &bytes).unwrap();
    assert!(ApprovalStore::open(root.path(), "hub-machine").is_err());
    assert_eq!(std::fs::read(root.path().join(FILE)).unwrap(), bytes);
}

#[test]
fn boards_bind_exact_card_membership_and_app_mounts_bind_reviewed_authority() {
    let root = tempfile::tempdir().unwrap();
    let store = ApprovalStore::open(root.path(), "hub-machine").unwrap();
    let mut scope = scope();
    let card = Card {
        target: scope.target.clone(),
        module: "editor".into(),
        approval: "a".repeat(64),
    };
    scope.resource = Resource::Board {
        id: "work".into(),
        epoch: Uuid::new_v4(),
        cards: vec![card.clone()],
    };
    let credential = ApprovalStore::new_credential();
    let receipt = store
        .remember(Uuid::new_v4(), scope.clone(), "Work".into(), &credential)
        .unwrap();
    let mut changed = scope.clone();
    if let Resource::Board { cards, .. } = &mut changed.resource {
        cards.push(Card {
            module: "other".into(),
            ..card
        });
    }
    assert!(
        store
            .renew(receipt, &credential, &changed)
            .unwrap()
            .is_none()
    );
    scope.resource = Resource::App {
        mount: "editor".into(),
        binding: "b".repeat(64),
    };
    let credential = ApprovalStore::new_credential();
    let receipt = store
        .remember(Uuid::new_v4(), scope.clone(), "App".into(), &credential)
        .unwrap();
    scope.resource = Resource::App {
        mount: "editor".into(),
        binding: "c".repeat(64),
    };
    assert!(store.renew(receipt, &credential, &scope).unwrap().is_none());
}

#[cfg(unix)]
#[test]
fn store_is_private_and_rejects_linked_state() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = tempfile::tempdir().unwrap();
    let store = ApprovalStore::open(root.path(), "hub-machine").unwrap();
    let path = store.path.clone();
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    drop(store);
    let other = root.path().join("other.json");
    std::fs::rename(&path, &other).unwrap();
    symlink(&other, &path).unwrap();
    assert!(ApprovalStore::open(root.path(), "hub-machine").is_err());
    assert!(other.is_file());
}

#[test]
fn failed_enrollment_preserves_prior_records_and_cannot_report_success() {
    let root = tempfile::tempdir().unwrap();
    let store = ApprovalStore::open(root.path(), "hub-machine").unwrap();
    let scope = scope();
    let credential = ApprovalStore::new_credential();
    let receipt = store
        .remember(Uuid::new_v4(), scope.clone(), "".into(), &credential)
        .unwrap();
    let before = std::fs::read(&store.path).unwrap();
    let retained = root.path().join("retained.json");
    std::fs::rename(&store.path, &retained).unwrap();
    std::fs::create_dir(&store.path).unwrap();
    assert!(
        store
            .remember(
                Uuid::new_v4(),
                scope.clone(),
                "".into(),
                &ApprovalStore::new_credential()
            )
            .is_err()
    );
    assert!(store.list().is_err());
    assert_eq!(std::fs::read(&retained).unwrap(), before);
    std::fs::remove_dir(&store.path).unwrap();
    std::fs::rename(&retained, &store.path).unwrap();
    drop(store);
    let store = ApprovalStore::open(root.path(), "hub-machine").unwrap();
    assert_eq!(store.list().unwrap().len(), 1);
    assert!(
        store
            .renew(receipt, &credential, &scope)
            .unwrap()
            .unwrap()
            .valid()
    );
}

#[test]
fn simultaneous_commits_reconcile_one_action_and_conflicting_actions_cannot_reuse_its_secret() {
    let root = tempfile::tempdir().unwrap();
    let store = ApprovalStore::open(root.path(), "hub-machine").unwrap();
    let scope = scope();
    let credential = ApprovalStore::new_credential();
    let action = Uuid::new_v4();
    let receipts = std::thread::scope(|threads| {
        let jobs: Vec<_> = (0..8)
            .map(|_| {
                threads.spawn(|| {
                    store
                        .remember(action, scope.clone(), "".into(), &credential)
                        .unwrap()
                })
            })
            .collect();
        jobs.into_iter()
            .map(|job| job.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert!(receipts.iter().all(|receipt| receipt == &receipts[0]));
    assert_eq!(store.list().unwrap().len(), 1);
    assert!(
        store
            .remember(Uuid::new_v4(), scope, "".into(), &credential)
            .is_err()
    );
    assert_eq!(store.list().unwrap().len(), 1);
}

#[test]
fn board_reordering_preserves_reviewed_membership_without_adopting_new_cards() {
    let root = tempfile::tempdir().unwrap();
    let store = ApprovalStore::open(root.path(), "hub-machine").unwrap();
    let mut scope = scope();
    let cards = ["z-last", "a-first"]
        .map(|module| Card {
            target: scope.target.clone(),
            module: module.into(),
            approval: "a".repeat(64),
        })
        .to_vec();
    scope.resource = Resource::Board {
        id: "work".into(),
        epoch: Uuid::new_v4(),
        cards,
    };
    let credential = ApprovalStore::new_credential();
    let receipt = store
        .remember(Uuid::new_v4(), scope.clone(), "".into(), &credential)
        .unwrap();
    if let Resource::Board { cards, .. } = &mut scope.resource {
        cards.reverse();
    }
    assert!(
        store
            .renew(receipt, &credential, &scope)
            .unwrap()
            .unwrap()
            .valid()
    );
    assert_eq!(
        store
            .remember(receipt.action, scope.clone(), "".into(), &credential)
            .unwrap(),
        receipt
    );
    if let Resource::Board { cards, .. } = &mut scope.resource {
        cards[0].approval = "b".repeat(64);
    }
    assert!(store.renew(receipt, &credential, &scope).unwrap().is_none());
}

#[tokio::test]
async fn damaged_approvals_pause_only_remembered_access_and_preserve_the_damaged_file() {
    use crate::config::{Config, Paths};
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::from_root(root.path()).unwrap();
    paths.ensure().unwrap();
    let path = paths.data_dir.join(FILE);
    std::fs::write(&path, "{").unwrap();
    let state = crate::state::AppState::new(paths, Config::default())
        .await
        .unwrap();
    assert!(state.approvals.is_none());
    assert!(state.session_valid(&state.issue_session(None)));
    assert_eq!(std::fs::read_to_string(path).unwrap(), "{");
}

#[test]
fn backup_restore_preserves_local_denials_and_never_transfers_authority_to_a_fresh_hub() {
    use crate::backup::{create_backup, restore_backup};
    use crate::config::{Config, Paths};
    let root = tempfile::tempdir().unwrap();
    let source = Paths::from_root(&root.path().join("source")).unwrap();
    let target = Paths::from_root(&root.path().join("target")).unwrap();
    let fresh = Paths::from_root(&root.path().join("fresh")).unwrap();
    for paths in [&source, &target, &fresh] {
        paths.ensure().unwrap();
        Config {
            machine_id: "hub-machine".into(),
            ..Config::default()
        }
        .save(paths)
        .unwrap();
    }
    let scope = scope();
    let credential = ApprovalStore::new_credential();
    let store = ApprovalStore::open(&source.data_dir, "hub-machine").unwrap();
    let receipt = store
        .remember(Uuid::new_v4(), scope.clone(), "".into(), &credential)
        .unwrap();
    let archive = root.path().join("content.zip");
    create_backup(&source, &archive).unwrap();
    let mut zip = zip::ZipArchive::new(std::fs::File::open(&archive).unwrap()).unwrap();
    assert!(zip.by_name(FILE).is_err());
    assert!(zip.by_name("scoped-approvals.lock").is_err());
    drop(zip);
    let target_store = ApprovalStore::open(&target.data_dir, "hub-machine").unwrap();
    let local_credential = ApprovalStore::new_credential();
    let local = target_store
        .remember(Uuid::new_v4(), scope.clone(), "".into(), &local_credential)
        .unwrap();
    target_store.revoke(local).unwrap();
    let denied = std::fs::read(&target_store.path).unwrap();
    drop(target_store);
    restore_backup(&target, &archive).unwrap();
    assert_eq!(std::fs::read(target.data_dir.join(FILE)).unwrap(), denied);
    let target_store = ApprovalStore::open(&target.data_dir, "hub-machine").unwrap();
    assert!(
        target_store
            .renew(local, &local_credential, &scope)
            .unwrap()
            .is_none()
    );
    assert!(
        target_store
            .renew(receipt, &credential, &scope)
            .unwrap()
            .is_none()
    );
    restore_backup(&fresh, &archive).unwrap();
    let fresh_store = ApprovalStore::open(&fresh.data_dir, "hub-machine").unwrap();
    assert!(fresh_store.list().unwrap().is_empty());
    assert!(
        fresh_store
            .renew(receipt, &credential, &scope)
            .unwrap()
            .is_none()
    );
}
