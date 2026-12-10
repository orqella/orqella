fn main() {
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
            "list_downloads",
            "zoom_page",
            "close_settings",
            "updater_configured",
        ]));
    tauri_build::try_build(attributes).expect("failed to run tauri-build");
}
