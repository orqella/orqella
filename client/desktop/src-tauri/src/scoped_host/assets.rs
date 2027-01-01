//! Pinned build-time asset closure for the native scoped host listener.
//!
//! Every byte is embedded from the Core checkout at compile time. The manifest
//! records the exact SHA-256 and bridge protocol version so tests and future
//! packaging fail closed if a Core asset changes without updating this table.
//! There are no hand-maintained copies in Desktop and no runtime fetch from
//! Home or a daemon.

use std::fmt;

pub(crate) const BRIDGE_PROTOCOL: u8 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AssetClass {
    TrustedPage,
    TrustedScript,
    TrustedTheme,
    WorkBootstrap,
}

#[derive(Clone, Copy)]
pub(crate) struct PinnedAsset {
    /// Stable manifest name (the Core source path).
    pub(crate) name: &'static str,
    /// Exact listener route path for this asset class.
    pub(crate) route: &'static str,
    pub(crate) class: AssetClass,
    pub(crate) content_type: &'static str,
    pub(crate) sha256: &'static str,
    pub(crate) bridge_protocol: u8,
    pub(crate) bytes: &'static [u8],
}

impl fmt::Debug for PinnedAsset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PinnedAsset")
            .field("name", &self.name)
            .field("route", &self.route)
            .field("class", &self.class)
            .field("content_type", &self.content_type)
            .field("sha256", &self.sha256)
            .field("bridge_protocol", &self.bridge_protocol)
            .finish_non_exhaustive()
    }
}

const fn asset(
    name: &'static str,
    route: &'static str,
    class: AssetClass,
    content_type: &'static str,
    sha256: &'static str,
    bytes: &'static [u8],
) -> PinnedAsset {
    PinnedAsset {
        name,
        route,
        class,
        content_type,
        sha256,
        bridge_protocol: BRIDGE_PROTOCOL,
        bytes,
    }
}

macro_rules! core_bytes {
    ($relative:literal) => {
        include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../", $relative))
    };
}

pub(crate) const TRUSTED_INDEX: PinnedAsset = asset(
    "surface-host/index.html",
    "/",
    AssetClass::TrustedPage,
    "text/html; charset=utf-8",
    "21547710a026516edf64c70b7bffadaa3f59090a5067c6cd935eb4aee141883a",
    core_bytes!("surface-host/index.html"),
);

pub(crate) const TRUSTED_THEME: PinnedAsset = asset(
    "src/assets/platform/theme.css",
    "/assets/theme.css",
    AssetClass::TrustedTheme,
    "text/css; charset=utf-8",
    "5b5f4c2130c7fb87ab5db3e31a1fa037199b1527fedf760247e7380c43e1f2b2",
    core_bytes!("src/assets/platform/theme.css"),
);

pub(crate) const TRUSTED_ASSETS: &[PinnedAsset] = &[
    asset(
        "surface-host/host.js",
        "/__orqella/view-assets/host.js",
        AssetClass::TrustedScript,
        "text/javascript; charset=utf-8",
        "7094ac5c29213e540dda020d609bc4fbad769745347848f058a2e1cec34ed2cf",
        core_bytes!("surface-host/host.js"),
    ),
    asset(
        "surface-host/scoped-adapter.js",
        "/__orqella/view-assets/scoped-adapter.js",
        AssetClass::TrustedScript,
        "text/javascript; charset=utf-8",
        "9856d68f0a2ff7e2224a0f76f81ebd55c115c1d44e95160c62dcc6c51b4fae00",
        core_bytes!("surface-host/scoped-adapter.js"),
    ),
    asset(
        "surface-host/scoped-host.js",
        "/__orqella/view-assets/scoped-host.js",
        AssetClass::TrustedScript,
        "text/javascript; charset=utf-8",
        "0cddb6902eea71e7594c807308691ebc9a3cc234d83f61bc740e7d27ec0eb2ee",
        core_bytes!("surface-host/scoped-host.js"),
    ),
    asset(
        "surface-host/recovery.js",
        "/__orqella/view-assets/recovery.js",
        AssetClass::TrustedScript,
        "text/javascript; charset=utf-8",
        "a5cd732aff43ab884f7d98ac6e592bdb756e2ef7be731d1c2ba46fd084bdb403",
        core_bytes!("surface-host/recovery.js"),
    ),
    asset(
        "surface-host/board.js",
        "/__orqella/view-assets/board.js",
        AssetClass::TrustedScript,
        "text/javascript; charset=utf-8",
        "17b36d5c54f995508eb8bf9a9fa287b074fa49c37999ebc0fca27768e1db15c3",
        core_bytes!("surface-host/board.js"),
    ),
    asset(
        "surface-host/app.js",
        "/__orqella/view-assets/app.js",
        AssetClass::TrustedScript,
        "text/javascript; charset=utf-8",
        "c1b071a0a27141a61fe44feaaf49f918e8c6b900d0d470f5db23e8077ad2fc92",
        core_bytes!("surface-host/app.js"),
    ),
    asset(
        "surface-host/services.js",
        "/__orqella/view-assets/services.js",
        AssetClass::TrustedScript,
        "text/javascript; charset=utf-8",
        "8e48abd85a1bf647a696be838c37afa2b051180ac3917362f7e4384d2941dcfa",
        core_bytes!("surface-host/services.js"),
    ),
    asset(
        "surface-host/instance-tabs.js",
        "/__orqella/view-assets/instance-tabs.js",
        AssetClass::TrustedScript,
        "text/javascript; charset=utf-8",
        "186579cb197a0ff9ebdb9e30a8c1633d6e9f7aa3e88442eb635d7549461db9fa",
        core_bytes!("surface-host/instance-tabs.js"),
    ),
    asset(
        "shell-kit/kit.js",
        "/__orqella/view-assets/kit.js",
        AssetClass::TrustedScript,
        "text/javascript; charset=utf-8",
        "784b4e48ccb253e4000bb7bd3c91582a45c92a5e147770680de84af014f27cd5",
        core_bytes!("shell-kit/kit.js"),
    ),
    asset(
        "shell-kit/recovery-store.js",
        "/__orqella/view-assets/recovery-store.js",
        AssetClass::TrustedScript,
        "text/javascript; charset=utf-8",
        "344dd2c63d4f3e06a3c1d6e37261a5a3c4f21d71cdde20cc9235e311716ae663",
        core_bytes!("shell-kit/recovery-store.js"),
    ),
    asset(
        "shell-kit/apps.js",
        "/__orqella/view-assets/apps.js",
        AssetClass::TrustedScript,
        "text/javascript; charset=utf-8",
        "fdf5f567625d0af9dd7d5e083adfd0bfba799d64e80b4ee60d9c634ab0b6952f",
        core_bytes!("shell-kit/apps.js"),
    ),
    asset(
        "shell-kit/workspace.js",
        "/__orqella/view-assets/workspace.js",
        AssetClass::TrustedScript,
        "text/javascript; charset=utf-8",
        "f876da936e878bf30a24392477c162700bf3dec9afd2bf592e829100a5ee1ce8",
        core_bytes!("shell-kit/workspace.js"),
    ),
    asset(
        "shell-kit/destinations.js",
        "/__orqella/view-assets/destinations.js",
        AssetClass::TrustedScript,
        "text/javascript; charset=utf-8",
        "a850703f59e2f9970ac87e389a53cfa87de50192896278ac9dcd002cf8558682",
        core_bytes!("shell-kit/destinations.js"),
    ),
    asset(
        "shell-kit/surfaces.js",
        "/__orqella/view-assets/surfaces.js",
        AssetClass::TrustedScript,
        "text/javascript; charset=utf-8",
        "0e22395dd2d11465f1ce87934e5c0f9d1c9a3627246d72be740d8b50ccc90499",
        core_bytes!("shell-kit/surfaces.js"),
    ),
    asset(
        "shell-kit/origins.js",
        "/__orqella/view-assets/origins.js",
        AssetClass::TrustedScript,
        "text/javascript; charset=utf-8",
        "3b9cb4a3fa05e98a456d02ae599c6a6ee87f839ef6f134436524543fc9e8e494",
        core_bytes!("shell-kit/origins.js"),
    ),
    asset(
        "shell-kit/broker.js",
        "/__orqella/view-assets/broker.js",
        AssetClass::TrustedScript,
        "text/javascript; charset=utf-8",
        "8792c12620b2f35e823be3ed1734ea42407e821eb46040392da86f791ffeb4c9",
        core_bytes!("shell-kit/broker.js"),
    ),
    asset(
        "shell-kit/recording.js",
        "/__orqella/view-assets/recording.js",
        AssetClass::TrustedScript,
        "text/javascript; charset=utf-8",
        "5e2732f6bf5997b164ed2bb7f879bf5bdd32fe1acd97d4c41f4c18bebb6deaca",
        core_bytes!("shell-kit/recording.js"),
    ),
];

pub(crate) const WORK_ASSETS: &[PinnedAsset] = &[
    asset(
        "web-client/module-bootstrap.html",
        "/module-bootstrap.html",
        AssetClass::WorkBootstrap,
        "text/html; charset=utf-8",
        "1eaa14284b46387a16d4b6bcd0a7d396d83ec8be54ff72de28941da664730345",
        core_bytes!("web-client/module-bootstrap.html"),
    ),
    asset(
        "web-client/module-bootstrap.js",
        "/module-bootstrap.js",
        AssetClass::WorkBootstrap,
        "application/javascript; charset=utf-8",
        "d42805eaa84d8eb42fb2bf440fb2bf1ba6ab3bc750bc81158346e48faf773a32",
        core_bytes!("web-client/module-bootstrap.js"),
    ),
    asset(
        "web-client/module-sw.js",
        "/module-sw.js",
        AssetClass::WorkBootstrap,
        "application/javascript; charset=utf-8",
        "36b1e3e42d7d9e8ef8ee267ff877b399a25907acec2cd23b9dbf892f76dd66e4",
        core_bytes!("web-client/module-sw.js"),
    ),
    asset(
        "web-client/module-bridge.js",
        "/module-bridge.js",
        AssetClass::WorkBootstrap,
        "application/javascript; charset=utf-8",
        "6587c296c28ae0ada0f0c2da399479bf2cf078639c79320dff822b0a012e32a8",
        core_bytes!("web-client/module-bridge.js"),
    ),
];

/// Desktop-owned hidden purge host page and module script, served only on the
/// trusted origin. It imports only the pinned Core recovery-store closure and
/// performs exact-scope durable purge without credentials, leases or network.
pub(crate) const PURGE_PAGE: PinnedAsset = asset(
    "desktop/scoped_host/purge_page.html",
    "/__orqella/native/purge",
    AssetClass::TrustedPage,
    "text/html; charset=utf-8",
    "ae477f5d45e16cdf77e4fd8cdb8f1e4fc3b3830185b2e504c77db791b0424fb7",
    include_bytes!("purge_page.html"),
);

pub(crate) const PURGE_SCRIPT: PinnedAsset = asset(
    "desktop/scoped_host/purge_page.js",
    "/__orqella/native/purge.js",
    AssetClass::TrustedScript,
    "text/javascript; charset=utf-8",
    "f12674861107fa50d96701d3364204b7239c4f9aa4ba1832f1215a126b24311f",
    include_bytes!("purge_page.js"),
);

/// Complete trusted top static closure. `None` for any other path, including
/// traversal attempts, encoded separators, known Home routes and arbitrary
/// filesystem names.
pub(crate) fn trusted_route(path: &str) -> Option<&'static PinnedAsset> {
    if path == "/" || path == "/__orqella/view/v1" {
        return Some(&TRUSTED_INDEX);
    }
    if path == "/assets/theme.css" {
        return Some(&TRUSTED_THEME);
    }
    if path == PURGE_PAGE.route {
        return Some(&PURGE_PAGE);
    }
    if path == PURGE_SCRIPT.route {
        return Some(&PURGE_SCRIPT);
    }
    TRUSTED_ASSETS.iter().find(|asset| asset.route == path)
}

/// Complete work-origin bootstrap closure.
pub(crate) fn work_route(path: &str) -> Option<&'static PinnedAsset> {
    WORK_ASSETS.iter().find(|asset| asset.route == path)
}

pub(crate) const TRUSTED_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self' ws: wss:; frame-src 'self' http://*.orqella.localhost:* http://127.0.0.1:* http://localhost:*; base-uri 'none'; form-action 'self'; frame-ancestors 'none'";
pub(crate) const TRUSTED_SCRIPT_CSP: &str =
    "default-src 'self'; script-src 'self'; connect-src 'self' ws: wss:; frame-ancestors 'none'";

/// Work-bootstrap CSP directives independent of the per-window trusted
/// ancestor. The module runtime needs these broad script/style/worker sources;
/// only `frame-ancestors` is bound to the exact owning trusted origin (with its
/// persisted port) by [`work_csp`].
pub(crate) const WORK_CSP_DIRECTIVES: &str = "default-src 'self'; script-src 'self' 'unsafe-inline' 'unsafe-eval' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; media-src 'self' blob: data:; connect-src 'self'; worker-src 'self' blob:; frame-src 'self'; base-uri 'self'; form-action 'self'";

/// Build the exact work-bootstrap CSP for one listener. Only the owning
/// trusted top origin (including its persisted port) may frame the work
/// bootstrap document; no wildcard, loopback alias, or sibling work origin is
/// allowed as an ancestor.
pub(crate) fn work_csp(trusted_origin: &str) -> String {
    format!("{WORK_CSP_DIRECTIVES}; frame-ancestors {trusted_origin}")
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use regex::Regex;
    use sha2::{Digest, Sha256};
    use std::collections::BTreeSet;

    fn digest(bytes: &[u8]) -> String {
        let value = Sha256::digest(bytes);
        let mut out = String::with_capacity(64);
        for byte in value {
            use std::fmt::Write as _;
            let _ = write!(out, "{byte:02x}");
        }
        out
    }

    #[test]
    fn every_pinned_asset_matches_its_digest_manifest() {
        for asset in TRUSTED_ASSETS.iter().chain(WORK_ASSETS.iter()).chain([
            &TRUSTED_INDEX,
            &TRUSTED_THEME,
            &PURGE_PAGE,
            &PURGE_SCRIPT,
        ]) {
            assert_eq!(asset.bridge_protocol, BRIDGE_PROTOCOL, "{}", asset.name);
            assert_eq!(digest(asset.bytes), asset.sha256, "{}", asset.name);
            assert!(asset.route.starts_with('/'), "{}", asset.name);
            assert!(!asset.bytes.is_empty(), "{}", asset.name);
        }
    }

    #[test]
    fn trusted_static_import_closure_is_complete_and_exact() {
        let by_route = |route: &str| {
            TRUSTED_ASSETS
                .iter()
                .find(|asset| asset.route == route)
                .unwrap_or_else(|| panic!("missing trusted asset route {route}"))
        };
        assert!(
            std::str::from_utf8(TRUSTED_INDEX.bytes)
                .unwrap()
                .contains("/__orqella/view-assets/host.js")
        );
        assert!(
            std::str::from_utf8(TRUSTED_INDEX.bytes)
                .unwrap()
                .contains("/assets/theme.css")
        );
        let import = Regex::new(r#"(?:from\s+|import\s*\()\s*["']\./([^"']+)["']"#).unwrap();
        let mut seen = BTreeSet::new();
        let mut stack: Vec<String> = vec!["host.js".into(), "scoped-host.js".into()];
        while let Some(name) = stack.pop() {
            if !seen.insert(name.to_owned()) {
                continue;
            }
            let asset = by_route(&format!("/__orqella/view-assets/{name}"));
            let text = std::str::from_utf8(asset.bytes).unwrap();
            for capture in import.captures_iter(text) {
                let dependency = &capture[1];
                let route = format!("/__orqella/view-assets/{dependency}");
                assert!(
                    TRUSTED_ASSETS.iter().any(|asset| asset.route == route),
                    "{} imports unpinned {dependency}",
                    asset.name
                );
                stack.push(dependency.to_owned());
            }
        }
        let manifest: BTreeSet<String> = TRUSTED_ASSETS
            .iter()
            .map(|asset| {
                asset
                    .route
                    .strip_prefix("/__orqella/view-assets/")
                    .unwrap()
                    .to_owned()
            })
            .collect();
        assert_eq!(
            seen, manifest,
            "trusted closure must equal manifest exactly"
        );
    }

    #[test]
    fn work_closure_and_unknown_routes_fail_closed() {
        for route in [
            "/module-bootstrap.html",
            "/module-bootstrap.js",
            "/module-sw.js",
            "/module-bridge.js",
        ] {
            assert!(work_route(route).is_some(), "{route}");
        }
        for route in [
            "/",
            "/__orqella/view-assets/host.js",
            "/assets/theme.css",
            "/module-bootstrap.html/extra",
            "/../module-bootstrap.html",
            "/%2e%2e/module-bootstrap.html",
        ] {
            assert!(work_route(route).is_none(), "{route}");
        }
        for route in [
            "/__orqella/recovery",
            "/__orqella/view-assets/../host.js",
            "/__orqella/view-assets/%2e%2e/host.js",
            "/assets/themes/current.css",
            "/module-bootstrap.html",
            "/m/sample/",
            "/__orqella/scoped/anything",
            "/api/v1/info",
        ] {
            assert!(trusted_route(route).is_none(), "{route}");
        }
        let work_text = std::str::from_utf8(WORK_ASSETS[0].bytes).unwrap();
        assert!(work_text.contains("/module-bootstrap.js"));
        let script_text = std::str::from_utf8(WORK_ASSETS[1].bytes).unwrap();
        for needle in ["/module-sw.js", "module-bridge.js"] {
            assert!(script_text.contains(needle), "{needle}");
        }
    }
}
