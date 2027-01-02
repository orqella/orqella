use super::*;
use crate::modules::signing;

const ID: &str = "test.approval";

fn source(root: &Path, version: u32, permissions: &str) {
    std::fs::create_dir_all(root.join("ui")).unwrap();
    std::fs::write(root.join("ui/index.html"), format!("version {version}")).unwrap();
    std::fs::write(root.join("module.toml"), format!(
        "schema=1\nid=\"{ID}\"\nname=\"Approval\"\nversion=\"1.0.{version}\"\nentry=\"ui/index.html\"\npermissions=[{permissions}]\n"
    )).unwrap();
}

fn binding(store: &ModuleStore) -> Option<String> {
    store.approval_id(&store.get(ID).unwrap(), "test-machine")
}

fn trust(paths: &Paths) -> (signing::SigningKey, Vec<crate::config::TrustedKey>) {
    let key = signing::load_or_create_key(paths).unwrap();
    let keys = vec![crate::config::TrustedKey {
        public_key: signing::public_key_hex(&key),
        label: "Disposable publisher".into(),
    }];
    (key, keys)
}

fn publish(store: &ModuleStore, root: &Path, version: u32, label: &str) {
    let change = store
        .prepare_index_tree(
            root,
            false,
            ID,
            &format!("1.0.{version}"),
            &digest_tree(root).unwrap(),
            label,
        )
        .unwrap();
    let plan = store.preview(&change).unwrap();
    store.apply(change, Some(&plan.confirmation)).unwrap();
}

#[tokio::test]
async fn approval_keeps_verified_publisher_updates_but_separates_documents_and_drafts() {
    let home = tempfile::tempdir().unwrap();
    let paths = Paths::from_root(home.path()).unwrap();
    paths.ensure().unwrap();
    let src = tempfile::tempdir().unwrap();
    let (key, keys) = trust(&paths);
    let store = ModuleStore::load(paths.clone()).await.unwrap();
    store.set_trusted_keys(keys.clone());
    source(src.path(), 1, "\"storage\", \"node.info\"");
    signing::sign_tree(src.path(), &key).unwrap();
    publish(&store, src.path(), 1, "index:test.approval");
    let original = binding(&store).unwrap();
    let document = store.get(ID).unwrap();
    let resume = document.resume_id("test-machine");
    let recovery = document.recovery_id("test-machine");
    assert_ne!(
        store.approval_id(&document, "other-machine"),
        Some(original.clone())
    );
    assert!(store.approval_id(&document, "local").is_none());

    source(src.path(), 2, "\"storage\", \"node.info\"");
    signing::sign_tree(src.path(), &key).unwrap();
    publish(&store, src.path(), 2, "index:test.approval");
    assert_eq!(binding(&store).as_ref(), Some(&original));
    let updated = store.get(ID).unwrap();
    assert_ne!(updated.grant_id(""), document.grant_id(""));
    assert_ne!(updated.resume_id("test-machine"), resume);
    assert_ne!(updated.recovery_id("test-machine"), recovery);
    assert!(store.approval_id(&document, "test-machine").is_none());
    drop(store);
    let store = ModuleStore::load(paths.clone()).await.unwrap();
    store.set_trusted_keys(keys);
    assert_eq!(binding(&store).as_ref(), Some(&original));
    // Saving the same authority in another order is not a new grant.
    store
        .set_permissions(ID, vec!["node.info".into(), "storage".into()])
        .unwrap();
    assert_eq!(binding(&store).as_ref(), Some(&original));
    store.set_permissions(ID, vec!["storage".into()]).unwrap();
    assert_ne!(binding(&store).as_ref(), Some(&original));
    store
        .set_permissions(ID, vec!["storage".into(), "node.info".into()])
        .unwrap();
    assert_ne!(binding(&store).as_ref(), Some(&original));
}

#[tokio::test]
async fn approval_rechecks_code_and_trust_and_requires_review_for_new_authority_or_source() {
    let home = tempfile::tempdir().unwrap();
    let paths = Paths::from_root(home.path()).unwrap();
    paths.ensure().unwrap();
    let src = tempfile::tempdir().unwrap();
    let (key, keys) = trust(&paths);
    let store = ModuleStore::load(paths.clone()).await.unwrap();
    store.set_trusted_keys(keys.clone());
    source(src.path(), 1, "\"storage\"");
    signing::sign_tree(src.path(), &key).unwrap();
    publish(&store, src.path(), 1, "index:test.approval");
    let original = binding(&store).unwrap();
    store.set_trusted_keys(vec![]);
    assert!(binding(&store).is_none());
    store.set_trusted_keys(keys);
    let page = paths.module_dir(ID).join("ui/index.html");
    std::fs::write(&page, "local edit").unwrap();
    assert!(binding(&store).is_none());
    // Generated code outside a distribution signature is still checked.
    std::fs::write(&page, "version 1").unwrap();
    let generated = paths.module_dir(ID).join("target");
    std::fs::create_dir(&generated).unwrap();
    std::fs::write(generated.join("bundle.js"), "generated").unwrap();
    assert!(binding(&store).is_none());

    source(src.path(), 2, "\"storage\", \"media.record\"");
    signing::sign_tree(src.path(), &key).unwrap();
    publish(&store, src.path(), 2, "index:test.approval");
    let widened = binding(&store).unwrap();
    assert_ne!(widened, original);
    // No inherited approval even when the newly declared permission is pending.
    assert!(!store.get(ID).unwrap().grants("media.record"));
    source(src.path(), 3, "\"storage\"");
    signing::sign_tree(src.path(), &key).unwrap();
    publish(&store, src.path(), 3, "index:test.approval");
    let reduced = binding(&store).unwrap();
    assert_ne!(reduced, original);
    assert_ne!(reduced, widened);
    publish(&store, src.path(), 3, "index:test.approval@another-source");
    assert_ne!(binding(&store).as_ref(), Some(&reduced));
}

#[tokio::test]
async fn approval_requires_review_for_unsigned_local_updates_reinstallation_and_restore() {
    let home = tempfile::tempdir().unwrap();
    let paths = Paths::from_root(home.path()).unwrap();
    paths.ensure().unwrap();
    let src = tempfile::tempdir().unwrap();
    source(src.path(), 1, "\"storage\"");
    let store = ModuleStore::load(paths.clone()).await.unwrap();
    store.install_from_path(src.path()).unwrap();
    let original = binding(&store).unwrap();
    drop(store);
    let store = ModuleStore::load(paths.clone()).await.unwrap();
    assert_eq!(binding(&store).as_ref(), Some(&original));
    source(src.path(), 2, "\"storage\"");
    store.install_from_path(src.path()).unwrap();
    let changed = binding(&store).unwrap();
    assert_ne!(changed, original);
    store.set_enabled(ID, false).unwrap();
    assert!(binding(&store).is_none());
    store.set_enabled(ID, true).unwrap();
    let enabled = binding(&store).unwrap();
    assert_ne!(enabled, changed);
    drop(store);
    // Out-of-band code changes are noticed on startup and cannot regain the
    // old approval merely by restoring the old bytes in another restart.
    let page = paths.module_dir(ID).join("ui/index.html");
    std::fs::write(&page, "manual edit").unwrap();
    let store = ModuleStore::load(paths.clone()).await.unwrap();
    assert_ne!(binding(&store).as_ref(), Some(&enabled));
    drop(store);
    std::fs::write(&page, "version 2").unwrap();
    let store = ModuleStore::load(paths.clone()).await.unwrap();
    assert_ne!(binding(&store).as_ref(), Some(&enabled));
    let before_restore = binding(&store).unwrap();
    drop(store);
    reconcile_restored_grants(&paths.state_file, &paths.modules_dir).unwrap();
    let store = ModuleStore::load(paths.clone()).await.unwrap();
    assert_ne!(binding(&store).as_ref(), Some(&before_restore));
    let before_remove = binding(&store).unwrap();
    store.remove(ID).unwrap();
    store.install_from_path(src.path()).unwrap();
    assert_ne!(binding(&store).as_ref(), Some(&before_remove));
}

#[tokio::test]
async fn approval_does_not_extend_single_release_or_local_signature_trust_to_updates() {
    let home = tempfile::tempdir().unwrap();
    let paths = Paths::from_root(home.path()).unwrap();
    paths.ensure().unwrap();
    let src = tempfile::tempdir().unwrap();
    let (key, keys) = trust(&paths);
    let store = ModuleStore::load(paths.clone()).await.unwrap();
    source(src.path(), 1, "");
    signing::sign_tree(src.path(), &key).unwrap();
    publish(&store, src.path(), 1, "index:test.approval");
    let untrusted = binding(&store).unwrap();
    source(src.path(), 2, "");
    signing::sign_tree(src.path(), &key).unwrap();
    publish(&store, src.path(), 2, "index:test.approval");
    assert_ne!(binding(&store).as_ref(), Some(&untrusted));
    // A verified but untrusted release never opts into future publisher updates.
    store.set_trusted_keys(keys);
    publish(&store, src.path(), 2, "index:test.approval");
    let trusted = binding(&store).unwrap();
    assert_ne!(trusted, untrusted);
    let other_home = tempfile::tempdir().unwrap();
    let other_paths = Paths::from_root(other_home.path()).unwrap();
    other_paths.ensure().unwrap();
    let (other_key, mut keys) = trust(&other_paths);
    keys.push(crate::config::TrustedKey {
        public_key: signing::public_key_hex(&key),
        label: "First publisher".into(),
    });
    store.set_trusted_keys(keys);
    source(src.path(), 3, "");
    signing::sign_tree(src.path(), &other_key).unwrap();
    publish(&store, src.path(), 3, "index:test.approval");
    assert_ne!(binding(&store).as_ref(), Some(&trusted));
    let local = store.prepare_local(src.path()).unwrap();
    let plan = store.preview(&local).unwrap();
    store.apply(local, Some(&plan.confirmation)).unwrap();
    let local_signed = binding(&store).unwrap();
    source(src.path(), 4, "");
    signing::sign_tree(src.path(), &other_key).unwrap();
    store.install_from_path(src.path()).unwrap();
    assert_ne!(binding(&store).as_ref(), Some(&local_signed));
}
