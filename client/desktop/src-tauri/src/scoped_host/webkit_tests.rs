//! Ignored real-WebKit production lifecycle harness.
//!
//! Runs the real profile_port + assets + listener + isolated bridge + GTK/wry
//! window + lifecycle stack under headless Sway against a disposable real Core
//! daemon and module fixture. It intentionally uses `#[ignore]` and is invoked
//! by `tests/native-scoped-bridge.sh`.

use super::assets::{TRUSTED_CSP, TRUSTED_SCRIPT_CSP, work_csp};
use super::bridge::{
    ControlResult, NATIVE_WORLD_NAME, ScopedHostBackend, WindowPhase, WindowRecord,
};
use super::lease::WindowState;
use super::lifecycle::{CommitTestGate, HiddenPurgeExecutor, LifecycleHooks};
use super::listener::ListenerState;
use super::owner::ScopedHostOwner;
use super::profile_port::{ProfilePortError, WEBKIT_PROFILE_DIR_NAME, prepare_profile_port};
use super::runtime::{
    GtkNativeWindowHost, MainThreadDispatcher, ProductionHiddenPurgeExecutor,
    ProductionNativeWindowHost, RememberedConfirmPhase, RememberedForgetPhase,
    RememberedOpenRequest, RememberedOpenState, ScopedConnectionCell, ScopedHostRuntime,
    gtk_test_window_handle,
};
use super::window::{ScopedHostWindow, evaluate_script, evaluate_script_in_world};
use crate::Profile;
use crate::approval_coordinator::tests::{
    FakeVault, PersistentExternalRealDaemonFixture, StaticProbe,
};
use crate::approval_coordinator::{LocalConnectionProbe, LocalDaemonTransport, WindowIntentId};
use crate::scoped_approvals::{
    ApprovalPersistence, CredentialVault, FilePersistence, ForgetProgress,
};
use serde_json::{Value, json};
use std::net::{Ipv4Addr, TcpListener as StdTcpListener};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::TryRecvError;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use uuid::Uuid;

type OwnerCoordinator = crate::approval_coordinator::ApprovalCoordinator<
    FilePersistence,
    FakeVault,
    LocalDaemonTransport<StaticProbe>,
>;
type FixtureOwner = ScopedHostOwner<FilePersistence, FakeVault, StaticProbe>;
type HarnessRuntime =
    ScopedHostRuntime<FilePersistence, FakeVault, StaticProbe, ProductionNativeWindowHost>;

type MainThreadJob = Box<dyn FnOnce() + Send + 'static>;
type MainThreadChannel = (
    Mutex<std::sync::mpsc::Sender<MainThreadJob>>,
    Mutex<std::sync::mpsc::Receiver<MainThreadJob>>,
);

static MAIN_THREAD_CHANNEL: OnceLock<MainThreadChannel> = OnceLock::new();

fn main_thread_channel() -> &'static MainThreadChannel {
    MAIN_THREAD_CHANNEL.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel();
        (Mutex::new(tx), Mutex::new(rx))
    })
}

fn test_main_thread_dispatcher() -> MainThreadDispatcher {
    MainThreadDispatcher::custom(|job| {
        main_thread_channel()
            .0
            .lock()
            .map_err(|_| "main-thread test queue unavailable".to_owned())?
            .send(job)
            .map_err(|_| "main-thread test queue closed".to_owned())
    })
}

fn drain_main_thread_jobs() {
    loop {
        let job = {
            let guard = main_thread_channel().1.lock().expect("main job receiver");
            guard.try_recv()
        };
        let Ok(job) = job else {
            break;
        };
        job();
    }
}

fn pump_main_context_once() {
    drain_main_thread_jobs();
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
        drain_main_thread_jobs();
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
        pump_main_context_once();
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
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn eval_json(window: &ScopedHostWindow, script: &str) -> Value {
    let raw =
        evaluate_script(window, script).unwrap_or_else(|error| panic!("eval failed: {error}"));
    serde_json::from_str(&raw).unwrap_or_else(|error| panic!("invalid JSON `{raw}`: {error}"))
}

fn module_command(window: &ScopedHostWindow, action: &str, value: Option<&str>) -> Value {
    let id = format!("cmd-{}", Uuid::new_v4().simple());
    let id_json = serde_json::to_string(&id).unwrap();
    let action_json = serde_json::to_string(action).unwrap();
    let value_json = serde_json::to_string(&value).unwrap();
    let script = format!(
        r#"JSON.stringify((() => {{
  window.__bridgeCommandResult = null;
  const id = {id_json};
  const handler = (event) => {{
    const data = event.data;
    if (data && data.type === "orqella:bridge-test-command-result" && data.id === id) {{
      window.__bridgeCommandResult = data;
      window.removeEventListener("message", handler);
    }}
  }};
  window.addEventListener("message", handler);
  const frame = document.querySelector("main iframe");
  if (!frame || !frame.contentWindow) return {{ sent: false }};
  frame.contentWindow.postMessage({{
    type: "orqella:bridge-test-command", id, action: {action_json}, value: {value_json}
  }}, "*");
  return {{ sent: true }};
}})())"#
    );
    let sent = eval_json(window, &script);
    assert_eq!(sent["sent"], true, "{sent}");
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        pump_main_context_once();
        let raw = evaluate_script(
            window,
            "JSON.stringify(window.__bridgeCommandResult || null)",
        )
        .unwrap_or_else(|error| panic!("command poll failed: {error}"));
        if raw != "null" && raw != "undefined" {
            let value: Value = serde_json::from_str(&raw).unwrap();
            assert_eq!(value["ok"], true, "module command failed: {value}");
            return value;
        }
        if Instant::now() >= deadline {
            panic!("module command {action} timed out");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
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
    mainChildren: document.querySelector("main")?.children.length ?? -1,
    retryHidden: document.querySelector("#retry")?.hidden ?? null,
    retryText: document.querySelector("#retry")?.textContent || "",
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

struct MountedWindow {
    intent: WindowIntentId,
    record: Arc<WindowRecord>,
    window: Rc<ScopedHostWindow>,
    observer: Value,
    report: Value,
}

fn mount_window<P, V, C>(
    runtime: &tokio::runtime::Runtime,
    manager: &Arc<ScopedHostRuntime<P, V, C, ProductionNativeWindowHost>>,
    action: Uuid,
    module: &str,
    duplicate: bool,
) -> MountedWindow
where
    P: ApprovalPersistence + Send + Sync + 'static,
    V: CredentialVault + Send + Sync + 'static,
    C: LocalConnectionProbe + 'static,
{
    let opened = run_pumped(
        runtime,
        {
            let manager = manager.clone();
            let module = module.to_owned();
            async move {
                manager
                    .open(RememberedOpenRequest {
                        action: Some(action),
                        module,
                        duplicate,
                    })
                    .await
            }
        },
        Duration::from_secs(45),
    )
    .expect("open manager pump")
    .expect("open managed scoped window");
    assert_eq!(opened.state, RememberedOpenState::Opened);
    let intent = opened.intent;
    let record = manager
        .lifecycle()
        .window_record(intent)
        .expect("opened record");
    let window = gtk_test_window_handle(intent).expect("managed GTK window handle");
    let observer = wait_observer(&window, Duration::from_secs(45));
    assert!(record.is_attached(), "adapter attach was not acknowledged");
    assert_eq!(record.phase(), WindowPhase::Open);
    assert_eq!(record.attach_state().unwrap()["phase"], "authorized");
    assert_window_mounted(&window, &record, manager.port());
    let report = report_for_work(&observer, &record, manager.port()).clone();
    assert_module_report(&report);
    MountedWindow {
        intent,
        record,
        window,
        observer,
        report,
    }
}

fn close_mounted(runtime: &tokio::runtime::Runtime, mounted: MountedWindow) {
    let record = mounted.record.clone();
    mounted.window.close();
    assert!(pump_until(Duration::from_secs(15), || {
        record.phase() == WindowPhase::Disposed
    }));
    drop(mounted.window);
    let _ = runtime;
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

fn assert_framing_denial(headers: &[(String, String)]) {
    assert_eq!(header_value(headers, "x-frame-options"), Some("DENY"));
    assert!(
        headers
            .iter()
            .any(|(name, value)| name == "content-security-policy"
                && value.contains("frame-ancestors 'none'")),
        "{headers:?}"
    );
}

fn rows_by_root(rows: &[Value], roots: &[String]) -> Vec<Value> {
    rows.iter()
        .filter(|row| {
            row["root"]
                .as_str()
                .is_some_and(|root| roots.iter().any(|item| item == root))
        })
        .cloned()
        .collect()
}

fn run_main_phase() {
    let profile_dir = PathBuf::from(
        std::env::var("ORQELLA_BRIDGE_TEST_PROFILE_DIR").expect("ORQELLA_BRIDGE_TEST_PROFILE_DIR"),
    );
    let config_dir = PathBuf::from(
        std::env::var("ORQELLA_BRIDGE_TEST_CONFIG_DIR").expect("ORQELLA_BRIDGE_TEST_CONFIG_DIR"),
    );
    let expected_file = PathBuf::from(
        std::env::var("ORQELLA_BRIDGE_TEST_EXPECT_FILE").expect("ORQELLA_BRIDGE_TEST_EXPECT_FILE"),
    );
    let module = std::env::var("ORQELLA_TEST_MODULE").unwrap_or_else(|_| "sample".into());
    let machine = std::env::var("ORQELLA_TEST_MACHINE").expect("ORQELLA_TEST_MACHINE");
    let profile_path = profile_dir.join("profile.json");
    let webkit_dir = profile_dir.join(WEBKIT_PROFILE_DIR_NAME);
    std::fs::create_dir_all(&profile_dir).unwrap();
    std::fs::create_dir_all(&config_dir).unwrap();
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
    let fixture =
        Arc::new(runtime.block_on(PersistentExternalRealDaemonFixture::from_env(&config_dir)));
    let coordinator: Arc<OwnerCoordinator> = fixture.coordinator();
    let clock_now = Arc::new(Mutex::new(Instant::now()));
    let clock_for_owner = clock_now.clone();
    let owner: Arc<FixtureOwner> = Arc::new(
        ScopedHostOwner::new_with_test_clock(coordinator, move || {
            *clock_for_owner.lock().expect("test clock")
        })
        .unwrap(),
    );
    let backend: Arc<dyn ScopedHostBackend> = owner.clone();

    let mut profile = Profile::default();
    let guard = prepare_profile_port(&mut profile, &profile_path, &webkit_dir)
        .expect("allocate/persist fresh scoped host port");
    let persisted_port = profile.scoped_host_port.expect("persisted scoped port");
    assert_eq!(guard.port(), persisted_port);
    let home_state = Arc::new(crate::AppState::new());
    let acquire_state = home_state.clone();
    let release_state = home_state.clone();
    let hooks = LifecycleHooks::new(
        move || crate::acquire_native_window(&acquire_state),
        move || crate::release_native_window(&release_state),
    );
    let connection = Arc::new(ScopedConnectionCell::new());
    let _snapshot = connection.publish_local(machine.clone());
    let start_webkit = webkit_dir.clone();
    let manager = Arc::new(
        run_pumped(
            &runtime,
            {
                let owner = owner.clone();
                let connection = connection.clone();
                let dispatcher = test_main_thread_dispatcher();
                let hidden: Arc<dyn HiddenPurgeExecutor> = Arc::new(
                    ProductionHiddenPurgeExecutor::with_dispatcher(dispatcher.clone()),
                );
                let host = Arc::new(GtkNativeWindowHost::for_test(
                    dispatcher,
                    Some(Arc::new(|origin: &str| observer_script(origin))),
                ));
                async move {
                    HarnessRuntime::start(
                        owner,
                        guard,
                        start_webkit,
                        connection,
                        hooks,
                        hidden,
                        host,
                    )
                    .await
                }
            },
            Duration::from_secs(30),
        )
        .expect("initial manager start pump")
        .expect("initial scoped manager start"),
    );
    let lifecycle = manager.lifecycle();
    let port = manager.port();
    assert_eq!(port, persisted_port);
    let trusted_origin = manager.trusted_origin().to_owned();
    assert!(manager.startup_cleanup_outcomes().is_empty());
    assert!(lifecycle.startup_ready());
    println!("BRIDGE_TRUSTED_ORIGIN={trusted_origin}");
    let client = runtime.block_on(async {
        reqwest::Client::builder()
            .tls_certs_only([])
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap()
    });

    // Initial mount uses the full-proof redeemed lease + pre-activation, then
    // real adapter attach. Two siblings share action/scope; unrelated action
    // survives Forget.
    let action_a = runtime.block_on(fixture.remember(&module));
    let window_a1 = mount_window(&runtime, &manager, action_a, &module, false);
    let initial_revision = owner
        .window_snapshot(window_a1.intent)
        .unwrap()
        .active
        .unwrap()
        .session_revision;
    let initial_generation = owner
        .window_snapshot(window_a1.intent)
        .unwrap()
        .active
        .unwrap()
        .lease_generation;
    let a1_info = module_command(&window_a1.window, "set-draft", Some("renew-draft"));
    assert_eq!(a1_info["draft"], "renew-draft");
    assert_eq!(a1_info["bootId"], window_a1.report["bootId"]);
    let a1_marker = a1_info["marker"].as_str().unwrap().to_owned();
    let a1_boot = a1_info["bootId"].as_str().unwrap().to_owned();
    let rows_after_a1 = read_idb(&window_a1.window);
    let a1_row = rows_after_a1
        .iter()
        .find(|row| row["state"]["marker"] == a1_marker.as_str())
        .cloned()
        .expect("a1 checkpoint row");
    let a1_root = a1_row["root"].as_str().unwrap().to_owned();
    assert_eq!(a1_row["state"]["draft"], "renew-draft");

    let focused = run_pumped(
        &runtime,
        {
            let manager = manager.clone();
            let module = module.clone();
            async move {
                manager
                    .open(RememberedOpenRequest {
                        action: Some(action_a),
                        module,
                        duplicate: false,
                    })
                    .await
            }
        },
        Duration::from_secs(15),
    )
    .expect("ordinary focus pump")
    .expect("ordinary focus");
    assert_eq!(focused.state, RememberedOpenState::Focused);
    assert_eq!(focused.intent, window_a1.intent);
    assert_eq!(lifecycle.window_count(), 1);
    assert_eq!(
        owner
            .window_snapshot(window_a1.intent)
            .unwrap()
            .active
            .unwrap()
            .lease_generation,
        initial_generation
    );
    let window_a2 = mount_window(&runtime, &manager, action_a, &module, true);
    assert_ne!(window_a1.record.token, window_a2.record.token);
    assert_ne!(window_a1.record.work_token, window_a2.record.work_token);
    assert_ne!(window_a1.report["marker"], window_a2.report["marker"]);
    let a2_info = module_command(&window_a2.window, "set-draft", Some("sibling-draft"));
    let a2_marker = a2_info["marker"].as_str().unwrap().to_owned();
    let a2_root = read_idb(&window_a2.window)
        .iter()
        .find(|row| row["state"]["marker"] == a2_marker.as_str())
        .and_then(|row| row["root"].as_str())
        .expect("a2 checkpoint row")
        .to_owned();
    assert_eq!(read_idb(&window_a2.window).len(), 2);
    assert!(crate::native_windows_keep_launcher_alive(&home_state));
    assert_eq!(lifecycle.window_count(), 2);

    // Raw trusted/work headers + simple session assertions against real daemon.
    let token_a = window_a1.record.token.clone();
    let (status, headers, body) = runtime.block_on(http_get(
        &client,
        &format!("{trusted_origin}/__orqella/scoped/{token_a}/host/__orqella/session"),
        &[],
    ));
    assert_eq!(status, 200);
    let session: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(session["privileged"], true);
    assert_framing_denial(&headers);
    let expected_work_csp = work_csp(&trusted_origin);
    let work_host = format!(
        "m-0123456789abcdef-0123456789abcdef01234567.w-{}.modules.orqella.localhost:{port}",
        window_a1.record.work_token
    );
    let work_origin = format!("http://{work_host}");
    let (status, headers, _body) = runtime.block_on(http_get(
        &client,
        &format!("{work_origin}/module-bootstrap.html"),
        &[],
    ));
    assert_eq!(status, 200);
    assert_eq!(
        header_value(&headers, "content-security-policy"),
        Some(expected_work_csp.as_str())
    );
    assert_eq!(header_value(&headers, "x-frame-options"), None);
    let (status, headers, _) =
        runtime.block_on(http_get(&client, &format!("{trusted_origin}/"), &[]));
    assert_eq!(status, 200);
    assert_eq!(
        header_value(&headers, "content-security-policy"),
        Some(TRUSTED_CSP)
    );
    assert_framing_denial(&headers);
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
    assert_framing_denial(&headers);
    let (status, headers, _) = runtime.block_on(http_get(
        &client,
        &format!("{trusted_origin}/__orqella/native/purge"),
        &[],
    ));
    assert_eq!(status, 200);
    assert_framing_denial(&headers);
    let (status, headers, _) = runtime.block_on(http_get(
        &client,
        &format!("{trusted_origin}/__orqella/missing"),
        &[],
    ));
    assert_eq!(status, 404);
    assert_framing_denial(&headers);
    let (status, headers, _) = runtime.block_on(http_method(
        &client,
        reqwest::Method::OPTIONS,
        &format!("{trusted_origin}/"),
        &[],
    ));
    assert_eq!(status, 405);
    assert_framing_denial(&headers);
    let (status, _, body) = runtime.block_on(http_get(
        &client,
        &format!("{work_origin}/m/sample/data.txt"),
        &[],
    ));
    assert_eq!(status, 200);
    assert_eq!(body, b"fixture-fetch-ok");

    // Two-phase renewal: real native suspend -> JS suspend -> candidate proof
    // -> verifyAdopt -> native activate_candidate -> commitAdopt; same DOM
    // draft and checkpoint root survive with no iframe remount.
    let commit_gate = Arc::new(CommitTestGate::new());
    lifecycle.set_commit_test_gate(Some(commit_gate.clone()));
    let renew_task = runtime.spawn({
        let manager = manager.clone();
        async move { manager.renew(window_a1.intent).await }
    });
    run_pumped(
        &runtime,
        {
            let gate = commit_gate.clone();
            async move { gate.wait_reached().await }
        },
        Duration::from_secs(45),
    )
    .expect("held commit reach pump");
    assert_eq!(window_a1.record.phase(), WindowPhase::Committing);
    assert_eq!(
        owner.window_snapshot(window_a1.intent).unwrap().state,
        WindowState::Active
    );
    // Between native candidate activation and exact JS CommitAdopt ack:
    // module work-origin HTTP and trusted capability module HTTP/WS stay barred,
    // while trusted-host validation routes remain available for JS watches.
    let (status, _, _) = runtime.block_on(http_get(
        &client,
        &format!("{work_origin}/m/sample/data.txt"),
        &[],
    ));
    assert_eq!(
        status, 503,
        "work module HTTP must be barred during Committing"
    );
    let (status, _, _) = runtime.block_on(http_get(
        &client,
        &format!(
            "{trusted_origin}/__orqella/scoped/{}/module/m/sample/data.txt",
            window_a1.record.token
        ),
        &[],
    ));
    assert_eq!(
        status, 503,
        "capability module HTTP must be barred during Committing"
    );
    let (status, _, _) = runtime.block_on(http_get(
        &client,
        &format!(
            "{trusted_origin}/__orqella/scoped/{}/host/__orqella/session",
            window_a1.record.token
        ),
        &[],
    ));
    assert_eq!(
        status, 200,
        "trusted host proof route must remain available during Committing"
    );
    let (status, _, _) = runtime.block_on(http_get(
        &client,
        &format!("{trusted_origin}/__orqella/native/purge"),
        &[],
    ));
    assert_eq!(
        status, 200,
        "trusted hidden-purge static route must remain available during Committing"
    );
    let (status, _, _) = runtime.block_on(http_get(
        &client,
        &format!("{work_origin}/module-bootstrap.html"),
        &[],
    ));
    assert_eq!(
        status, 503,
        "work bootstrap static asset must be barred during Committing"
    );
    let ws_during_commit = runtime.block_on(async {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        let url = format!(
            "ws://{}/__orqella/scoped/{}/module/m/sample/ws/echo",
            trusted_origin.strip_prefix("http://").unwrap(),
            window_a1.record.token
        );
        let mut request = url.as_str().into_client_request().unwrap();
        request
            .headers_mut()
            .insert("origin", trusted_origin.parse().unwrap());
        tokio_tungstenite::connect_async(request).await
    });
    assert!(matches!(
        ws_during_commit,
        Err(tokio_tungstenite::tungstenite::Error::Http(response)) if response.status().as_u16() == 503
    ));
    commit_gate.release();
    let renewed = run_pumped(
        &runtime,
        async move { renew_task.await.expect("renew join") },
        Duration::from_secs(45),
    )
    .expect("renew pump")
    .expect("renew lifecycle");
    lifecycle.set_commit_test_gate(None);
    assert_eq!(renewed.state, WindowState::Active);
    assert_eq!(window_a1.record.phase(), WindowPhase::Open);
    let (status, _, _) = runtime.block_on(http_get(
        &client,
        &format!("{work_origin}/module-bootstrap.html"),
        &[],
    ));
    assert_eq!(
        status, 200,
        "work bootstrap static asset resumes after exact commit ack"
    );
    let (status, _, body) = runtime.block_on(http_get(
        &client,
        &format!("{work_origin}/m/sample/data.txt"),
        &[],
    ));
    assert_eq!(status, 200, "module HTTP resumes after exact commit ack");
    assert_eq!(body, b"fixture-fetch-ok");
    let snapshot_after = owner.window_snapshot(window_a1.intent).unwrap();
    assert_eq!(snapshot_after.state, WindowState::Active);
    let renewed_revision = snapshot_after
        .active
        .as_ref()
        .unwrap()
        .session_revision
        .clone();
    assert_eq!(renewed.revision.as_deref(), Some(renewed_revision.as_str()));
    assert_eq!(
        renewed.purge_scope.as_ref(),
        Some(&window_a1.record.descriptor.purge_scope)
    );
    assert!(
        snapshot_after.active.as_ref().unwrap().lease_generation > initial_generation,
        "candidate must activate a new lease generation"
    );
    let a1_after = module_command(&window_a1.window, "info", None);
    assert_eq!(a1_after["marker"], a1_marker.as_str());
    assert_eq!(a1_after["bootId"], a1_boot.as_str());
    assert_eq!(a1_after["draft"], "renew-draft");
    let rows_after_renew = read_idb(&window_a1.window);
    let a1_row_after = rows_after_renew
        .iter()
        .find(|row| row["root"] == a1_root.as_str())
        .cloned()
        .expect("a1 row retained after renewal");
    assert_eq!(a1_row_after["state"]["marker"], a1_marker.as_str());
    assert_eq!(a1_row_after["state"]["draft"], "renew-draft");
    assert_eq!(
        summary(&window_a1.window, &window_a1.record)["iframePresent"],
        true
    );
    let _ = initial_revision;

    // Changed pause retains copyable DOM; reload navigation is intercepted and
    // requires an explicit fresh Reopen intent/token/root. Old checkpoint rows
    // survive old-slot close.
    let action_c = runtime.block_on(fixture.remember(&module));
    let window_c = mount_window(&runtime, &manager, action_c, &module, false);
    let c_info = module_command(&window_c.window, "set-draft", Some("changed-draft"));
    let c_marker = c_info["marker"].as_str().unwrap().to_owned();
    let c_boot = c_info["bootId"].as_str().unwrap().to_owned();
    let c_root = read_idb(&window_c.window)
        .iter()
        .find(|row| row["state"]["marker"] == c_marker.as_str())
        .and_then(|row| row["root"].as_str())
        .expect("changed row")
        .to_owned();
    let changed = run_pumped(
        &runtime,
        {
            let lifecycle = lifecycle.clone();
            let intent = window_c.intent;
            async move { lifecycle.mark_changed(intent).await }
        },
        Duration::from_secs(20),
    )
    .expect("changed pump")
    .expect("changed lifecycle");
    assert_eq!(changed.state, WindowState::Changed);
    assert_eq!(window_c.record.phase(), WindowPhase::Changed);
    let changed_summary = summary(&window_c.window, &window_c.record);
    assert_eq!(changed_summary["iframePresent"], true, "{changed_summary}");
    assert!(
        changed_summary["status"]
            .as_str()
            .unwrap_or_default()
            .contains("access changed"),
        "{changed_summary}"
    );
    assert_eq!(changed_summary["retryHidden"], false, "{changed_summary}");
    let c_during_changed = module_command(&window_c.window, "info", None);
    assert_eq!(c_during_changed["draft"], "changed-draft");
    assert_eq!(c_during_changed["marker"], c_marker.as_str());
    assert_eq!(c_during_changed["bootId"], c_boot.as_str());
    let (status, _, _) = runtime.block_on(http_get(
        &client,
        &format!(
            "{trusted_origin}/__orqella/scoped/{}/host/__orqella/session",
            window_c.record.token
        ),
        &[],
    ));
    assert_eq!(status, 503);
    let (status, _, _) = runtime.block_on(http_get(
        &client,
        &format!("{work_origin}/m/sample/data.txt"),
        &[],
    ));
    // Work module route here belongs to a1's origin (active), so verify c's
    // own work origin is gated.
    let c_work = format!(
        "http://m-0123456789abcdef-0123456789abcdef01234567.w-{}.modules.orqella.localhost:{port}",
        window_c.record.work_token
    );
    assert_eq!(status, 200);
    let (status, _, _) = runtime.block_on(http_get(
        &client,
        &format!("{c_work}/m/sample/data.txt"),
        &[],
    ));
    assert_eq!(status, 503);
    let _ = evaluate_script(&window_c.window, "location.reload(); 'requested';");
    assert!(pump_until(Duration::from_secs(10), || {
        lifecycle.take_reopen_requests().contains(&window_c.intent)
    }));
    let old_c_record = window_c.record.clone();
    let re_opened = run_pumped(
        &runtime,
        {
            let manager = manager.clone();
            let intent = window_c.intent;
            async move { manager.reopen(intent).await }
        },
        Duration::from_secs(45),
    )
    .expect("reopen pump")
    .expect("reopen lifecycle");
    assert_eq!(re_opened.state, RememberedOpenState::Opened);
    let reopen_intent = re_opened.intent;
    assert_ne!(reopen_intent, window_c.intent);
    let reopen_record = lifecycle
        .window_record(reopen_intent)
        .expect("reopened record");
    assert_ne!(reopen_record.token, window_c.record.token);
    // Same immutable approval scope is re-derived by the fresh lease, but
    // the intent/token/work origin/DOM root must be new.
    assert_eq!(
        reopen_record.descriptor.purge_scope,
        window_c.record.descriptor.purge_scope
    );
    assert_eq!(old_c_record.phase(), WindowPhase::Disposed);
    assert_eq!(
        owner.window_snapshot(window_c.intent).unwrap().state,
        WindowState::Closed
    );
    let reopen_window = gtk_test_window_handle(reopen_intent).expect("reopened GTK window handle");
    let reopen_observer = wait_observer(&reopen_window, Duration::from_secs(45));
    assert!(reopen_record.is_attached());
    assert_window_mounted(&reopen_window, &reopen_record, port);
    assert_module_report(report_for_work(&reopen_observer, &reopen_record, port));
    let reopen_info = module_command(&reopen_window, "info", None);
    assert_ne!(reopen_info["bootId"], c_boot);
    let rows_after_reopen = read_idb(&reopen_window);
    assert!(
        rows_after_reopen
            .iter()
            .any(|row| row["root"] == c_root.as_str()),
        "old checkpoint row must survive reopen without purge: {rows_after_reopen:?}"
    );
    window_c.window.close();
    let _ = pump_until(Duration::from_millis(300), || false);
    drop(window_c.window);

    // Lease expiry retains copyable draft; explicit renewal later adopts.
    let action_e = runtime.block_on(fixture.remember(&module));
    let window_e = mount_window(&runtime, &manager, action_e, &module, false);
    let e_info = module_command(&window_e.window, "set-draft", Some("expiry-draft"));
    let e_marker = e_info["marker"].as_str().unwrap().to_owned();
    let e_boot = e_info["bootId"].as_str().unwrap().to_owned();
    *clock_now.lock().unwrap() = Instant::now() + Duration::from_secs(400);
    run_pumped(
        &runtime,
        {
            let manager = manager.clone();
            async move { manager.poll_owner_events().await }
        },
        Duration::from_secs(20),
    )
    .expect("expiry poll")
    .expect("expiry lifecycle");
    assert_eq!(window_e.record.phase(), WindowPhase::Paused);
    assert_eq!(
        owner.window_snapshot(window_e.intent).unwrap().state,
        WindowState::Paused
    );
    let (status, _, _) = runtime.block_on(http_get(
        &client,
        &format!(
            "{trusted_origin}/__orqella/scoped/{}/host/__orqella/session",
            window_e.record.token
        ),
        &[],
    ));
    assert_eq!(status, 503);
    let e_work = format!(
        "http://m-0123456789abcdef-0123456789abcdef01234567.w-{}.modules.orqella.localhost:{port}",
        window_e.record.work_token
    );
    let (status, _, _) = runtime.block_on(http_get(
        &client,
        &format!("{e_work}/m/sample/data.txt"),
        &[],
    ));
    assert_eq!(status, 503);
    let e_paused = module_command(&window_e.window, "info", None);
    assert_eq!(e_paused["marker"], e_marker.as_str());
    assert_eq!(e_paused["draft"], "expiry-draft");
    assert_eq!(e_paused["bootId"], e_boot.as_str());
    let e_paused_summary = summary(&window_e.window, &window_e.record);
    assert_eq!(e_paused_summary["iframePresent"], true);
    assert!(
        e_paused_summary["status"]
            .as_str()
            .unwrap_or_default()
            .contains("Connection interrupted"),
        "actual JS suspend/pause state missing: {e_paused_summary}"
    );
    // No automatic resume.
    assert_eq!(window_e.record.phase(), WindowPhase::Paused);
    *clock_now.lock().unwrap() = Instant::now();
    let e_renewed = run_pumped(
        &runtime,
        {
            let manager = manager.clone();
            async move { manager.renew(window_e.intent).await }
        },
        Duration::from_secs(45),
    )
    .expect("expiry renew pump")
    .expect("expiry renew lifecycle");
    assert_eq!(e_renewed.state, WindowState::Active);
    let e_after = module_command(&window_e.window, "info", None);
    assert_eq!(e_after["bootId"], e_boot.as_str());
    assert_eq!(e_after["draft"], "expiry-draft");

    // Unrelated approval/window survives same-scope Forget.
    let action_u = runtime.block_on(fixture.remember(&module));
    let window_u = mount_window(&runtime, &manager, action_u, &module, false);
    let u_info = module_command(&window_u.window, "set-draft", Some("unrelated-survives"));
    let u_marker = u_info["marker"].as_str().unwrap().to_owned();
    let u_boot = u_info["bootId"].as_str().unwrap().to_owned();
    let u_rows = read_idb(&window_u.window);
    let u_row = u_rows
        .iter()
        .find(|row| row["state"]["marker"] == u_marker.as_str())
        .cloned()
        .expect("unrelated row");
    let u_root = u_row["root"].as_str().unwrap().to_owned();

    // Crash-before-local-ack action is created while hub is still online; its
    // Forget begins later without conceal/ack so restart must use hidden purge.
    let action_b = runtime.block_on(fixture.remember(&module));
    let window_b = mount_window(&runtime, &manager, action_b, &module, false);
    let b_info = module_command(&window_b.window, "set-draft", Some("crash-before-ack"));
    let b_marker = b_info["marker"].as_str().unwrap().to_owned();
    let b_rows = read_idb(&window_b.window);
    let b_root = b_rows
        .iter()
        .find(|row| row["state"]["marker"] == b_marker.as_str())
        .and_then(|row| row["root"].as_str())
        .expect("b row")
        .to_owned();

    // D012 exact-scope Forget with hub offline: both same-scope siblings
    // conceal and clear exact Core recovery rows; local ack durable while hub
    // revoke remains pending. Unrelated windows/rows survive.
    fixture.set_offline(true);
    let forget_a = run_pumped(
        &runtime,
        {
            let manager = manager.clone();
            async move { manager.forget(action_a).await }
        },
        Duration::from_secs(60),
    )
    .expect("forget pump")
    .expect("forget lifecycle");
    assert_eq!(forget_a.phase, RememberedForgetPhase::Pending);
    assert!(forget_a.local_purge_complete, "{forget_a:?}");
    assert!(!forget_a.hub_revoke_complete, "{forget_a:?}");
    let after_forget = run_pumped(
        &runtime,
        {
            let manager = manager.clone();
            async move { manager.list().await }
        },
        Duration::from_secs(20),
    )
    .expect("forget list pump")
    .expect("forget list");
    let a_summary = after_forget
        .iter()
        .find(|summary| summary.action == action_a)
        .expect("pending Forget summary");
    assert!(a_summary.local_purge_complete);
    assert!(!a_summary.hub_revoke_complete);
    assert_eq!(window_a1.record.phase(), WindowPhase::Concealed);
    assert_eq!(window_a2.record.phase(), WindowPhase::Concealed);
    let a1_hidden = summary(&window_a1.window, &window_a1.record);
    assert_eq!(a1_hidden["iframePresent"], false, "{a1_hidden}");
    assert_eq!(a1_hidden["mainChildren"], 0, "{a1_hidden}");
    let a2_hidden = summary(&window_a2.window, &window_a2.record);
    assert_eq!(a2_hidden["iframePresent"], false, "{a2_hidden}");
    let (status, _, _) = runtime.block_on(http_get(
        &client,
        &format!(
            "{trusted_origin}/__orqella/scoped/{}/host/__orqella/session",
            window_a1.record.token
        ),
        &[],
    ));
    assert_eq!(status, 503);
    let rows_after_forget = read_idb(&window_u.window);
    assert!(
        rows_by_root(&rows_after_forget, &[a1_root.clone(), a2_root.clone()]).is_empty(),
        "same-scope rows must be cleared: {rows_after_forget:?}"
    );
    assert!(
        rows_after_forget
            .iter()
            .any(|row| row["root"] == u_root.as_str()),
        "unrelated row must survive: {rows_after_forget:?}"
    );
    let u_after = module_command(&window_u.window, "info", None);
    assert_eq!(u_after["bootId"], u_boot.as_str());
    assert_eq!(u_after["draft"], "unrelated-survives");
    let pending_a = run_pumped(
        &runtime,
        {
            let backend = backend.clone();
            async move {
                let result = backend.pending_forget_target(action_a);
                (result, backend.pending_forget_targets())
            }
        },
        Duration::from_secs(10),
    )
    .expect("pending target pump");
    let (target_a, targets) = pending_a;
    let target_a = target_a.expect("pending target a");
    assert!(target_a.token.is_some());
    assert!(target_a.local_purge_complete);
    assert!(!target_a.hub_revoke_complete);
    assert!(
        targets
            .expect("targets")
            .iter()
            .any(|t| t.action == action_a)
    );

    // Close sibling windows preserves pending Forget metadata/other rows.
    close_mounted(&runtime, window_a1);
    close_mounted(&runtime, window_a2);

    // Crash-before-local-ack simulation: begin Forget directly, never conceal
    // or acknowledge, close the window and leave durable local_purge_complete
    // false for restart hidden purge cleanup.
    let begun_b = owner.begin_forget_with_revoke(action_b).unwrap();
    match &begun_b.progress {
        ForgetProgress::Pending {
            token: Some(_),
            local_purge_complete: false,
            hub_revoke_complete: false,
        } => {}
        other => panic!("unexpected crash pending progress: {other:?}"),
    }
    let target_b = owner.pending_forget_target(action_b).unwrap();
    assert!(!target_b.local_purge_complete);
    close_mounted(&runtime, window_b);
    let expected_state = json!({
        "survive": [{ "root": u_root, "marker": u_marker }],
        "purged_a": [a1_root, a2_root],
        "purged_b": [b_root],
        "action_a": action_a.to_string(),
        "action_b": action_b.to_string(),
        "action_u": action_u.to_string(),
    });
    write_expected_state(&expected_file, &expected_state);

    // Owner profile-generation change synchronously fences native registry and
    // must deliver actual JS copyable Changed UI (not skip because native phase
    // was already updated).
    fixture.set_profile_generation(2);
    run_pumped(
        &runtime,
        {
            let manager = manager.clone();
            async move { manager.poll_owner_events().await }
        },
        Duration::from_secs(25),
    )
    .expect("profile change poll")
    .expect("profile change lifecycle");
    assert_eq!(window_u.record.phase(), WindowPhase::Changed);
    assert_eq!(window_e.record.phase(), WindowPhase::Changed);
    assert_eq!(reopen_record.phase(), WindowPhase::Changed);
    let changed_u = summary(&window_u.window, &window_u.record);
    assert!(
        changed_u["status"]
            .as_str()
            .unwrap_or_default()
            .contains("access changed"),
        "actual JS markChanged state missing: {changed_u}"
    );
    assert_eq!(changed_u["retryHidden"], false, "{changed_u}");
    assert_eq!(changed_u["iframePresent"], true, "{changed_u}");
    let copy_u = module_command(&window_u.window, "info", None);
    assert_eq!(copy_u["bootId"], u_boot.as_str());
    assert_eq!(copy_u["draft"], "unrelated-survives");

    // Close unrelated window; Home predicate retires only after all accepted
    // scoped windows close. Hidden purge was never invoked in main phase.
    assert_eq!(lifecycle.window_count(), 3); // reopen + expiry + unrelated remain
    close_mounted(&runtime, window_u);
    reopen_window.close();
    assert!(pump_until(Duration::from_secs(15), || {
        reopen_record.phase() == WindowPhase::Disposed
    }));
    drop(reopen_window);
    window_e.window.close();
    assert!(pump_until(Duration::from_secs(15), || {
        window_e.record.phase() == WindowPhase::Disposed
    }));
    drop(window_e.window);
    assert_eq!(lifecycle.window_count(), 0);
    assert!(!crate::native_windows_keep_launcher_alive(&home_state));

    check_collision_preserves_data(port);
    fixture.set_offline(false);
    pump_until(Duration::from_millis(800), || false);
    run_pumped(
        &runtime,
        {
            let manager = manager.clone();
            async move { manager.shutdown().await }
        },
        Duration::from_secs(30),
    )
    .expect("manager shutdown pump");
    assert!(
        std::fs::read_dir(&webkit_dir).unwrap().next().is_some(),
        "persistent WebKit profile should contain data"
    );
    let pending_file = config_dir.join(crate::scoped_approvals::FILE_NAME);
    let bytes = std::fs::read(&pending_file).expect("durable scoped approval metadata");
    let text = String::from_utf8(bytes).unwrap();
    assert!(text.contains("forget_pending_revoke"));
    let persisted: Profile =
        serde_json::from_slice(&std::fs::read(&profile_path).unwrap()).unwrap();
    assert_eq!(persisted.scoped_host_port, Some(port));
    let _ = profile;
}

fn write_expected_state(path: &Path, value: &Value) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
}

fn run_restart_phase() {
    let profile_dir = PathBuf::from(
        std::env::var("ORQELLA_BRIDGE_TEST_PROFILE_DIR").expect("ORQELLA_BRIDGE_TEST_PROFILE_DIR"),
    );
    let config_dir = PathBuf::from(
        std::env::var("ORQELLA_BRIDGE_TEST_CONFIG_DIR").expect("ORQELLA_BRIDGE_TEST_CONFIG_DIR"),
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
    let expected: Value = serde_json::from_slice(&std::fs::read(&expected_file).unwrap()).unwrap();
    assert!(webkit_dir.is_dir());

    if !gtk::is_initialized() {
        gtk::init().expect("GTK init");
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let fixture =
        Arc::new(runtime.block_on(PersistentExternalRealDaemonFixture::from_env(&config_dir)));
    let coordinator: Arc<OwnerCoordinator> = fixture.coordinator();
    let clock_now = Arc::new(Mutex::new(Instant::now()));
    let clock_for_owner = clock_now.clone();
    let owner: Arc<FixtureOwner> = Arc::new(
        ScopedHostOwner::new_with_test_clock(coordinator, move || {
            *clock_for_owner.lock().expect("test clock")
        })
        .unwrap(),
    );
    let guard = prepare_profile_port(&mut profile, &profile_path, &webkit_dir)
        .expect("reopen persisted scoped host port");
    assert_eq!(guard.port(), persisted_port);
    assert_eq!(profile.scoped_host_port, Some(persisted_port));
    assert_eq!(
        std::fs::read(&profile_path).unwrap(),
        before_profile,
        "reopen must not rewrite persisted metadata"
    );
    let home_state = Arc::new(crate::AppState::new());
    let acquire_state = home_state.clone();
    let release_state = home_state.clone();
    let hooks = LifecycleHooks::new(
        move || crate::acquire_native_window(&acquire_state),
        move || crate::release_native_window(&release_state),
    );
    let connection = Arc::new(ScopedConnectionCell::new());
    let _snapshot = connection.publish_local(machine.clone());
    let start_webkit = webkit_dir.clone();
    let manager = Arc::new(
        run_pumped(
            &runtime,
            {
                let owner = owner.clone();
                let connection = connection.clone();
                let dispatcher = test_main_thread_dispatcher();
                let hidden: Arc<dyn HiddenPurgeExecutor> = Arc::new(
                    ProductionHiddenPurgeExecutor::with_dispatcher(dispatcher.clone()),
                );
                let host = Arc::new(GtkNativeWindowHost::for_test(
                    dispatcher,
                    Some(Arc::new(|origin: &str| observer_script(origin))),
                ));
                async move {
                    HarnessRuntime::start(
                        owner,
                        guard,
                        start_webkit,
                        connection,
                        hooks,
                        hidden,
                        host,
                    )
                    .await
                }
            },
            Duration::from_secs(90),
        )
        .expect("startup cleanup pump")
        .expect("startup cleanup manager"),
    );
    let lifecycle = manager.lifecycle();
    let port = manager.port();
    assert_eq!(port, persisted_port);
    let trusted_origin = manager.trusted_origin().to_owned();

    // Manager startup cleanup must fence pending actions before accepting
    // windows, purge action_b via the hidden trusted purge host (local flag
    // false), ack exactly once, and retry/finalize pending hub revokes online.
    let cleanup = manager.startup_cleanup_outcomes();
    assert_eq!(cleanup.len(), 2, "{cleanup:?}");
    assert!(lifecycle.startup_ready());
    let mut hidden_used = 0usize;
    for outcome in cleanup {
        assert_eq!(outcome.progress, ForgetProgress::Forgotten, "{outcome:?}");
        if outcome.hidden_purge_used {
            hidden_used += 1;
        }
        assert_eq!(outcome.error, None, "{outcome:?}");
    }
    assert_eq!(
        hidden_used, 1,
        "only the local-incomplete action needs hidden purge"
    );
    assert!(!crate::native_windows_keep_launcher_alive(&home_state));
    assert_eq!(lifecycle.window_count(), 0);
    assert!(owner.pending_forget_targets().unwrap().is_empty());
    // Repeat startup is idempotent: no pending targets, no duplicate work.
    let repeat = run_pumped(
        &runtime,
        {
            let manager = manager.clone();
            async move { manager.reconcile_pending_forgets_on_startup().await }
        },
        Duration::from_secs(20),
    )
    .expect("repeat cleanup pump")
    .expect("repeat cleanup lifecycle");
    assert!(repeat.is_empty());
    let pending_file = config_dir.join(crate::scoped_approvals::FILE_NAME);
    let pending_text = String::from_utf8(std::fs::read(&pending_file).unwrap()).unwrap();
    assert!(!pending_text.contains("forget_pending_revoke"));
    assert!(!pending_text.contains("forget_pending_commit"));

    // Fresh window can mount and read persistent trusted-origin IndexedDB.
    // Unrelated row survives; both purged scopes are gone; hidden purge host
    // never incremented the accepted-window/Home lifetime count.
    let action_fresh = runtime.block_on(fixture.remember(&module));
    let fresh = mount_window(&runtime, &manager, action_fresh, &module, false);
    assert!(crate::native_windows_keep_launcher_alive(&home_state));
    let rows = read_idb(&fresh.window);
    let survive = expected["survive"].as_array().unwrap();
    let mut purged_roots: Vec<String> = expected["purged_a"]
        .as_array()
        .unwrap()
        .iter()
        .chain(expected["purged_b"].as_array().unwrap().iter())
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    for old in survive {
        let root = old["root"].as_str().unwrap();
        let marker = old["marker"].as_str().unwrap();
        let row = rows
            .iter()
            .find(|row| row["root"] == root)
            .unwrap_or_else(|| panic!("surviving row {root} missing: {rows:?}"));
        assert_eq!(row["state"]["marker"], marker);
        purged_roots.retain(|item| item != root);
    }
    assert!(
        rows_by_root(&rows, &purged_roots).is_empty(),
        "purged rows survived restart cleanup: {rows:?}"
    );
    close_mounted(&runtime, fresh);
    assert!(!crate::native_windows_keep_launcher_alive(&home_state));
    run_pumped(
        &runtime,
        {
            let manager = manager.clone();
            async move { manager.shutdown().await }
        },
        Duration::from_secs(30),
    )
    .expect("manager shutdown pump");
    let _ = clock_now;
    let _ = trusted_origin;
}

struct RestartDaemonGuard(Option<std::process::Child>);

impl Drop for RestartDaemonGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[test]
#[ignore = "requires disposable Sway/WebKit and restarted real Core daemon fixture from tests/native-scoped-bridge.sh"]
fn production_manager_local_daemon_restart_real_webkit() {
    use crate::approval_coordinator::{ConnectionKind, DesktopLocalConnection};
    use crate::scoped_approvals::FILE_NAME;

    let base = std::env::var("ORQELLA_TEST_DAEMON_URL").expect("ORQELLA_TEST_DAEMON_URL");
    let token =
        std::env::var("ORQELLA_TEST_BOOTSTRAP_TOKEN").expect("ORQELLA_TEST_BOOTSTRAP_TOKEN");
    let machine = std::env::var("ORQELLA_TEST_MACHINE").expect("ORQELLA_TEST_MACHINE");
    let daemon_pid = std::env::var("ORQELLA_TEST_DAEMON_PID").expect("ORQELLA_TEST_DAEMON_PID");
    assert_eq!(
        std::env::var("ORQELLA_LOCAL_HUB").as_deref(),
        Ok(base.as_str())
    );
    assert_eq!(std::env::var("ORQELLA_HOME").as_deref(), Ok("/tmp/hub"));
    let module = std::env::var("ORQELLA_TEST_MODULE").unwrap_or_else(|_| "sample".into());

    if !gtk::is_initialized() {
        gtk::init().expect("GTK init");
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let root = std::env::temp_dir().join(format!(
        "orqella-daemon-restart-{}",
        Uuid::new_v4().simple()
    ));
    let profile_dir = root.join("profile");
    let config_dir = root.join("config");
    let profile_path = profile_dir.join("profile.json");
    let webkit_dir = profile_dir.join(WEBKIT_PROFILE_DIR_NAME);
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::create_dir_all(&profile_dir).unwrap();

    let connection = Arc::new(ScopedConnectionCell::new());
    let _initial_snapshot = connection.publish_local(machine.clone());
    let probe_cell = connection.clone();
    let probe = DesktopLocalConnection::new(move || probe_cell.snapshot());
    let base_for_transport = base.clone();
    let token_for_transport = token.clone();
    let transport = LocalDaemonTransport::new(
        probe,
        move || base_for_transport.clone(),
        move || Some(token_for_transport.clone()),
    )
    .unwrap();
    let vault_events = Arc::new(Mutex::new(Vec::new()));
    let coordinator = Arc::new(
        crate::approval_coordinator::ApprovalCoordinator::open_with(
            FilePersistence::new(config_dir.join(FILE_NAME)),
            FakeVault::new(vault_events),
            transport,
        )
        .unwrap(),
    );
    let owner = Arc::new(
        ScopedHostOwner::<FilePersistence, FakeVault, DesktopLocalConnection>::new_with_new_registry(
            coordinator,
        )
        .unwrap(),
    );
    let mut profile = Profile::default();
    let guard = prepare_profile_port(&mut profile, &profile_path, &webkit_dir)
        .expect("allocate daemon-restart scoped port");
    let home_state = Arc::new(crate::AppState::new());
    let acquire_state = home_state.clone();
    let release_state = home_state.clone();
    let hooks = LifecycleHooks::new(
        move || crate::acquire_native_window(&acquire_state),
        move || crate::release_native_window(&release_state),
    );
    let dispatcher = test_main_thread_dispatcher();
    let hidden: Arc<dyn HiddenPurgeExecutor> = Arc::new(
        ProductionHiddenPurgeExecutor::with_dispatcher(dispatcher.clone()),
    );
    let host = Arc::new(GtkNativeWindowHost::for_test(
        dispatcher,
        Some(Arc::new(|origin: &str| observer_script(origin))),
    ));
    let start_webkit = webkit_dir.clone();
    let manager = Arc::new(
        run_pumped(
            &runtime,
            {
                let connection = connection.clone();
                async move {
                    ScopedHostRuntime::start(
                        owner,
                        guard,
                        start_webkit,
                        connection,
                        hooks,
                        hidden,
                        host,
                    )
                    .await
                }
            },
            Duration::from_secs(30),
        )
        .expect("daemon-restart manager start pump")
        .expect("daemon-restart manager start"),
    );
    assert!(manager.startup_cleanup_outcomes().is_empty());

    let review = run_pumped(
        &runtime,
        {
            let manager = manager.clone();
            let module = module.clone();
            async move { manager.review(module, Some("Sample".into())).await }
        },
        Duration::from_secs(30),
    )
    .expect("review pump")
    .expect("manager review");
    let action = review.action;
    let confirmed = run_pumped(
        &runtime,
        {
            let manager = manager.clone();
            async move { manager.confirm(action).await }
        },
        Duration::from_secs(30),
    )
    .expect("confirm pump")
    .expect("manager confirm");
    assert_eq!(confirmed.phase, RememberedConfirmPhase::Remembered);

    let old = mount_window(&runtime, &manager, action, &module, false);
    let old_record = old.record.clone();
    let old_window = old.window.clone();
    assert_eq!(old_record.phase(), WindowPhase::Open);
    assert!(crate::native_windows_keep_launcher_alive(&home_state));

    let (verified_machine, installation) = runtime
        .block_on(crate::approval_coordinator::verify_local_daemon_identity(
            &base, &token,
        ))
        .expect("verified daemon identity");
    assert_eq!(verified_machine, machine);
    runtime.block_on(async {
        manager.start_local_health_monitor(
            machine.clone(),
            installation,
            Arc::new(crate::DesktopLocalHealthProbe),
            Duration::from_millis(100),
        );
    });
    run_pumped(
        &runtime,
        async {
            tokio::time::sleep(Duration::from_millis(250)).await;
        },
        Duration::from_secs(2),
    )
    .expect("initial local health poll pump");
    let healthy_before = connection.snapshot();
    assert_eq!(healthy_before.kind, ConnectionKind::Local);

    // Stop the disposable daemon while Home/local Desktop remains active.
    let kill_status = std::process::Command::new("kill")
        .args(["-TERM", &daemon_pid])
        .status()
        .expect("kill disposable daemon");
    assert!(kill_status.success());
    let lost = run_pumped(
        &runtime,
        {
            let connection = connection.clone();
            async move {
                let deadline = Instant::now() + Duration::from_secs(15);
                loop {
                    let snapshot = connection.snapshot();
                    if snapshot.kind == ConnectionKind::Disconnected {
                        return snapshot;
                    }
                    assert!(
                        Instant::now() < deadline,
                        "local health monitor did not publish daemon loss"
                    );
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        },
        Duration::from_secs(20),
    )
    .expect("daemon loss pump");
    assert!(lost.connection_epoch > healthy_before.connection_epoch);
    assert_eq!(
        manager.owner().window_snapshot(old.intent).unwrap().state,
        WindowState::Changed
    );
    assert_eq!(old_record.phase(), WindowPhase::Changed);
    assert_eq!(
        gtk_test_window_handle(old.intent).as_ref().map(|_| ()),
        Some(())
    );
    assert!(crate::native_windows_keep_launcher_alive(&home_state));
    assert_eq!(
        runtime.block_on(manager.open(RememberedOpenRequest {
            action: Some(action),
            module: module.clone(),
            duplicate: false,
        })),
        Err(super::runtime::ScopedHostRuntimeError::Unavailable)
    );

    // Restart the disposable daemon with the same ORQELLA_HOME/identity.
    let daemon_log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join("daemon-restart.log"))
        .unwrap();
    let child = std::process::Command::new("/orqella")
        .arg("serve")
        .env("HOME", "/tmp/user")
        .env("ORQELLA_HOME", "/tmp/hub")
        .env("LANG", "C.UTF-8")
        .stdin(std::process::Stdio::null())
        .stdout(daemon_log.try_clone().unwrap())
        .stderr(daemon_log)
        .spawn()
        .expect("restart disposable daemon");
    let _daemon_guard = RestartDaemonGuard(Some(child));
    let recovered = run_pumped(
        &runtime,
        {
            let connection = connection.clone();
            async move {
                let deadline = Instant::now() + Duration::from_secs(25);
                loop {
                    let snapshot = connection.snapshot();
                    if snapshot.kind == ConnectionKind::Local
                        && snapshot.connection_epoch > lost.connection_epoch
                    {
                        return snapshot;
                    }
                    assert!(
                        Instant::now() < deadline,
                        "local health monitor did not verify restarted daemon"
                    );
                    tokio::time::sleep(Duration::from_millis(75)).await;
                }
            }
        },
        Duration::from_secs(30),
    )
    .expect("daemon recovery pump");
    assert_eq!(recovered.machine.as_deref(), Some(machine.as_str()));
    assert!(recovered.connection_epoch > lost.connection_epoch);
    // The old changed window is not retargeted to the fresh daemon session.
    assert_eq!(old_record.phase(), WindowPhase::Changed);
    assert_eq!(
        runtime.block_on(manager.open(RememberedOpenRequest {
            action: Some(action),
            module: module.clone(),
            duplicate: false,
        })),
        Err(super::runtime::ScopedHostRuntimeError::ReviewChanged)
    );

    // Fresh explicit Reopen uses the recovered verified identity and creates a
    // new intent/token/window while old authority stays closed.
    let reopened = run_pumped(
        &runtime,
        {
            let manager = manager.clone();
            let old_intent = old.intent;
            async move { manager.reopen(old_intent).await }
        },
        Duration::from_secs(45),
    )
    .expect("restart reopen pump")
    .expect("restart reopen");
    assert_eq!(reopened.state, RememberedOpenState::Opened);
    assert_ne!(reopened.intent, old.intent);
    let fresh_record = manager
        .lifecycle()
        .window_record(reopened.intent)
        .expect("fresh reopened record");
    assert_ne!(fresh_record.token, old_record.token);
    assert_eq!(
        fresh_record.descriptor.purge_scope,
        old_record.descriptor.purge_scope
    );
    let fresh_window = gtk_test_window_handle(reopened.intent).expect("fresh reopened window");
    let fresh_observer = wait_observer(&fresh_window, Duration::from_secs(45));
    assert!(fresh_record.is_attached());
    assert_eq!(fresh_record.phase(), WindowPhase::Open);
    assert_window_mounted(&fresh_window, &fresh_record, manager.port());
    assert_module_report(report_for_work(
        &fresh_observer,
        &fresh_record,
        manager.port(),
    ));
    assert_eq!(old_record.phase(), WindowPhase::Disposed);
    assert_eq!(
        gtk_test_window_handle(old.intent).as_ref().map(|_| ()),
        None
    );
    assert_eq!(manager.lifecycle().window_count(), 1);
    assert_eq!(
        manager.owner().window_snapshot(old.intent).unwrap().state,
        WindowState::Closed
    );

    fresh_window.close();
    assert!(pump_until(Duration::from_secs(15), || {
        fresh_record.phase() == WindowPhase::Disposed
    }));
    drop(fresh_window);
    assert_eq!(manager.lifecycle().window_count(), 0);
    assert!(!crate::native_windows_keep_launcher_alive(&home_state));
    drop(old_window);
    run_pumped(
        &runtime,
        {
            let manager = manager.clone();
            async move { manager.shutdown().await }
        },
        Duration::from_secs(30),
    )
    .expect("daemon-restart manager shutdown pump");
    let _ = std::fs::remove_dir_all(&root);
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
    let _ = std::mem::size_of::<ControlResult>();
};
