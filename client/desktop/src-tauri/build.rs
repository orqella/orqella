fn main() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let config: serde_json::Value = serde_json::from_str(include_str!("tauri.conf.json")).unwrap();
    let updater = &config["plugins"]["updater"];
    let public = STANDARD
        .decode(updater["pubkey"].as_str().unwrap())
        .unwrap();
    let pin = STANDARD
        .decode(
            std::str::from_utf8(&public)
                .unwrap()
                .lines()
                .nth(1)
                .unwrap(),
        )
        .unwrap();
    assert!(
        pin.len() == 42 && pin.starts_with(b"SL"),
        "Desktop requires an SLH-DSA updater key"
    );
    assert_eq!(updater["requireSignedVersion"], true);
    assert_eq!(updater["allowDowngrades"], false);
    let attributes =
        tauri_build::Attributes::new().app_manifest(tauri_build::AppManifest::new().commands(&[
            "desktop_status",
            "connect_local",
            "pair_tailnet_machine",
            "connect_tailnet_machine",
            "connect_tailnet_hub",
            "tailnet_probe",
            "tailnet_discover",
            "tailnet_open_login",
            "disconnect_session",
            "test_notification",
            "diagnostics",
            "export_diagnostics",
            "check_updates",
            "install_update",
            "saved_hubs",
            "private_picker",
            "list_downloads",
            "zoom_page",
            "close_settings",
            "updater_configured",
        ]));
    tauri_build::try_build(attributes).expect("failed to run tauri-build");
}
