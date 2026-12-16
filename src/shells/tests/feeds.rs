//! Exercise the actual static HTTPS protocol. The temporary certificate is
//! trusted only by this test's client, never by the daemon or host.
use super::*;
use std::fs;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use store::{Change, Registry};

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start(root: &Path) -> (Server, String, FeedClients) {
    let mut server = Server(
        Command::new("python3")
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/shell-feed.py"))
            .current_dir(root)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let url = BufReader::new(server.0.stdout.take().unwrap())
        .lines()
        .next()
        .unwrap()
        .unwrap();
    let certificate =
        reqwest::Certificate::from_pem(&fs::read(root.join("cert.pem")).unwrap()).unwrap();
    let direct = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .add_root_certificate(certificate)
        .build()
        .unwrap();
    (
        server,
        url,
        FeedClients {
            direct,
            github: reqwest::Client::new(),
        },
    )
}

fn index(root: &Path, versions: &[&str]) {
    fs::create_dir_all(root).unwrap();
    fs::write(
        root.join("index.json"),
        json!({"versions": versions}).to_string(),
    )
    .unwrap();
}

fn release(root: &Path, key: &SigningKey, version: &str, script: &str, compatible: bool) {
    let source = bundle(version, script, PAGE);
    let mut manifest = read_manifest(source.path()).unwrap();
    if !compatible {
        manifest.api_min = "2".into();
        manifest.api_max = "3".into();
    }
    let bytes = serde_json::to_vec(&manifest).unwrap();
    let signature = sign_manifest(&bytes, key, &format!("version:{version}"));
    let folder = root.join(format!("shell-v{version}"));
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join(UPDATE_MANIFEST), &bytes).unwrap();
    fs::write(folder.join(UPDATE_SIGNATURE), signature).unwrap();
    let archive = tar_gz(&[
        ("manifest.json", &bytes),
        ("web/index.html", PAGE.as_bytes()),
        ("web/js/main.js", script.as_bytes()),
    ]);
    let version = Version::parse(version).unwrap();
    fs::write(
        folder.join(checksum_name(&version)),
        hex::encode(Sha256::digest(&archive)),
    )
    .unwrap();
    fs::write(folder.join(archive_name(&version)), archive).unwrap();
}

fn change(paths: &Paths, action: Change) -> Registry {
    store::change(paths, Registry::read(paths).unwrap().revision, action).unwrap()
}

// Routine runs use two independent publishers of the same product. The
// release rehearsal supplies the exact packaged pair and detached proofs.
#[tokio::test]
async fn signed_pair_survives_feed_outage_switch_and_offline_restore() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path();
    let paths = test_paths(root);
    paths.ensure().unwrap();
    fs::write(&paths.config_file, "config_version = 3\n").unwrap();
    let (server, url, feeds) = start(root);
    let supplied = std::env::var_os("ORQELLA_TEST_RELEASE_PAIR");
    let mut channels = Vec::new();
    for (name, id, seed) in [
        ("official", OFFICIAL, 11),
        ("atlas", "io.orqella.examples.atlas", 12),
    ] {
        let feed = root.join("public").join(name);
        let (product, key) = if let Some(pair) = &supplied {
            let source = Path::new(pair).join(name);
            let key = fs::read_to_string(source.join("publisher.pub")).unwrap();
            let manifest: ShellManifest =
                serde_json::from_slice(&fs::read(source.join(UPDATE_MANIFEST)).unwrap()).unwrap();
            assert_eq!(manifest.product.id, id);
            let version = Version::parse(&manifest.version).unwrap();
            index(&feed, &[&manifest.version]);
            let folder = feed.join(format!("shell-v{version}"));
            fs::create_dir(&folder).unwrap();
            for file in [
                UPDATE_MANIFEST,
                UPDATE_SIGNATURE,
                &archive_name(&version),
                &checksum_name(&version),
            ] {
                fs::copy(source.join(file), folder.join(file)).unwrap();
            }
            (id, key.lines().nth(1).unwrap().to_owned())
        } else {
            let signer = SigningKey::from_bytes(&[seed; 32]);
            release(&feed, &signer, "1.0.0", name, true);
            index(&feed, &["1.0.0"]);
            ("test", public_key_base64(&signer))
        };
        let channel = Channel {
            product: product.into(),
            key,
            repository: format!("{url}/{name}/"),
        };
        let preview = publisher(&feeds, &paths, channel.clone(), None)
            .await
            .unwrap();
        let digest = preview["digest"].as_str().unwrap();
        publisher(&feeds, &paths, channel.clone(), Some(digest))
            .await
            .unwrap();
        let installed = Registry::read(&paths).unwrap();
        assert_eq!(installed.default, store::EMBEDDED);
        let status = check_product(
            &feeds,
            &Config::default(),
            &paths,
            &installed,
            &channel.target(),
        )
        .await
        .unwrap();
        assert!(status.error.is_none() && !status.update_available);
        assert_eq!(
            status.latest.unwrap(),
            installed
                .active(&channel.target())
                .unwrap()
                .manifest
                .version
        );
        channels.push(channel);
    }
    assert_ne!(channels[0].key, channels[1].key);
    drop(server);
    for channel in &channels {
        let key = channel.target();
        let selected = change(&paths, Change::Select { key: key.clone() });
        assert!(
            review_default(&feeds, &Config::default(), &paths)
                .await
                .is_err()
        );
        assert_eq!(Registry::read(&paths).unwrap().revision, selected.revision);
        let release = selected.active(&key).unwrap();
        let page = product_index(&paths, &key, false, Some(selected.revision), None).unwrap();
        assert_eq!(page.generation, Some(release.generation));
        assert_eq!(page.descriptor["product"]["id"], channel.product);
        assert_eq!(
            product_index(&paths, &key, true, Some(selected.revision), None).is_ok(),
            release.manifest.connect_attested()
        );
    }
    let backup = root.join("pair.zip");
    crate::backup::create_backup(&paths, &backup).unwrap();
    assert_eq!(
        crate::backup::inspect_backup(&backup)
            .unwrap()
            .shell_releases,
        2
    );
    let revoked = change(
        &paths,
        Change::Revoke {
            key: channels[1].target(),
        },
    );
    assert_eq!(revoked.default, store::EMBEDDED);
    crate::backup::restore_backup(&paths, &backup).unwrap();
    let restored = Registry::read(&paths).unwrap();
    assert_eq!(restored.default, store::EMBEDDED);
    assert!(restored.products[&channels[1].target()].revoked);
    assert!(product_index(&paths, &channels[1].target(), false, None, None).is_err());
    assert!(product_index(&paths, &channels[0].target(), false, None, None).is_ok());
}

#[tokio::test]
async fn history_loss_requires_separate_destination_review_even_after_restore() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path();
    let (_server, url, feeds) = start(root);
    let paths = test_paths(root);
    paths.ensure().unwrap();
    fs::write(&paths.config_file, "config_version = 3\n").unwrap();
    let signer = SigningKey::from_bytes(&[63; 32]);
    let channel = Channel {
        product: "test".into(),
        key: public_key_base64(&signer),
        repository: format!("{url}/main/"),
    };
    let key = channel.target();
    let folder = root.join("public/main");
    release(&folder, &signer, "2.0.0", "two", true);
    index(&folder, &["2.0.0"]);
    let preview = publisher(&feeds, &paths, channel.clone(), None)
        .await
        .unwrap();
    let approval = preview["digest"].as_str();
    publisher(&feeds, &paths, channel.clone(), approval)
        .await
        .unwrap();
    let selected = change(&paths, Change::Select { key: key.clone() });
    let generation = selected.active(&key).unwrap().generation;
    let backup = root.join("signed.zip");
    crate::backup::create_backup(&paths, &backup).unwrap();
    fs::write(paths.shell_dir().join("registry-v2.json"), "{").unwrap();
    let pending = store::reset(&paths).unwrap();
    let config = Config::default();
    assert!(background_targets(&pending, &config).is_empty());
    assert_eq!(
        blocked(&pending, &config, store::EMBEDDED),
        Some("history_review_required")
    );
    assert!(
        publisher(&feeds, &paths, channel.clone(), approval)
            .await
            .unwrap_err()
            .is::<store::HistoryReviewRequired>()
    );
    let quarantine = fs::read_dir(paths.data_dir.join("shell-quarantine"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let proof = quarantine
        .join("generations")
        .join(generation.to_string())
        .join("proof.json");
    let bytes = fs::read(&proof).unwrap();
    // A local installation is still allowed; neither it nor a restore is an
    // acknowledgement. No quarantine bytes enter a new portable backup.
    install_bundle_dir(&paths, bundle("1.0.0", "local", PAGE).path()).unwrap();
    let local_zip = root.join("local.zip");
    crate::backup::create_backup(&paths, &local_zip).unwrap();
    let portable = zip::ZipArchive::new(fs::File::open(local_zip).unwrap()).unwrap();
    assert!(
        !portable
            .file_names()
            .map(Result::unwrap)
            .any(|name| name.contains("quarantine") || name.ends_with("proof.json"))
    );
    let report = crate::backup::restore_backup(&paths, &backup).unwrap();
    assert!(
        report
            .shell_notes
            .iter()
            .any(|s| s.contains("history was lost"))
    );
    assert_eq!(fs::read(&proof).unwrap(), bytes);
    let restored = Registry::read(&paths).unwrap();
    let approve = || Change::Approve {
        key: key.clone(),
        generation,
        reviewed_connect: None,
    };
    let acknowledge = || Change::AcknowledgeHistoryLoss {};
    assert!(
        store::change(&paths, restored.revision, approve())
            .unwrap_err()
            .is::<store::HistoryReviewRequired>()
    );
    assert!(
        store::change(&paths, pending.revision, acknowledge())
            .unwrap_err()
            .is::<store::StaleRevision>()
    );
    let acknowledged = change(&paths, acknowledge());
    assert!(acknowledged.active(&key).is_err());
    assert!(Channel::for_product(&acknowledged, &config, store::EMBEDDED).is_err());
    assert!(store::change(&paths, acknowledged.revision, acknowledge()).is_err());
    assert!(
        publisher(&feeds, &paths, channel.clone(), approval)
            .await
            .is_err()
    );
    let approved = change(&paths, approve());
    assert_eq!(approved.active(&key).unwrap().generation, generation);
    assert!(!approved.products[&key].auto_apply);
    crate::backup::restore_backup(&paths, &backup).unwrap();
    let again = Registry::read(&paths).unwrap();
    assert!(again.active(&key).is_ok());
    assert_eq!(again.history_state, store::HistoryState::Acknowledged);
    release(&folder, &signer, "2.0.0", "changed", true);
    assert!(publisher(&feeds, &paths, channel, None).await.is_err());
}

#[tokio::test]
async fn damaged_signed_history_allows_exact_retained_repair_and_reviewed_partial_restore() {
    use crate::backup::{
        create_backup, create_backup_reviewed, inspect_backup, restore_backup,
        restore_backup_reviewed, review_shell_damage,
    };
    let home = tempfile::tempdir().unwrap();
    let root = home.path();
    let (_server, url, feeds) = start(root);
    let paths = test_paths(root);
    paths.ensure().unwrap();
    fs::write(&paths.config_file, "config_version = 3\n").unwrap();
    let signer = SigningKey::from_bytes(&[73; 32]);
    let channel = Channel {
        product: "test".into(),
        key: public_key_base64(&signer),
        repository: format!("{url}/main/"),
    };
    let folder = root.join("public/main");
    let key = channel.target();
    for version in ["1.0.0", "2.0.0", "3.0.0"] {
        release(&folder, &signer, version, version, true);
        index(&folder, &[version]);
        let preview = publisher(&feeds, &paths, channel.clone(), None)
            .await
            .unwrap();
        publisher(&feeds, &paths, channel.clone(), preview["digest"].as_str())
            .await
            .unwrap();
        if version == "1.0.0" {
            let state = change(&paths, Change::Select { key: key.clone() });
            change(
                &paths,
                Change::Confirm {
                    key: key.clone(),
                    generation: state.active(&key).unwrap().generation,
                },
            );
        }
    }
    let before = Registry::read(&paths).unwrap();
    let head = before.active(&key).unwrap().generation;
    let good = before.products[&key].known_good.unwrap();
    let damage = |id| {
        fs::write(
            store::directory(&paths, id).join("web/js/main.js"),
            "broken",
        )
        .unwrap()
    };
    damage(good);
    let archive = root.join("partial.zip");
    let error = create_backup(&paths, &archive).unwrap_err().to_string();
    assert!(error.contains("1.0.0") && error.contains("known good") && !archive.exists());
    // The latest release, a changed manifest or an incompatible release
    // cannot substitute for a missing known-good version.
    assert!(
        repair(&feeds, &paths, &key, before.revision, good)
            .await
            .is_err()
    );
    index(&folder, &["1.0.0", "3.0.0"]);
    for (script, compatible) in [("changed", true), ("1.0.0", false)] {
        release(&folder, &signer, "1.0.0", script, compatible);
        assert!(
            repair(&feeds, &paths, &key, before.revision, good)
                .await
                .is_err()
        );
        assert_eq!(Registry::read(&paths).unwrap().revision, before.revision);
    }
    release(&folder, &signer, "1.0.0", "1.0.0", true);
    repair(&feeds, &paths, &key, before.revision, good)
        .await
        .unwrap();
    let repaired = Registry::read(&paths).unwrap();
    assert_eq!(repaired.active(&key).unwrap().generation, head);
    assert_ne!(repaired.products[&key].known_good, Some(good));
    assert_eq!(
        repaired.products[&key].releases[2].generation,
        repaired.products[&key].known_good.unwrap()
    );
    assert_eq!(
        repaired.products[&key].approval,
        before.products[&key].approval
    );
    let healthy = root.join("healthy.zip");
    create_backup(&paths, &healthy).unwrap();
    let middle = repaired.products[&key].releases[1].generation;
    damage(middle);
    let ordinary = review_shell_damage(&paths).unwrap();
    assert!(ordinary.protected_review.is_none());
    let pinned = change(
        &paths,
        Change::Pin {
            key: key.clone(),
            enabled: true,
        },
    );
    damage(head);
    let review = review_shell_damage(&paths).unwrap();
    let id = review.protected_review.as_deref().unwrap();
    assert!(review.releases[0].contains("pinned"));
    assert_eq!(review.releases.len(), 2);
    let (_, omitted) = create_backup_reviewed(&paths, &archive, true).unwrap();
    assert_eq!(omitted, review.releases);
    let summary = inspect_backup(&archive).unwrap();
    assert_eq!(summary.shell_omissions, omitted);
    assert_eq!(summary.shell_releases, 1);
    let fresh = test_paths(&root.join("fresh"));
    fresh.ensure().unwrap();
    let report = restore_backup(&fresh, &archive).unwrap();
    assert_eq!(report.files + 1, summary.files);
    let imported = Registry::read(&fresh).unwrap();
    assert_eq!(imported.default, store::EMBEDDED);
    assert!(imported.active(&key).is_err());
    // An omission list cannot manufacture signed history on a fresh hub.
    assert_eq!(
        imported.history(&key).unwrap().highest(),
        Some(Version::new(1, 0, 0))
    );
    assert_eq!(Registry::read(&paths).unwrap().revision, pinned.revision);
    assert!(restore_backup(&paths, &archive).is_err());
    for attempt in [(&ordinary, None), (&review, None), (&review, Some("stale"))] {
        assert!(restore_backup_reviewed(&paths, &archive, Some(attempt)).is_err());
    }
    assert_eq!(Registry::read(&paths).unwrap().revision, pinned.revision);
    assert!(!paths.data_dir.join("shell-quarantine").exists());
    let report = restore_backup_reviewed(&paths, &archive, Some((&review, Some(id)))).unwrap();
    assert!(
        report
            .shell_notes
            .iter()
            .any(|s| s.contains("Not included"))
    );
    let restored = Registry::read(&paths).unwrap();
    assert_eq!(restored.default, store::EMBEDDED);
    assert!(!restored.overrides && restored.suppress_development);
    assert!(restored.active(&key).is_err());
    assert_eq!(
        restored.history(&key).unwrap().highest().unwrap(),
        Version::new(3, 0, 0)
    );
    let saved = fs::read_dir(paths.data_dir.join("shell-quarantine"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(
        fs::read(
            saved
                .join("generations")
                .join(head.to_string())
                .join("web/js/main.js")
        )
        .unwrap(),
        b"broken"
    );
    assert!(!paths.shell_dir().join("omissions.json").exists());
    release(&folder, &signer, "3.0.0", "substitution", true);
    assert!(
        publisher(&feeds, &paths, channel.clone(), None)
            .await
            .is_err()
    );
    // Losing the last copy leaves only the destination binding history.
    damage(repaired.products[&key].known_good.unwrap());
    let last = review_shell_damage(&paths).unwrap();
    let empty = root.join("all-omitted.zip");
    create_backup_reviewed(&paths, &empty, true).unwrap();
    assert_eq!(inspect_backup(&empty).unwrap().shell_releases, 0);
    restore_backup_reviewed(
        &paths,
        &empty,
        Some((&last, last.protected_review.as_deref())),
    )
    .unwrap();
    let removed = Registry::read(&paths).unwrap();
    assert!(removed.products.is_empty() && removed.requires_approval(&key));
    assert_eq!(
        removed.history(&key).unwrap().highest(),
        Some(Version::new(3, 0, 0))
    );
    assert!(publisher(&feeds, &paths, channel, None).await.is_err());
    restore_backup(&paths, &healthy).unwrap();
    assert!(Registry::read(&paths).unwrap().active(&key).is_err());
    assert!(saved.is_dir());
}

#[tokio::test]
async fn previously_installed_high_survives_pruning_and_requires_manual_review_after_rollback() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path();
    let (_server, url, feeds) = start(root);
    let paths = test_paths(root);
    paths.ensure().unwrap();
    let config = Config {
        machine_id: "review".into(),
        ..Config::default()
    };
    let signer = SigningKey::from_bytes(&[47; 32]);
    let channel = Channel {
        product: "test".into(),
        key: public_key_base64(&signer),
        repository: format!("{url}/main/"),
    };
    let key = channel.target();
    let folder = root.join("public/main");
    let publish = |version: &str, script: &str| {
        release(&folder, &signer, version, script, true);
        index(&folder, &[version]);
    };
    publish("2.0.0", "two");
    let preview = publisher(&feeds, &paths, channel.clone(), None)
        .await
        .unwrap();
    publisher(&feeds, &paths, channel.clone(), preview["digest"].as_str())
        .await
        .unwrap();
    let selected = change(&paths, Change::Select { key: key.clone() });
    let generation = selected.active(&key).unwrap().generation;
    change(
        &paths,
        Change::Confirm {
            key: key.clone(),
            generation,
        },
    );
    change(
        &paths,
        Change::AutoApply {
            key: key.clone(),
            enabled: true,
        },
    );
    for version in ["3.0.0", "3.5.0", "4.0.0", "5.0.0"] {
        publish(version, version);
        assert_eq!(
            background_update(&feeds, &paths, &config, &key)
                .await
                .unwrap()
                .unwrap()
                .version,
            version
        );
    }
    let rolled = change(
        &paths,
        Change::Rollback {
            key: key.clone(),
            generation,
        },
    );
    assert!(
        !rolled.products[&key]
            .releases
            .iter()
            .any(|r| r.manifest.version == "3.0.0")
    );
    change(
        &paths,
        Change::AutoApply {
            key: key.clone(),
            enabled: true,
        },
    );
    publish("3.0.0", "substitute");
    assert!(review_default(&feeds, &config, &paths).await.is_err());
    publish("3.0.0", "3.0.0");
    fs::write(root.join("requests"), "").unwrap();
    assert!(
        background_update(&feeds, &paths, &config, &key)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        !fs::read_to_string(root.join("requests"))
            .unwrap()
            .contains(".tar.gz")
    );
    let checked = review_default(&feeds, &config, &paths).await.unwrap();
    assert_eq!(checked["current"], "2.0.0");
    assert_eq!(checked["latest"], "3.0.0");
    assert_eq!(checked["below_previous_high"], "5.0.0");
    let receipt = update_default(&feeds, &config, &paths, checked["review"].as_str().unwrap())
        .await
        .unwrap();
    assert_eq!(receipt["shell"]["version"], "3.0.0");
    publish("4.0.0", "4.0.0");
    assert!(
        background_update(&feeds, &paths, &config, &key)
            .await
            .unwrap()
            .is_none()
    );
    publish("5.0.0", "5.0.0");
    assert_eq!(
        background_update(&feeds, &paths, &config, &key)
            .await
            .unwrap()
            .unwrap()
            .version,
        "5.0.0"
    );
    change(&paths, Change::Revoke { key: key.clone() });
    change(&paths, Change::Remove { key: key.clone() });
    let registry_file = paths.shell_dir().join("registry-v2.json");
    let raw = fs::read_to_string(&registry_file).unwrap();
    for private in [
        &channel.key,
        &channel.repository,
        &selected.products[&key].approval.to_string(),
    ] {
        assert!(!raw.contains(private));
    }
    assert!(
        !paths
            .shell_dir()
            .join(format!("checks/{key}.json"))
            .exists()
    );
    assert_eq!(
        fs::read_dir(paths.shell_dir().join("generations"))
            .unwrap()
            .count(),
        0
    );
    let removed = Registry::read(&paths).unwrap();
    assert!(removed.products.is_empty());
    assert_eq!(
        removed.history(&key).unwrap().highest().unwrap(),
        Version::new(5, 0, 0)
    );

    publish("3.0.0", "substitute");
    assert!(
        publisher(&feeds, &paths, channel.clone(), None)
            .await
            .is_err()
    );
    publish("3.0.0", "3.0.0");
    assert!(
        publisher(&feeds, &paths, channel.clone(), preview["digest"].as_str())
            .await
            .is_err()
    );
    let new = publisher(&feeds, &paths, channel.clone(), None)
        .await
        .unwrap();
    assert_eq!(new["review"]["below_previous_high"], "5.0.0");
    publisher(&feeds, &paths, channel, new["digest"].as_str())
        .await
        .unwrap();
    let installed = Registry::read(&paths).unwrap();
    assert_eq!(installed.default, store::EMBEDDED);
    let item = &installed.products[&key];
    assert_ne!(item.approval, selected.products[&key].approval);
    assert!(!item.auto_apply && !item.check_when_inactive);
    assert_eq!(item.releases.len(), 1);
    assert_eq!(installed.active(&key).unwrap().manifest.version, "3.0.0");
    change(&paths, Change::Select { key: key.clone() });
    change(
        &paths,
        Change::AutoApply {
            key: key.clone(),
            enabled: true,
        },
    );
    publish("4.0.0", "4.0.0");
    assert!(
        background_update(&feeds, &paths, &config, &key)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        read_update_status(&paths).below_previous_high.as_deref(),
        Some("5.0.0")
    );
    let pending = Registry::read(&paths).unwrap();
    let previous = pending.active(&key).unwrap();
    let broken = store::directory(&paths, previous.generation);
    fs::write(broken.join("web/js/main.js"), "bad").unwrap();
    assert_eq!(resolve(&paths, &config).source, ShellSource::Embedded);
    let fix = || repair(&feeds, &paths, &key, pending.revision, previous.generation);
    // The feed only lists 4.0.0. Never substitute it for the requested 3.0.0.
    assert!(fix().await.is_err());
    release(&folder, &signer, "3.0.0", "substitute", true);
    index(&folder, &["3.0.0", "4.0.0"]);
    assert!(fix().await.is_err());
    assert_eq!(Registry::read(&paths).unwrap().revision, pending.revision);
    release(&folder, &signer, "3.0.0", "3.0.0", true);
    assert_eq!(fix().await.unwrap(), previous.manifest);
    assert!(fix().await.is_err());
    let repaired = Registry::read(&paths).unwrap();
    assert_eq!(repaired.default, key);
    assert_ne!(
        repaired.active(&key).unwrap().generation,
        previous.generation
    );
    assert_eq!(repaired.products[&key].releases.len(), 1);
    assert_eq!(
        repaired.products[&key].approval,
        pending.products[&key].approval
    );
    assert!(repaired.products[&key].auto_apply);
    assert!(!broken.exists());
    assert_eq!(resolve(&paths, &config).version, "3.0.0");

    // A backup can restore files for review, never authorize a removed binding
    // or lower its remembered high by omitting the old versions.
    fs::write(&paths.config_file, "config_version = 3\n").unwrap();
    let backup = root.join("three.zip");
    crate::backup::create_backup(&paths, &backup).unwrap();
    change(
        &paths,
        Change::Select {
            key: store::EMBEDDED.into(),
        },
    );
    change(&paths, Change::Remove { key: key.clone() });
    crate::backup::restore_backup(&paths, &backup).unwrap();
    let restored = Registry::read(&paths).unwrap();
    assert!(restored.active(&key).is_err());
    assert_eq!(restored.default, store::EMBEDDED);
    assert_eq!(
        restored.history(&key).unwrap().highest().unwrap(),
        Version::new(5, 0, 0)
    );
}

#[tokio::test]
async fn signed_feeds_isolate_mirrors_opt_ins_and_reviewed_default_updates() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path();
    let (server, url, feeds) = start(root);
    let paths = test_paths(root);
    paths.ensure().unwrap();
    let mut config = Config {
        machine_id: "hub".into(),
        ..Default::default()
    };
    let signing = SigningKey::from_bytes(&[42; 32]);
    let source = |name: &str| Channel {
        product: "test".into(),
        key: public_key_base64(&signing),
        repository: format!("{url}/{name}/"),
    };
    let public = root.join("public");
    let main = public.join("main");
    let mirror = public.join("mirror");
    for name in ["main", "mirror"] {
        let folder = public.join(name);
        release(&folder, &signing, "1.0.0", name, true);
        index(&folder, &["1.0.0"]);
        let preview = publisher(&feeds, &paths, source(name), None).await.unwrap();
        let fingerprint = hex::encode(Sha256::digest(source(name).key.as_bytes()));
        assert_eq!(preview["review"]["signer"], fingerprint);
        let before = Registry::read(&paths).unwrap();
        assert!(!before.products.contains_key(&source(name).target()));
        publisher(&feeds, &paths, source(name), preview["digest"].as_str())
            .await
            .unwrap();
        let summary = Registry::read(&paths).unwrap().summary(&paths);
        assert!(
            summary["products"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["key"] == source(name).target() && item["signer"] == fingerprint)
        );
    }
    let primary = source("main").target();
    let key = source("mirror").target();
    let selected = change(
        &paths,
        Change::Select {
            key: primary.clone(),
        },
    );
    assert_eq!(
        background_targets(&selected, &config),
        std::slice::from_ref(&primary)
    );
    let automatic = change(
        &paths,
        Change::AutoApply {
            key: key.clone(),
            enabled: true,
        },
    );
    assert!(!auto_apply(&automatic, &config, &key));
    let requests = || fs::read_to_string(root.join("requests")).unwrap();
    let before = requests();
    background_update(&feeds, &paths, &config, &key)
        .await
        .unwrap();
    assert_eq!(requests(), before);
    change(
        &paths,
        Change::AutoApply {
            key: key.clone(),
            enabled: false,
        },
    );
    let opted = change(
        &paths,
        Change::CheckWhenInactive {
            key: key.clone(),
            enabled: true,
        },
    );
    assert_eq!(
        background_targets(&opted, &config),
        [primary.clone(), key.clone()]
    );
    config.shell.auto_check = false;
    assert!(background_targets(&opted, &config).is_empty());
    config.shell.auto_check = true;
    release(&mirror, &signing, "2.0.0", "mirror two", true);
    index(&mirror, &["2.0.0"]);
    assert!(
        background_update(&feeds, &paths, &config, &key)
            .await
            .unwrap()
            .is_none()
    );
    assert!(update_status_for(&paths, &opted, &key).update_available);
    assert!(!read_update_status(&paths).update_available);
    assert!(!requests().contains("mirror/shell-v2.0.0/orqella-shell-"));
    change(
        &paths,
        Change::AutoApply {
            key: key.clone(),
            enabled: true,
        },
    );
    let pinned = change(
        &paths,
        Change::Pin {
            key: primary.clone(),
            enabled: true,
        },
    );
    assert_eq!(
        background_targets(&pinned, &config),
        std::slice::from_ref(&key)
    );
    // An independent CLI download should fail fast without queueing a
    // second request or preventing a user from changing the selection.
    let slot = download_slot(&paths).unwrap();
    let inherited = slot.0.try_clone().unwrap();
    let before = requests();
    let busy = publisher(&feeds, &paths, source("mirror"), None)
        .await
        .unwrap_err();
    assert!(busy.to_string().contains("in progress"));
    assert_eq!(requests(), before);
    let pinned = change(&paths, Change::Overrides { enabled: false });
    drop(slot);
    drop(download_slot(&paths).unwrap());
    drop(inherited);
    fs::write(root.join("interrupt"), "").unwrap();
    assert!(
        background_update(&feeds, &paths, &config, &key)
            .await
            .is_err()
    );
    assert_eq!(Registry::read(&paths).unwrap().revision, pinned.revision);
    assert!(update_status_for(&paths, &pinned, &key).error.is_some());
    fs::remove_file(root.join("interrupt")).unwrap();
    let updated = background_update(&feeds, &paths, &config, &key)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(updated.version, "2.0.0");
    let result = Registry::read(&paths).unwrap();
    assert_eq!(result.default, primary);
    assert_eq!(
        result.active(&primary).unwrap().generation,
        selected.active(&primary).unwrap().generation
    );
    assert!(result.products[&primary].pinned);
    let backup = root.join("snapshot.zip");
    fs::write(&paths.config_file, "config_version = 3\n").unwrap();
    let module_data = paths.modules_dir.join("demo/data");
    fs::create_dir_all(&module_data).unwrap();
    fs::write(module_data.join("note"), "saved").unwrap();
    crate::backup::create_backup(&paths, &backup).unwrap();
    assert_eq!(
        crate::backup::inspect_backup(&backup)
            .unwrap()
            .shell_releases,
        3
    );
    let revoked = change(&paths, Change::Revoke { key: key.clone() });
    assert!(background_targets(&revoked, &config).is_empty());
    assert!(!revoked.products[&key].check_when_inactive);
    assert!(!revoked.products[&key].auto_apply);
    change(
        &paths,
        Change::Pin {
            key: primary.clone(),
            enabled: false,
        },
    );
    release(&main, &signing, "2.0.0", "main two", true);
    release(&main, &signing, "3.0.0", "future", false);
    index(&main, &["2.0.0", "3.0.0"]);
    let preview = review_default(&feeds, &config, &paths).await.unwrap();
    assert_eq!(preview["latest"], "2.0.0");
    let review = preview["review"].as_str().unwrap();
    release(&main, &signing, "2.0.0", "unexpected replacement", true);
    assert_eq!(
        update_default(&feeds, &config, &paths, review)
            .await
            .unwrap()["reason"],
        "review_changed"
    );
    assert!(!requests().contains("main/shell-v2.0.0/orqella-shell-"));
    release(&main, &signing, "2.0.0", "main two", true);
    let receipt = update_default(&feeds, &config, &paths, review)
        .await
        .unwrap();
    assert_eq!(receipt["action"], "installed");
    assert_eq!(receipt["shell"]["version"], "2.0.0");
    assert_eq!(
        update_default(&feeds, &config, &paths, review)
            .await
            .unwrap()["reason"],
        "review_changed"
    );
    let committed = Registry::read(&paths).unwrap();
    release(
        &main,
        &SigningKey::from_bytes(&[15; 32]),
        "3.0.0",
        "wrong key",
        false,
    );
    assert!(review_default(&feeds, &config, &paths).await.is_err());
    assert!(read_update_status(&paths).error.is_some());
    assert_eq!(Registry::read(&paths).unwrap().revision, committed.revision);
    for (name, status) in [("redirect", "302"), ("limited", "429"), ("missing", "404")] {
        if name != "missing" {
            index(&public.join(name), &[]);
        }
        let err = publisher(&feeds, &paths, source(name), None)
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains(status), "{err:#}");
    }
    drop(server);
    fs::write(module_data.join("note"), "changed").unwrap();
    let report = crate::backup::restore_backup(&paths, &backup).unwrap();
    assert!(
        report
            .shell_notes
            .iter()
            .any(|line| line.contains("kept 2.0.0"))
    );
    let restored = Registry::read(&paths).unwrap();
    assert_eq!(restored.default, primary);
    assert!(!restored.products[&primary].pinned);
    assert_eq!(
        restored.active(&primary).unwrap().generation,
        committed.active(&primary).unwrap().generation
    );
    assert!(restored.products[&key].revoked);
    assert!(!restored.products[&key].auto_apply);
    assert!(!restored.products[&key].check_when_inactive);
    assert_eq!(
        fs::read_to_string(module_data.join("note")).unwrap(),
        "saved"
    );
    assert!(read_update_status(&paths).checked_at.is_none());
    let reverted = change(
        &paths,
        Change::Rollback {
            key: primary.clone(),
            generation: selected.active(&primary).unwrap().generation,
        },
    );
    assert_eq!(reverted.active(&primary).unwrap().manifest.version, "1.0.0");
}
