//! Ignored real-WebKit production bridge harness.
//!
//! Runs the real profile_port + assets + listener + injected bridge + GTK/wry
//! window stack under headless Sway against a disposable real Core daemon and
//! module fixture. It intentionally uses `#[ignore]` and is invoked by
//! `tests/native-scoped-bridge.sh`.

use super::assets::{TRUSTED_CSP, TRUSTED_SCRIPT_CSP, work_csp};
use super::bridge::{
    ControlMethod, ControlResult, NATIVE_WORLD_NAME, ScopedHostBackend, WindowDescriptor,
    WindowPhase, WindowRecord, WindowTable,
};
use super::listener::{ListenerState, ScopedHostListener};
use super::owner::ScopedHostOwner;
use super::profile_port::{ProfilePortError, WEBKIT_PROFILE_DIR_NAME, prepare_profile_port};
use super::window::{CloseHook, ScopedHostWindow, evaluate_script, evaluate_script_in_world};
use super::{HostCasConfirmation, HostCasOutcome, WindowBinding, WindowState};
use crate::Profile;
use crate::approval_coordinator::tests::{
    ExternalRealDaemonFixture, FakePersistence, FakeVault, StaticProbe,
};
use crate::approval_coordinator::{ApprovalCoordinator, LocalDaemonTransport, WindowIntentId};
use serde_json::{Value, json};
use std::net::{Ipv4Addr, TcpListener as StdTcpListener};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::TryRecvError;
use std::time::{Duration, Instant};
use uuid::Uuid;

type FixtureCoordinator =
    ApprovalCoordinator<FakePersistence, FakeVault, LocalDaemonTransport<StaticProbe>>;
type FixtureOwner = ScopedHostOwner<FakePersistence, FakeVault, StaticProbe>;

fn pump_main_context_once() {
    let context = gtk::glib::MainContext::default();
    while context.pending() {
        context.iteration(false);
    }
}

fn run_pumped<T: Send + 'static>(
    runtime: &tokio::runtime::Runtime,
    future: impl Future<Output = T> + Send + 'static,
    timeout: Duration,
) -> Result<T, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    runtime.spawn(async move {
        let _ = tx.send(future.await);
    });
    let deadline = Instant::now() + timeout;
    loop {
        pump_main_context_once();
        match rx.try_recv() {
            Ok(value) => return Ok(value),
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                return Err("pumped async task disconnected".into());
            }
        }
        if Instant::now() >= deadline {
            return Err("pumped async task timed out".into());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn pump_until(timeout: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        pump_main_context_once();
        if done() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn observer_script(trusted_origin: &str) -> String {
    let origin = serde_json::to_string(trusted_origin).unwrap();
    format!(
        r#"(() => {{
  if (window.top !== window || location.origin !== {origin}) return;
  if (window.__bridgeTestObserver) return;
  const state = window.__bridgeTestObserver = {{
    reports: [], errors: [], idb: null,
  }};
  window.addEventListener("message", (event) => {{
    const data = event.data;
    if (!data || data.type !== "orqella:bridge-test") return;
    state.reports.push({{ origin: event.origin, data }});
  }});
  window.addEventListener("error", (event) => {{
    state.errors.push(String(event.message || event.error || "window error"));
  }});
  window.addEventListener("unhandledrejection", (event) => {{
    state.errors.push(String(event.reason || "unhandled rejection"));
  }});
  window.__bridgeTestReadIdb = () => new Promise((resolve) => {{
    import(location.origin + "/__orqella/view-assets/recovery-store.js").then(async (m) => {{
      const store = m.openRecoveryStore();
      try {{
        const rows = await store.list();
        resolve(rows.map(row => ({{
          root: row.root, destination: row.destination, module: row.module,
          machine: row.machine, slot: row.slot, dirty: row.dirty,
          state: row.state, hasPurgeScope: !!row.purgeScope,
        }})));
      }} finally {{
        await store.close();
      }}
    }}).catch(error => resolve({{ error: String(error) }}));
  }});
}})();"#
    )
}

fn wait_observer(window: &ScopedHostWindow, timeout: Duration) -> Value {
    let deadline = Instant::now() + timeout;
    let mut last = String::from("null");
    loop {
        if let Ok(raw) = evaluate_script(
            window,
            "JSON.stringify(window.__bridgeTestObserver || null)",
        ) && let Ok(value) = serde_json::from_str::<Value>(&raw)
            && value.is_object()
        {
            last = raw;
            if let Some(reports) = value["reports"].as_array() {
                if reports.iter().any(|entry| {
                    entry["data"]["type"] == "orqella:bridge-test"
                        && entry["data"]["kind"] == "report"
                        && entry["data"]["saved"] == true
                }) {
                    return value;
                }
                if reports.iter().any(|entry| {
                    entry["data"]["type"] == "orqella:bridge-test"
                        && entry["data"]["kind"] == "error"
                }) {
                    panic!("module fixture reported an error: {value}");
                }
            }
        }
        if Instant::now() >= deadline {
            panic!("timed out waiting for module fixture report: {last}");
        }
        pump_main_context_once();
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn read_idb(window: &ScopedHostWindow) -> Vec<Value> {
    let _ = evaluate_script(
        window,
        "window.__bridgeTestObserver.idb = null; window.__bridgeTestReadIdb().then(rows => { window.__bridgeTestObserver.idb = rows; }, error => { window.__bridgeTestObserver.idb = { error: String(error) }; }); 'started';",
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut last = String::from("null");
    loop {
        if let Ok(raw) = evaluate_script(
            window,
            "JSON.stringify(window.__bridgeTestObserver && window.__bridgeTestObserver.idb)",
        ) && raw != "null"
            && raw != "undefined"
        {
            last = raw.clone();
            match serde_json::from_str::<Value>(&raw) {
                Ok(Value::Array(rows)) => return rows,
                Ok(Value::Object(object)) if object.contains_key("error") => {
                    panic!("IDB read failed: {raw}");
                }
                _ => {}
            }
        }
        if Instant::now() >= deadline {
            panic!("timed out reading trusted-origin IndexedDB: {last}");
        }
        pump_main_context_once();
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn eval_json(window: &ScopedHostWindow, script: &str) -> Value {
    let raw =
        evaluate_script(window, script).unwrap_or_else(|error| panic!("eval failed: {error}"));
    serde_json::from_str(&raw).unwrap_or_else(|error| panic!("invalid JSON `{raw}`: {error}"))
}

fn summary(window: &ScopedHostWindow, record: &WindowRecord) -> Value {
    let token = serde_json::to_string(&record.token).unwrap();
    let suffix = serde_json::to_string(&record.suffix).unwrap();
    let script = format!(
        r##"JSON.stringify((() => {{
  const descriptor = Object.getOwnPropertyDescriptor(window, "__orqellaScopedHostV1");
  const iframe = document.querySelector("main iframe");
  return {{
    origin: location.origin,
    title: document.title,
    h1: document.querySelector("h1")?.textContent || "",
    status: document.querySelector("#status")?.textContent || "",
    iframePresent: !!iframe,
    iframeSrc: iframe?.src || "",
    iframeSandbox: iframe?.getAttribute("sandbox") || "",
    adapter: descriptor ? {{
      writable: descriptor.writable,
      configurable: descriptor.configurable,
      enumerable: descriptor.enumerable,
      keys: Object.keys(descriptor.value).sort(),
      ownerOk: descriptor.value.owner === window,
      originOk: descriptor.value.origin === location.origin,
      suffix: descriptor.value.moduleOriginSuffix,
      suffixOk: descriptor.value.moduleOriginSuffix === {suffix},
      transportOk: typeof descriptor.value.transport === "function",
      attachOk: typeof descriptor.value.attach === "function",
      moduleKeys: Object.keys(descriptor.value.moduleTransport).sort(),
      moduleFetchOk: typeof descriptor.value.moduleTransport.fetch === "function",
      moduleSocketOk: typeof descriptor.value.moduleTransport.socket === "function",
      frozen: Object.isFrozen(descriptor.value),
    }} : null,
    nativeHandlerVisible: typeof window.webkit?.messageHandlers?.orqellaScopedHost?.postMessage !== "undefined",
    nativeDeliverVisible: typeof window.__orqellaScopedNativeDeliver !== "undefined",
    tokenInDom: document.documentElement.outerHTML.includes({token}),
  }};
}})())"##
    );
    eval_json(window, &script)
}

fn report_for_work<'a>(observer: &'a Value, record: &WindowRecord, port: u16) -> &'a Value {
    let expected_suffix = format!(".w-{}.modules.orqella.localhost:{port}", record.work_token);
    let reports = observer["reports"].as_array().expect("reports array");
    let entry = reports
        .iter()
        .find(|entry| {
            entry["data"]["kind"] == "report"
                && entry["origin"].as_str().is_some_and(|origin| {
                    origin.starts_with("http://m-") && origin.ends_with(&expected_suffix)
                })
        })
        .unwrap_or_else(|| {
            panic!("missing module report for work suffix {expected_suffix}: {observer}")
        });
    &entry["data"]
}

fn write_expected_rows(path: &Path, rows: &[Value]) {
    let expected: Vec<Value> = rows
        .iter()
        .map(|row| {
            json!({
                "root": row["root"],
                "marker": row["state"]["marker"],
            })
        })
        .collect();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, serde_json::to_vec_pretty(&expected).unwrap()).unwrap();
}

async fn activate_window(
    fixture: &ExternalRealDaemonFixture,
    owner: &Arc<FixtureOwner>,
    action: Uuid,
    intent: WindowIntentId,
    module: &str,
    machine: &str,
) -> WindowDescriptor {
    let lease = fixture.lease_for(action, intent).await;
    let revision = lease.session_revision().to_owned();
    let binding = WindowBinding::from_lease(&lease);
    owner.open_window(intent, binding).unwrap();
    let attempt = owner.prepare_candidate(intent, lease).await.unwrap();
    owner.mark_host_ready(intent).unwrap();
    owner
        .activate_initial(
            intent,
            HostCasConfirmation {
                window_intent: intent,
                attempt_generation: attempt.attempt_generation,
                session_revision: attempt.session_revision.clone(),
                purge_scope: attempt.purge_scope.clone(),
                outcome: HostCasOutcome::Authorized,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        owner.window_snapshot(intent).unwrap().state,
        WindowState::Active
    );
    WindowDescriptor::new(intent, machine.to_owned(), module.to_owned(), revision).unwrap()
}

fn build_window(
    state: &Arc<ListenerState>,
    descriptor: WindowDescriptor,
    webkit_dir: &Path,
    observer: String,
) -> (Arc<WindowRecord>, ScopedHostWindow) {
    let record = state.register_window(descriptor);
    let close_state = state.clone();
    let close_record = record.clone();
    let hook: CloseHook = Arc::new(move || {
        close_state.close_window_record(&close_record);
    });
    match ScopedHostWindow::build(
        record.clone(),
        state.trusted_origin.clone(),
        webkit_dir.to_path_buf(),
        hook,
        Some(observer),
    ) {
        Ok(window) => (record, window),
        Err(error) => {
            state.close_window_record(&record);
            panic!("could not build GTK scoped window: {error}");
        }
    }
}

fn assert_window_mounted(window: &ScopedHostWindow, record: &WindowRecord, port: u16) {
    let summary = summary(window, record);
    assert_eq!(summary["origin"], record.descriptor.trusted_origin(port));
    assert_eq!(summary["iframePresent"], true, "{summary}");
    let iframe_src = summary["iframeSrc"].as_str().unwrap_or_default();
    assert!(
        iframe_src.contains(&format!(
            ".w-{}.modules.orqella.localhost:{port}/module-bootstrap.html",
            record.work_token
        )),
        "unexpected module frame URL: {iframe_src}"
    );
    let sandbox = summary["iframeSandbox"].as_str().unwrap_or_default();
    assert!(sandbox.contains("allow-scripts"), "{sandbox}");
    assert!(sandbox.contains("allow-same-origin"), "{sandbox}");
    assert!(!sandbox.contains("allow-top-navigation"), "{sandbox}");
    let adapter = &summary["adapter"];
    assert_eq!(adapter["writable"], false, "{summary}");
    assert_eq!(adapter["configurable"], false, "{summary}");
    assert_eq!(adapter["enumerable"], false, "{summary}");
    assert_eq!(adapter["ownerOk"], true, "{summary}");
    assert_eq!(adapter["originOk"], true, "{summary}");
    assert_eq!(adapter["suffix"], record.suffix);
    assert_eq!(adapter["suffixOk"], true, "{summary}");
    assert_eq!(adapter["transportOk"], true, "{summary}");
    assert_eq!(adapter["attachOk"], true, "{summary}");
    assert_eq!(
        adapter["keys"],
        json!([
            "attach",
            "destination",
            "moduleOriginSuffix",
            "moduleTransport",
            "origin",
            "owner",
            "transport",
            "version"
        ])
    );
    assert_eq!(adapter["moduleKeys"], json!(["fetch", "socket"]));
    assert_eq!(adapter["moduleFetchOk"], true, "{summary}");
    assert_eq!(adapter["moduleSocketOk"], true, "{summary}");
    assert_eq!(adapter["frozen"], true, "{summary}");
    assert_eq!(summary["nativeHandlerVisible"], false, "{summary}");
    assert_eq!(summary["nativeDeliverVisible"], false, "{summary}");
    let isolated = {
        let raw = evaluate_script_in_world(
            window,
            Some(NATIVE_WORLD_NAME),
            r#"JSON.stringify({
              handler: typeof window.webkit?.messageHandlers?.orqellaScopedHost?.postMessage,
              deliver: typeof window.__orqellaScopedNativeDeliver,
              adapter: typeof window.__orqellaScopedHostV1
            })"#,
        )
        .unwrap_or_else(|error| panic!("isolated world eval failed: {error}"));
        serde_json::from_str::<Value>(&raw).unwrap()
    };
    assert_eq!(isolated["handler"], "function", "{isolated}");
    assert_eq!(isolated["deliver"], "function", "{isolated}");
    assert_eq!(isolated["adapter"], "undefined", "{isolated}");
    assert_eq!(summary["tokenInDom"], false, "{summary}");
    let status = summary["status"].as_str().unwrap_or_default();
    assert!(
        !status.contains("could not") && !status.contains("unavailable"),
        "unexpected Surface Host status: {summary}"
    );
    assert_eq!(record.navigation_violations(), 0);
}

fn assert_module_report(report: &Value) {
    assert_eq!(report["fetchStatus"], 200, "{report}");
    assert_eq!(report["fetchText"], "fixture-fetch-ok", "{report}");
    assert_eq!(report["wsOpen"], true, "{report}");
    assert_eq!(report["wsEcho"], "bridge-hello", "{report}");
    assert_eq!(report["wsClosed"], true, "{report}");
    assert_eq!(report["adapterVisible"], false, "{report}");
    assert_eq!(report["deliverVisible"], false, "{report}");
    assert_eq!(report["nativeHandlerVisible"], false, "{report}");
    assert_eq!(report["nativeDeliverVisible"], false, "{report}");
    assert_eq!(report["saved"], true, "{report}");
    assert_eq!(report["errors"], json!([]), "{report}");
    assert!(
        report["marker"]
            .as_str()
            .is_some_and(|marker| marker.starts_with("#__orqella_frame=")),
        "{report}"
    );
}

async fn http_method(
    client: &reqwest::Client,
    method: reqwest::Method,
    url: &str,
    headers: &[(&str, &str)],
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let mut request = client.request(method, url);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = request.send().await.unwrap();
    let status = response.status().as_u16();
    let headers = response
        .headers()
        .iter()
        .map(|(name, value)| {
            (
                name.as_str().to_owned(),
                value.to_str().unwrap_or_default().to_owned(),
            )
        })
        .collect();
    let body = response.bytes().await.unwrap().to_vec();
    (status, headers, body)
}

async fn http_get(
    client: &reqwest::Client,
    url: &str,
    headers: &[(&str, &str)],
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    http_method(client, reqwest::Method::GET, url, headers).await
}

fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

#[allow(clippy::field_reassign_with_default)]
fn check_collision_preserves_data(port: u16) {
    let root = std::env::temp_dir().join(format!(
        "orqella-bridge-collision-{}",
        Uuid::new_v4().simple()
    ));
    let profile_path = root.join("profile.json");
    let webkit = root.join(WEBKIT_PROFILE_DIR_NAME);
    std::fs::create_dir_all(&webkit).unwrap();
    let marker = webkit.join("existing-indexeddb.bin");
    std::fs::write(&marker, b"preserve-this-origin").unwrap();
    let mut profile = Profile::default();
    profile.scoped_host_port = Some(port);
    std::fs::write(&profile_path, serde_json::to_vec_pretty(&profile).unwrap()).unwrap();
    let profile_bytes = std::fs::read(&profile_path).unwrap();
    let marker_bytes = std::fs::read(&marker).unwrap();
    let error = prepare_profile_port(&mut profile, &profile_path, &webkit)
        .err()
        .expect("occupied persisted port must fail closed");
    assert_eq!(error, ProfilePortError::PortUnavailable);
    assert_eq!(profile.scoped_host_port, Some(port));
    assert_eq!(std::fs::read(&profile_path).unwrap(), profile_bytes);
    assert_eq!(std::fs::read(&marker).unwrap(), marker_bytes);

    // Missing metadata with existing data must also fail closed, not allocate
    // a new origin or rewrite profile metadata.
    let mut missing = Profile::default();
    missing.scoped_host_port = None;
    let missing_bytes = serde_json::to_vec_pretty(&missing).unwrap();
    std::fs::write(&profile_path, &missing_bytes).unwrap();
    let error = prepare_profile_port(&mut missing, &profile_path, &webkit)
        .err()
        .expect("missing port with data must fail closed");
    assert_eq!(error, ProfilePortError::MissingPortWithExistingData);
    assert_eq!(missing.scoped_host_port, None);
    assert_eq!(std::fs::read(&profile_path).unwrap(), missing_bytes);
    assert_eq!(std::fs::read(&marker).unwrap(), marker_bytes);
    let _ = std::fs::remove_dir_all(&root);
}

fn run_main_phase() {
    let profile_dir = PathBuf::from(
        std::env::var("ORQELLA_BRIDGE_TEST_PROFILE_DIR").expect("ORQELLA_BRIDGE_TEST_PROFILE_DIR"),
    );
    let expected_file = PathBuf::from(
        std::env::var("ORQELLA_BRIDGE_TEST_EXPECT_FILE").expect("ORQELLA_BRIDGE_TEST_EXPECT_FILE"),
    );
    let module = std::env::var("ORQELLA_TEST_MODULE").unwrap_or_else(|_| "sample".into());
    let machine = std::env::var("ORQELLA_TEST_MACHINE").expect("ORQELLA_TEST_MACHINE");
    let profile_path = profile_dir.join("profile.json");
    let webkit_dir = profile_dir.join(WEBKIT_PROFILE_DIR_NAME);
    std::fs::create_dir_all(&profile_dir).unwrap();
    assert!(
        !profile_path.exists(),
        "main phase requires a fresh profile directory"
    );

    if !gtk::is_initialized() {
        gtk::init().expect("GTK init");
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let fixture = Arc::new(runtime.block_on(ExternalRealDaemonFixture::from_env()));
    let coordinator: Arc<FixtureCoordinator> = fixture.coordinator();
    let owner: Arc<FixtureOwner> =
        Arc::new(ScopedHostOwner::new_with_new_registry(coordinator).unwrap());
    let backend: Arc<dyn ScopedHostBackend> = owner.clone();

    let mut profile = Profile::default();
    let guard = prepare_profile_port(&mut profile, &profile_path, &webkit_dir)
        .expect("allocate/persist fresh scoped host port");
    let persisted_port = profile.scoped_host_port.expect("persisted scoped port");
    assert_eq!(guard.port(), persisted_port);
    let windows = WindowTable::new();
    let listener = runtime
        .block_on(ScopedHostListener::start(
            guard,
            backend.clone(),
            windows.clone(),
        ))
        .unwrap();
    let port = listener.port();
    assert_eq!(port, persisted_port);
    let state = listener.state();
    let trusted_origin = listener.trusted_origin().to_owned();
    println!("BRIDGE_TRUSTED_ORIGIN={trusted_origin}");
    let client = runtime.block_on(async {
        reqwest::Client::builder()
            .tls_certs_only([])
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap()
    });

    let action = runtime.block_on(fixture.remember(&module));
    let observer = observer_script(&state.trusted_origin);

    // First mounted window.
    let intent_a = WindowIntentId::new();
    let descriptor_a = runtime.block_on(activate_window(
        &fixture, &owner, action, intent_a, &module, &machine,
    ));
    let (record_a, window_a) = build_window(&state, descriptor_a, &webkit_dir, observer.clone());
    let observer_a = wait_observer(&window_a, Duration::from_secs(45));
    assert!(
        record_a.is_attached(),
        "adapter attach was not acknowledged"
    );
    assert_eq!(record_a.phase(), WindowPhase::Open);
    assert_eq!(record_a.attach_state().unwrap()["phase"], "authorized");
    assert_window_mounted(&window_a, &record_a, port);
    let report_a = report_for_work(&observer_a, &record_a, port);
    assert_module_report(report_a);
    assert!(
        observer_a["errors"].as_array().is_some_and(Vec::is_empty),
        "top window errors: {observer_a}"
    );
    let rows_a = read_idb(&window_a);
    assert_eq!(rows_a.len(), 1, "expected one checkpoint row: {rows_a:?}");
    assert!(rows_a[0]["hasPurgeScope"].as_bool().unwrap_or(false));
    assert_eq!(rows_a[0]["state"]["marker"], report_a["marker"]);
    // Raw capability/listener guarantees against the real daemon.
    let token_a = record_a.token.clone();
    let (status, headers, body) = runtime.block_on(http_get(
        &client,
        &format!("{trusted_origin}/__orqella/scoped/{token_a}/host/__orqella/session"),
        &[
            (
                "Cookie",
                "orqella_app_access=invalid; orqella_session=home-secret",
            ),
            ("Authorization", "Bearer bogus"),
            ("X-Orqella-Page-Host", "evil.pages.orqella.invalid"),
        ],
    ));
    assert_eq!(status, 200);
    let session: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(session["privileged"], true);
    assert_eq!(
        session["session_revision"],
        record_a.descriptor.active_revision
    );
    assert!(headers.iter().all(|(name, _)| name != "set-cookie"));
    assert!(headers.iter().all(|(name, _)| name != "clear-site-data"));
    assert!(
        headers
            .iter()
            .any(|(name, value)| name == "x-frame-options" && value == "DENY")
    );

    let (status, headers, _) = runtime.block_on(http_get(
        &client,
        &format!(
            "{trusted_origin}/__orqella/scoped/{}/host/__orqella/session",
            "0".repeat(64)
        ),
        &[],
    ));
    assert_eq!(status, 404);
    assert_eq!(header_value(&headers, "x-frame-options"), Some("DENY"));
    assert_eq!(
        header_value(&headers, "content-security-policy"),
        Some("frame-ancestors 'none'")
    );
    let (status, _, _) = runtime.block_on(http_get(
        &client,
        &format!("{trusted_origin}/__orqella/scoped/{token_a}/module/m/other/"),
        &[],
    ));
    assert_eq!(status, 404);
    let (status, _, _) = runtime.block_on(http_get(
        &client,
        &format!("{trusted_origin}/__orqella/scoped/{token_a}/module/__orqella/session"),
        &[],
    ));
    assert_eq!(status, 404);
    for (path, expected) in [
        ("/", 200),
        ("/__orqella/view/v1", 200),
        ("/__orqella/view-assets/host.js", 200),
        ("/assets/theme.css", 200),
        ("/__orqella/recovery", 404),
        ("/__orqella/view-assets/unknown.js", 404),
        ("/module-bootstrap.html", 404),
        ("/api/v1/info", 404),
    ] {
        let (status, _, _) =
            runtime.block_on(http_get(&client, &format!("{trusted_origin}{path}"), &[]));
        assert_eq!(status, expected, "trusted path {path}");
    }
    for (expected_status, method, path) in [
        (404, reqwest::Method::GET, "/__orqella/missing"),
        (405, reqwest::Method::OPTIONS, "/"),
    ] {
        let (status, headers, _) = runtime.block_on(http_method(
            &client,
            method,
            &format!("{trusted_origin}{path}"),
            &[],
        ));
        assert_eq!(status, expected_status, "trusted method/path {path}");
        assert_eq!(header_value(&headers, "x-frame-options"), Some("DENY"));
        assert_eq!(
            header_value(&headers, "content-security-policy"),
            Some("frame-ancestors 'none'")
        );
    }
    let (status, headers, _) =
        runtime.block_on(http_get(&client, &format!("{trusted_origin}/"), &[]));
    assert_eq!(status, 200);
    assert_eq!(
        header_value(&headers, "content-type"),
        Some("text/html; charset=utf-8")
    );
    assert_eq!(
        header_value(&headers, "content-security-policy"),
        Some(TRUSTED_CSP)
    );
    assert!(TRUSTED_CSP.contains("frame-ancestors 'none'"));
    assert_eq!(header_value(&headers, "x-frame-options"), Some("DENY"));
    assert_eq!(header_value(&headers, "cache-control"), Some("no-store"));
    assert_eq!(
        header_value(&headers, "x-content-type-options"),
        Some("nosniff")
    );
    let (status, headers, _) = runtime.block_on(http_get(
        &client,
        &format!("{trusted_origin}/__orqella/view-assets/host.js"),
        &[],
    ));
    assert_eq!(status, 200);
    assert_eq!(
        header_value(&headers, "content-security-policy"),
        Some(TRUSTED_SCRIPT_CSP)
    );
    assert_eq!(header_value(&headers, "x-frame-options"), Some("DENY"));
    assert_eq!(
        header_value(&headers, "content-type"),
        Some("text/javascript; charset=utf-8")
    );
    let (status, headers, _) = runtime.block_on(http_get(
        &client,
        &format!("{trusted_origin}/assets/theme.css"),
        &[],
    ));
    assert_eq!(status, 200);
    assert_eq!(header_value(&headers, "x-frame-options"), Some("DENY"));
    assert!(
        header_value(&headers, "content-security-policy")
            .is_some_and(|value| value.contains("frame-ancestors 'none'"))
    );
    let expected_work_csp = work_csp(&trusted_origin);
    assert!(
        expected_work_csp.ends_with(&format!("frame-ancestors {trusted_origin}")),
        "{expected_work_csp}"
    );
    let work_host = format!(
        "m-0123456789abcdef-0123456789abcdef01234567.w-{}.modules.orqella.localhost:{port}",
        record_a.work_token
    );
    let work_origin = format!("http://{work_host}");
    for (path, expected) in [
        ("/", 404),
        ("/__orqella/view-assets/host.js", 404),
        ("/__orqella/session", 404),
        ("/module-bootstrap.html", 200),
        ("/module-bootstrap.js", 200),
        ("/module-sw.js", 200),
        ("/module-bridge.js", 200),
        ("/favicon.ico", 204),
        ("/m/sample/data.txt", 200),
        ("/m/other/", 404),
        ("/assets/theme.css", 200),
    ] {
        let (status, headers, body) = runtime.block_on(http_get(
            &client,
            &format!("{work_origin}{path}"),
            &[("Cookie", "evil=1")],
        ));
        assert_eq!(status, expected, "work path {path}");
        if matches!(
            path,
            "/module-bootstrap.html"
                | "/module-bootstrap.js"
                | "/module-sw.js"
                | "/module-bridge.js"
        ) {
            assert!(
                headers.iter().any(|(name, value)| {
                    name == "content-security-policy" && value == &expected_work_csp
                }),
                "work bootstrap CSP for {path}: {headers:?}"
            );
            assert!(headers.iter().all(|(name, _)| name != "x-frame-options"));
        }
        if path == "/m/sample/data.txt" {
            assert_eq!(body, b"fixture-fetch-ok");
        }
    }

    // Wrong WebSocket origin is refused before any upstream socket.
    let wrong_ws = runtime.block_on(async {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        let url = format!(
            "ws://{}/__orqella/scoped/{token_a}/module/m/sample/ws/echo",
            state.trusted_host
        );
        let mut request = url.as_str().into_client_request().unwrap();
        request
            .headers_mut()
            .insert("origin", "http://evil.invalid".parse().unwrap());
        tokio_tungstenite::connect_async(request).await
    });
    assert!(matches!(
        wrong_ws,
        Err(tokio_tungstenite::tungstenite::Error::Http(response)) if response.status().as_u16() == 403
    ));

    // Second duplicate window for the same approval/module gets its own work
    // origin, token, DOM root and checkpoint row.
    let intent_b = WindowIntentId::new();
    let descriptor_b = runtime.block_on(activate_window(
        &fixture, &owner, action, intent_b, &module, &machine,
    ));
    let (record_b, window_b) = build_window(&state, descriptor_b, &webkit_dir, observer.clone());
    let observer_b = wait_observer(&window_b, Duration::from_secs(45));
    assert!(record_b.is_attached());
    assert_window_mounted(&window_b, &record_b, port);
    let report_b = report_for_work(&observer_b, &record_b, port);
    assert_module_report(report_b);
    assert_ne!(record_a.token, record_b.token);
    assert_ne!(record_a.work_token, record_b.work_token);
    assert_ne!(report_a["marker"], report_b["marker"]);
    let rows_two = read_idb(&window_b);
    assert_eq!(
        rows_two.len(),
        2,
        "expected two checkpoint rows: {rows_two:?}"
    );
    let roots: std::collections::BTreeSet<_> = rows_two
        .iter()
        .filter_map(|row| row["root"].as_str())
        .collect();
    let markers: std::collections::BTreeSet<_> = rows_two
        .iter()
        .filter_map(|row| row["state"]["marker"].as_str())
        .collect();
    assert_eq!(roots.len(), 2);
    assert_eq!(markers.len(), 2);
    write_expected_rows(&expected_file, &rows_two);

    // Narrow control channel round-trips against the real Surface Host.
    let suspend = run_pumped(
        &runtime,
        {
            let record = record_a.clone();
            async move { record.send_control(ControlMethod::Suspend, None).await }
        },
        Duration::from_secs(20),
    )
    .expect("suspend control pump");
    assert_eq!(
        suspend,
        Ok(ControlResult::Suspend {
            ok: true,
            state: "suspended".into()
        })
    );
    let after_suspend = summary(&window_a, &record_a);
    assert_eq!(after_suspend["iframePresent"], true, "{after_suspend}");
    assert_eq!(record_a.phase(), WindowPhase::Paused);
    let (status, _, _) = runtime.block_on(http_get(
        &client,
        &format!(
            "{trusted_origin}/__orqella/scoped/{}/host/__orqella/session",
            record_a.token
        ),
        &[],
    ));
    assert_eq!(status, 503, "paused window host route must fail closed");
    let (status, _, _) = runtime.block_on(http_get(
        &client,
        &format!("{work_origin}/m/sample/data.txt"),
        &[],
    ));
    assert_eq!(status, 503, "paused window module route must fail closed");

    // Closing the first window leaves the duplicate window, its capability
    // route and Core recovery data intact.
    window_a.close();
    assert!(pump_until(Duration::from_secs(15), || {
        record_a.phase() == WindowPhase::Disposed
            && state.windows.lookup_token(&record_a.token).is_none()
    }));
    drop(window_a);
    assert_eq!(owner.dispatch_permit_count(intent_a), 0);
    let (status, _, _) = runtime.block_on(http_get(
        &client,
        &format!(
            "{trusted_origin}/__orqella/scoped/{}/host/__orqella/session",
            record_a.token
        ),
        &[],
    ));
    assert_eq!(status, 404);
    let (status, _, _) = runtime.block_on(http_get(
        &client,
        &format!(
            "{trusted_origin}/__orqella/scoped/{}/host/__orqella/session",
            record_b.token
        ),
        &[],
    ));
    assert_eq!(status, 200);
    assert_eq!(read_idb(&window_b).len(), 2);

    window_b.close();
    assert!(pump_until(Duration::from_secs(15), || {
        record_b.phase() == WindowPhase::Disposed
            && state.windows.lookup_token(&record_b.token).is_none()
    }));
    drop(window_b);
    assert_eq!(owner.dispatch_permit_count(intent_b), 0);
    assert_eq!(
        owner.window_snapshot(intent_a).unwrap().state,
        WindowState::Closed
    );
    assert_eq!(
        owner.window_snapshot(intent_b).unwrap().state,
        WindowState::Closed
    );
    assert_eq!(windows.count(), 0);

    // Port collision and missing metadata fail closed while preserving data.
    check_collision_preserves_data(port);

    // Let WebKit finish flushing IndexedDB/profile files, then shut down.
    pump_until(Duration::from_millis(800), || false);
    runtime.block_on(listener.shutdown());
    assert!(
        std::fs::read_dir(&webkit_dir).unwrap().next().is_some(),
        "persistent WebKit profile should contain data"
    );
    let persisted: Profile =
        serde_json::from_slice(&std::fs::read(&profile_path).unwrap()).unwrap();
    assert_eq!(persisted.scoped_host_port, Some(port));
    let _ = profile;
}

fn run_restart_phase() {
    let profile_dir = PathBuf::from(
        std::env::var("ORQELLA_BRIDGE_TEST_PROFILE_DIR").expect("ORQELLA_BRIDGE_TEST_PROFILE_DIR"),
    );
    let expected_file = PathBuf::from(
        std::env::var("ORQELLA_BRIDGE_TEST_EXPECT_FILE").expect("ORQELLA_BRIDGE_TEST_EXPECT_FILE"),
    );
    let module = std::env::var("ORQELLA_TEST_MODULE").unwrap_or_else(|_| "sample".into());
    let machine = std::env::var("ORQELLA_TEST_MACHINE").expect("ORQELLA_TEST_MACHINE");
    let profile_path = profile_dir.join("profile.json");
    let webkit_dir = profile_dir.join(WEBKIT_PROFILE_DIR_NAME);
    let before_profile = std::fs::read(&profile_path).expect("profile.json from main phase");
    let mut profile: Profile = serde_json::from_slice(&before_profile).unwrap();
    let persisted_port = profile
        .scoped_host_port
        .expect("main phase persisted scoped port");
    assert!(webkit_dir.is_dir());
    let expected: Vec<Value> =
        serde_json::from_slice(&std::fs::read(&expected_file).unwrap()).unwrap();
    assert_eq!(expected.len(), 2);

    if !gtk::is_initialized() {
        gtk::init().expect("GTK init");
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let fixture = Arc::new(runtime.block_on(ExternalRealDaemonFixture::from_env()));
    let coordinator: Arc<FixtureCoordinator> = fixture.coordinator();
    let owner: Arc<FixtureOwner> =
        Arc::new(ScopedHostOwner::new_with_new_registry(coordinator).unwrap());
    let backend: Arc<dyn ScopedHostBackend> = owner.clone();
    let guard = prepare_profile_port(&mut profile, &profile_path, &webkit_dir)
        .expect("reopen persisted scoped host port");
    assert_eq!(guard.port(), persisted_port);
    assert_eq!(profile.scoped_host_port, Some(persisted_port));
    assert_eq!(
        std::fs::read(&profile_path).unwrap(),
        before_profile,
        "reopen must not rewrite persisted metadata"
    );
    let windows = WindowTable::new();
    let listener = runtime
        .block_on(ScopedHostListener::start(
            guard,
            backend.clone(),
            windows.clone(),
        ))
        .unwrap();
    let port = listener.port();
    assert_eq!(port, persisted_port);
    let state = listener.state();
    let observer = observer_script(&state.trusted_origin);

    let action = runtime.block_on(fixture.remember(&module));
    let intent = WindowIntentId::new();
    let descriptor = runtime.block_on(activate_window(
        &fixture, &owner, action, intent, &module, &machine,
    ));
    let (record, window) = build_window(&state, descriptor, &webkit_dir, observer);
    let _ = wait_observer(&window, Duration::from_secs(45));
    assert!(record.is_attached());
    assert_window_mounted(&window, &record, port);
    let rows = read_idb(&window);
    for old in &expected {
        let root = old["root"].as_str().unwrap();
        let marker = old["marker"].as_str().unwrap();
        let row = rows
            .iter()
            .find(|row| row["root"] == root)
            .unwrap_or_else(|| {
                panic!("checkpoint row {root} is not visible after restart: {rows:?}")
            });
        assert_eq!(row["state"]["marker"], marker);
    }
    window.close();
    assert!(pump_until(Duration::from_secs(15), || {
        record.phase() == WindowPhase::Disposed
            && state.windows.lookup_token(&record.token).is_none()
    }));
    drop(window);
    assert_eq!(owner.dispatch_permit_count(intent), 0);
    runtime.block_on(listener.shutdown());
}

#[test]
#[ignore = "requires disposable Sway/WebKit and real Core daemon fixture from tests/native-scoped-bridge.sh"]
fn production_scoped_bridge_real_webkit() {
    let phase = std::env::var("ORQELLA_BRIDGE_TEST_PHASE").unwrap_or_else(|_| "main".into());
    if phase == "restart" {
        run_restart_phase();
    } else {
        run_main_phase();
    }
}

// Keep the early compile-time check that these production seams are used from
// the real harness, not a fixture-only substitute.
const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Arc<ListenerState>>();
    assert_send_sync::<WindowRecord>();
    let _ = StdTcpListener::bind((Ipv4Addr::LOCALHOST, 0));
};
