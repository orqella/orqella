//! Native GTK/wry window for the trusted scoped host.
//!
//! Accepted scoped windows are independent top-level GTK windows with a
//! dedicated shared persistent wry WebContext. They receive no Tauri IPC and
//! are not Tauri `WebviewWindow`s or members of the Home gateway view registry.
//! The main-frame-only adapter is injected into the trusted top document's
//! main world at document start; the native handler and delivery shim live in
//! a separate isolated content world, with top-frame-only injection and
//! world-scoped handler registration coupled in one helper. The same-window
//! MessagePort handshake is observable by other scripts in the trusted top
//! main world and is not secret from that world; the boundary is the pinned
//! trusted top script closure versus module/work subframes, and no untrusted
//! top-page scripts are supported.

#[cfg(target_os = "linux")]
use super::bridge::{HANDLER_NAME, NATIVE_WORLD_NAME, adapter_script, native_shim_script};
use super::bridge::{WindowPhase, WindowRecord};
use crate::scoped_approvals::PurgeScope;
use std::path::PathBuf;
use std::sync::Arc;

pub(crate) type CloseHook = Arc<dyn Fn() + Send + Sync + 'static>;
pub(crate) type ReopenHook = Arc<dyn Fn() + Send + Sync + 'static>;

#[cfg(target_os = "linux")]
mod platform {
    use super::super::bridge::{navigation_allowed, response_policy_allowed};
    use super::*;
    use gtk::prelude::*;
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    use std::rc::{Rc, Weak};
    use std::time::Duration;
    use webkit2gtk::{
        LoadEvent, NavigationPolicyDecision, NavigationPolicyDecisionExt, PolicyDecisionExt,
        PolicyDecisionType, ResponsePolicyDecision, ResponsePolicyDecisionExt, URIRequestExt,
        URIResponseExt, UserContentInjectedFrames, UserContentManagerExt, UserScript,
        UserScriptInjectionTime, WebViewExt,
    };
    use wry::{WebViewBuilderExtUnix, WebViewExtUnix};

    type GtkWebView = webkit2gtk::WebView;

    thread_local! {
        static SCOPED_CONTEXTS: RefCell<HashMap<PathBuf, Weak<RefCell<wry::WebContext>>>> =
            RefCell::new(HashMap::new());
    }

    fn shared_context(directory: PathBuf) -> Rc<RefCell<wry::WebContext>> {
        SCOPED_CONTEXTS.with(|contexts| {
            let mut contexts = contexts.borrow_mut();
            contexts.retain(|_, context| context.strong_count() > 0);
            if let Some(context) = contexts.get(&directory).and_then(Weak::upgrade) {
                return context;
            }
            let context = Rc::new(RefCell::new(wry::WebContext::new(Some(directory.clone()))));
            contexts.insert(directory, Rc::downgrade(&context));
            context
        })
    }

    /// Couple top-frame-only isolated-world shim injection with the
    /// world-scoped script-message handler registration.
    ///
    /// WebKitGTK does not expose a sender-frame identity to the message
    /// callback, so the safety invariant is structural: the shim is injected
    /// only into the top frame in `NATIVE_WORLD_NAME`, and the handler is
    /// registered/connected only in that same isolated world. Do not inject
    /// this world's scripts into subframes or register the handler in another
    /// world; native delivery is likewise evaluated only on the main frame in
    /// this world. Keeping both operations in this helper prevents drift.
    fn install_native_world_bridge<F>(
        manager: &webkit2gtk::UserContentManager,
        native_shim: &str,
        on_message: F,
    ) -> anyhow::Result<()>
    where
        F: Fn(&str) + 'static,
    {
        manager.add_script(&UserScript::for_world(
            native_shim,
            UserContentInjectedFrames::TopFrame,
            UserScriptInjectionTime::Start,
            NATIVE_WORLD_NAME,
            &[],
            &[],
        ));
        manager.connect_script_message_received(Some(HANDLER_NAME), move |_, message| {
            let Some(value) = message.js_value() else {
                return;
            };
            on_message(&value.to_string());
        });
        anyhow::ensure!(
            manager.register_script_message_handler_in_world(HANDLER_NAME, NATIVE_WORLD_NAME),
            "could not register isolated-world scoped host message handler"
        );
        Ok(())
    }

    pub(crate) struct ScopedHostWindow {
        pub(crate) record: Arc<WindowRecord>,
        window: gtk::Window,
        webview: wry::WebView,
        _context: Rc<RefCell<wry::WebContext>>,
        closed: Rc<Cell<bool>>,
    }

    impl ScopedHostWindow {
        pub(crate) fn build(
            record: Arc<WindowRecord>,
            trusted_origin: String,
            webkit_dir: PathBuf,
            on_closed: CloseHook,
            extra_init_script: Option<String>,
            on_reopen: Option<ReopenHook>,
        ) -> anyhow::Result<Self> {
            if record.phase() != WindowPhase::Attaching {
                anyhow::bail!("scoped host window is not in its initial attaching phase");
            }
            if !gtk::is_initialized() {
                gtk::init().map_err(|error| anyhow::anyhow!("GTK init failed: {error}"))?;
            }
            let trusted_url = url::Url::parse(&trusted_origin)?;
            if trusted_url.scheme() != "http"
                || trusted_url.username() != ""
                || trusted_url.password().is_some()
                || trusted_url.path() != "/"
                || trusted_url.query().is_some()
                || trusted_url.fragment().is_some()
                || trusted_url.origin().ascii_serialization() != trusted_origin
            {
                anyhow::bail!("invalid trusted scoped host origin");
            }
            let port = trusted_url
                .port()
                .ok_or_else(|| anyhow::anyhow!("trusted origin requires persisted port"))?;
            crate::create_private_dir(&webkit_dir)?;
            let context = shared_context(webkit_dir);

            let mut init = adapter_script(&record, &trusted_origin);
            if let Some(extra) = extra_init_script {
                init.push('\n');
                init.push_str(&extra);
            }
            let native_shim = native_shim_script(&record, &trusted_origin);
            let (force_tx, force_rx) = std::sync::mpsc::channel::<()>();
            record.set_force_close_hook(Arc::new(move || {
                let _ = force_tx.send(());
            }));
            let record_for_handler = record.clone();
            let trusted_for_handler = trusted_origin.clone();
            let record_for_ui = record.clone();
            let trusted_for_ui = trusted_origin.clone();
            let closed_for_ui = Rc::new(Cell::new(false));
            let closed_for_cleanup = closed_for_ui.clone();
            let (ui_tx, ui_rx) = std::sync::mpsc::channel::<String>();
            let ui_tx = std::sync::Mutex::new(ui_tx);
            record.set_ui_dispatcher(Arc::new(move |script| {
                if let Ok(tx) = ui_tx.lock() {
                    let _ = tx.send(script);
                }
            }));

            let panel = gtk::Box::new(gtk::Orientation::Vertical, 0);
            let web = {
                let mut context = context.borrow_mut();
                wry::WebViewBuilder::new_with_web_context(&mut context)
                    .with_initialization_script_for_main_only(init, true)
                    .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
                    .build_gtk(&panel)?
            };
            let view = web.webview();
            let view_slot = Rc::new(RefCell::new(Some(view.clone())));

            let manager = view
                .user_content_manager()
                .ok_or_else(|| anyhow::anyhow!("missing WebKit content manager"))?;
            let view_for_handler = view_slot.clone();
            install_native_world_bridge(&manager, &native_shim, move |raw| {
                let Some(view) = view_for_handler.borrow().as_ref().cloned() else {
                    return;
                };
                let Some(uri) = view.uri() else {
                    return;
                };
                let Ok(url) = url::Url::parse(&uri) else {
                    return;
                };
                if url.origin().ascii_serialization() != trusted_for_handler {
                    return;
                }
                let Some(reply) = record_for_handler.handle_js_message(raw) else {
                    return;
                };
                if let Ok(script) = record_for_handler.deliver_script(&reply) {
                    view.evaluate_javascript(
                        &script,
                        Some(NATIVE_WORLD_NAME),
                        None,
                        None::<&gtk::gio::Cancellable>,
                        |_| {},
                    );
                }
            })?;

            // Drain native → JS control delivery on the GTK main context.
            {
                let view_slot = view_slot.clone();
                let trusted_for_ui = trusted_for_ui.clone();
                let closed_for_ui = closed_for_ui.clone();
                let record_for_ui = record_for_ui.clone();
                gtk::glib::timeout_add_local(Duration::from_millis(5), move || {
                    if closed_for_ui.get() {
                        return gtk::glib::ControlFlow::Break;
                    }
                    while let Ok(script) = ui_rx.try_recv() {
                        if record_for_ui.phase() == WindowPhase::Disposed {
                            continue;
                        }
                        let Some(view) = view_slot.borrow().as_ref().cloned() else {
                            continue;
                        };
                        let trusted = view
                            .uri()
                            .and_then(|uri| url::Url::parse(&uri).ok())
                            .is_some_and(|url| {
                                url.origin().ascii_serialization() == trusted_for_ui
                            });
                        if trusted {
                            view.evaluate_javascript(
                                &script,
                                Some(NATIVE_WORLD_NAME),
                                None,
                                None::<&gtk::gio::Cancellable>,
                                |_| {},
                            );
                        }
                    }
                    gtk::glib::ControlFlow::Continue
                });
            }

            {
                let trusted = trusted_origin.clone();
                let descriptor = record.descriptor.clone();
                let work_token = record.work_token.clone();
                let policy_record = record.clone();
                let reopen_hook = on_reopen.clone();
                view.connect_decide_policy(move |_view, decision, policy_type| match policy_type {
                    PolicyDecisionType::NavigationAction => {
                        let uri = decision
                            .dynamic_cast_ref::<NavigationPolicyDecision>()
                            .and_then(|nav| nav.navigation_action())
                            .and_then(|action| action.request())
                            .and_then(|request| request.uri());
                        if let Some(uri) = uri.as_deref()
                            && policy_record.phase() == WindowPhase::Changed
                            && url::Url::parse(uri)
                                .ok()
                                .is_some_and(|url| url.origin().ascii_serialization() == trusted)
                        {
                            policy_record.note_navigation_violation();
                            if let Some(hook) = &reopen_hook {
                                hook();
                            }
                            decision.ignore();
                            return true;
                        }
                        let allowed = uri.as_deref().is_some_and(|uri| {
                            navigation_allowed(uri, &trusted, &descriptor, &work_token, port)
                        });
                        if allowed {
                            decision.use_();
                        } else {
                            policy_record.note_navigation_violation();
                            decision.ignore();
                        }
                        true
                    }
                    PolicyDecisionType::Response => {
                        let allowed = decision
                            .dynamic_cast_ref::<ResponsePolicyDecision>()
                            .is_some_and(|response| {
                                let uri = response
                                    .response()
                                    .and_then(|response| response.uri())
                                    .or_else(|| {
                                        response.request().and_then(|request| request.uri())
                                    });
                                uri.as_deref().is_some_and(|uri| {
                                    response_policy_allowed(
                                        response.is_main_frame_main_resource(),
                                        uri,
                                        &trusted,
                                        &descriptor,
                                        &work_token,
                                        port,
                                    )
                                })
                            });
                        if allowed {
                            decision.use_();
                        } else {
                            policy_record.note_navigation_violation();
                            decision.ignore();
                        }
                        true
                    }
                    PolicyDecisionType::NewWindowAction => {
                        policy_record.note_navigation_violation();
                        decision.ignore();
                        true
                    }
                    _ => false,
                });
            }

            {
                let trusted = trusted_origin.clone();
                let record = record.clone();
                view.connect_load_changed(move |view, event| {
                    if event != LoadEvent::Committed {
                        return;
                    }
                    if record.phase() == WindowPhase::Changed {
                        record.note_navigation_violation();
                        view.stop_loading();
                        return;
                    }
                    let current = view.uri().unwrap_or_default();
                    let origin = url::Url::parse(&current)
                        .ok()
                        .map(|url| url.origin().ascii_serialization());
                    if origin.as_deref() != Some(trusted.as_str()) {
                        record.note_navigation_violation();
                        let view = view.clone();
                        let trusted = trusted.clone();
                        view.stop_loading();
                        gtk::glib::idle_add_local_once(move || {
                            view.load_uri(&format!("{trusted}/"));
                        });
                    }
                });
            }

            let window = gtk::Window::new(gtk::WindowType::Toplevel);
            window.set_widget_name(&format!("orqella-scoped-{}", record.work_token));
            window.set_default_size(1120, 760);
            window.set_title(&format!(
                "{} · {} — Orqella",
                record.descriptor.module_id, record.descriptor.machine
            ));
            window.add(&panel);

            let cleaned = Rc::new(Cell::new(false));
            let make_cleanup = {
                let cleaned = cleaned.clone();
                let closed_for_cleanup = closed_for_cleanup.clone();
                let record = record.clone();
                let view_slot = view_slot.clone();
                move || {
                    if cleaned.replace(true) {
                        return;
                    }
                    closed_for_cleanup.set(true);
                    record.dispose();
                    *view_slot.borrow_mut() = None;
                    on_closed();
                }
            };
            let cleanup_close = make_cleanup.clone();
            view.connect_close(move |_| cleanup_close());
            let cleanup_terminated = make_cleanup.clone();
            view.connect_web_process_terminated(move |_, _| cleanup_terminated());
            let cleanup_destroy = make_cleanup.clone();
            window.connect_destroy(move |_| cleanup_destroy());

            // Native fail-closed destroy path for same-scope conceal failures.
            {
                let force_rx = RefCell::new(force_rx);
                let cleanup_force = make_cleanup.clone();
                let window_for_force = window.clone();
                let closed_for_force = closed_for_cleanup.clone();
                gtk::glib::timeout_add_local(Duration::from_millis(25), move || {
                    if closed_for_force.get() {
                        return gtk::glib::ControlFlow::Break;
                    }
                    if force_rx.borrow_mut().try_recv().is_ok() {
                        cleanup_force();
                        window_for_force.close();
                        return gtk::glib::ControlFlow::Break;
                    }
                    gtk::glib::ControlFlow::Continue
                });
            }

            window.show_all();
            view.load_uri(&format!("{trusted_origin}/"));
            Ok(Self {
                record,
                window,
                webview: web,
                _context: context,
                closed: closed_for_cleanup,
            })
        }

        pub(crate) fn webview(&self) -> GtkWebView {
            self.webview.webview()
        }

        pub(crate) fn close(&self) {
            self.window.close();
        }

        pub(crate) fn present(&self) -> bool {
            fn presentable(phase: WindowPhase) -> bool {
                !matches!(
                    phase,
                    WindowPhase::Changed | WindowPhase::Concealed | WindowPhase::Disposed
                )
            }
            if self.is_closed() || !presentable(self.record.phase()) {
                return false;
            }
            self.window.deiconify();
            self.window.show();
            self.window.present();
            !self.is_closed() && presentable(self.record.phase())
        }

        pub(crate) fn is_closed(&self) -> bool {
            self.closed.get()
        }
    }

    fn evaluate_gtk_view(
        view: &GtkWebView,
        world: Option<&str>,
        script: &str,
    ) -> Result<String, String> {
        let (tx, rx) = std::sync::mpsc::channel();
        view.evaluate_javascript(
            script,
            world,
            None,
            None::<&gtk::gio::Cancellable>,
            move |result| {
                let value = match result {
                    Ok(value) => Ok(value.to_string()),
                    Err(error) => Err(error.to_string()),
                };
                let _ = tx.send(value);
            },
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        loop {
            if let Ok(result) = rx.try_recv() {
                return result;
            }
            if std::time::Instant::now() >= deadline {
                return Err("script evaluation timed out".into());
            }
            pump_gtk(Duration::from_millis(5));
        }
    }

    fn pump_gtk(duration: Duration) {
        let deadline = std::time::Instant::now() + duration;
        loop {
            let context = gtk::glib::MainContext::default();
            while context.pending() {
                context.iteration(false);
            }
            if std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    pub(crate) fn evaluate_script_in_world(
        window: &ScopedHostWindow,
        world: Option<&str>,
        script: &str,
    ) -> Result<String, String> {
        evaluate_gtk_view(&window.webview(), world, script)
    }

    pub(crate) fn evaluate_script(
        window: &ScopedHostWindow,
        script: &str,
    ) -> Result<String, String> {
        evaluate_script_in_world(window, None, script)
    }

    /// Minimal hidden trusted purge consumer. Runs in the same persistent
    /// WebKit profile/origin as scoped windows, loads only the Desktop-pinned
    /// purge page and executes the pinned Core recovery-store purgeScope for
    /// one exact immutable scope. It carries no lease, credential, Home cookie
    /// or network request and is never counted as an accepted user window.
    pub(crate) struct PurgeHostWindow {
        window: gtk::Window,
        webview: wry::WebView,
        _context: Rc<RefCell<wry::WebContext>>,
    }

    impl PurgeHostWindow {
        pub(crate) fn build(
            trusted_origin: &str,
            webkit_dir: &std::path::Path,
        ) -> anyhow::Result<Self> {
            if !gtk::is_initialized() {
                gtk::init().map_err(|error| anyhow::anyhow!("GTK init failed: {error}"))?;
            }
            let trusted_url = url::Url::parse(trusted_origin)?;
            if trusted_url.scheme() != "http"
                || trusted_url.username() != ""
                || trusted_url.password().is_some()
                || trusted_url.path() != "/"
                || trusted_url.query().is_some()
                || trusted_url.fragment().is_some()
                || trusted_url.origin().ascii_serialization() != trusted_origin
            {
                anyhow::bail!("invalid trusted scoped host origin");
            }
            crate::create_private_dir(webkit_dir)?;
            let context = shared_context(webkit_dir.to_path_buf());
            let panel = gtk::Box::new(gtk::Orientation::Vertical, 0);
            let web = {
                let mut context = context.borrow_mut();
                wry::WebViewBuilder::new_with_web_context(&mut context)
                    .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
                    .build_gtk(&panel)?
            };
            let view = web.webview();
            {
                let trusted = trusted_origin.to_owned();
                view.connect_decide_policy(move |_view, decision, policy_type| match policy_type {
                    PolicyDecisionType::NavigationAction => {
                        let allowed = decision
                            .dynamic_cast_ref::<NavigationPolicyDecision>()
                            .and_then(|nav| nav.navigation_action())
                            .and_then(|action| action.request())
                            .and_then(|request| request.uri())
                            .is_some_and(|uri| {
                                url::Url::parse(uri.as_str()).ok().is_some_and(|url| {
                                    url.origin().ascii_serialization() == trusted
                                })
                            });
                        if allowed {
                            decision.use_();
                        } else {
                            decision.ignore();
                        }
                        true
                    }
                    PolicyDecisionType::Response => {
                        let allowed = decision
                            .dynamic_cast_ref::<ResponsePolicyDecision>()
                            .is_some_and(|response| {
                                response
                                    .response()
                                    .and_then(|response| response.uri())
                                    .or_else(|| {
                                        response.request().and_then(|request| request.uri())
                                    })
                                    .is_some_and(|uri| {
                                        url::Url::parse(uri.as_str()).ok().is_some_and(|url| {
                                            url.origin().ascii_serialization() == trusted
                                        })
                                    })
                            });
                        if allowed {
                            decision.use_();
                        } else {
                            decision.ignore();
                        }
                        true
                    }
                    PolicyDecisionType::NewWindowAction => {
                        decision.ignore();
                        true
                    }
                    _ => false,
                });
            }
            let window = gtk::Window::new(gtk::WindowType::Toplevel);
            window.add(&panel);
            window.set_default_size(1, 1);
            view.load_uri(&format!(
                "{trusted_origin}{}",
                super::super::assets::PURGE_PAGE.route
            ));
            Ok(Self {
                window,
                webview: web,
                _context: context,
            })
        }

        pub(crate) fn purge_scope(&self, scope: &PurgeScope) -> Result<(), String> {
            let view = self.webview.webview();
            let ready_deadline = std::time::Instant::now() + Duration::from_secs(20);
            loop {
                if let Ok(raw) = evaluate_gtk_view(
                    &view,
                    None,
                    "JSON.stringify({ready: window.__orqellaNativePurgeReady === true, fn: typeof window.__orqellaNativePurge})",
                ) && let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw)
                    && value.get("ready").and_then(serde_json::Value::as_bool) == Some(true)
                    && value.get("fn").and_then(serde_json::Value::as_str) == Some("function")
                {
                    break;
                }
                if std::time::Instant::now() >= ready_deadline {
                    return Err("hidden purge host page did not become ready".into());
                }
                pump_gtk(Duration::from_millis(10));
            }
            let scope_json =
                serde_json::to_string(scope).map_err(|_| "purge scope serialization".to_owned())?;
            let script = format!(
                "window.__nativePurgeResult = null; window.__orqellaNativePurge({scope_json}).then(value => {{ window.__nativePurgeResult = {{ ok: true, value }}; }}, error => {{ window.__nativePurgeResult = {{ ok: false, error: String(error?.message || error) }}; }}); 'started';"
            );
            evaluate_gtk_view(&view, None, &script)?;
            let deadline = std::time::Instant::now() + Duration::from_secs(25);
            loop {
                if let Ok(raw) = evaluate_gtk_view(
                    &view,
                    None,
                    "JSON.stringify(window.__nativePurgeResult || null)",
                ) && raw != "null"
                    && raw != "undefined"
                {
                    let value: serde_json::Value = serde_json::from_str(&raw)
                        .map_err(|_| "invalid hidden purge result".to_owned())?;
                    if value.get("ok").and_then(serde_json::Value::as_bool) != Some(true) {
                        return Err(value
                            .get("error")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("hidden purge failed")
                            .to_owned());
                    }
                    let result = value.get("value").ok_or("missing purge result")?;
                    if result.get("ok").and_then(serde_json::Value::as_bool) != Some(true)
                        || result.get("state").and_then(serde_json::Value::as_str)
                            != Some("cleared")
                    {
                        return Err("hidden purge did not return exact cleared state".into());
                    }
                    let returned: PurgeScope = serde_json::from_value(
                        result
                            .get("scope")
                            .cloned()
                            .ok_or("hidden purge scope missing")?,
                    )
                    .map_err(|_| "hidden purge scope invalid".to_owned())?;
                    if returned != *scope {
                        return Err("hidden purge scope mismatch".into());
                    }
                    return Ok(());
                }
                if std::time::Instant::now() >= deadline {
                    return Err("hidden purge timed out".into());
                }
                pump_gtk(Duration::from_millis(10));
            }
        }

        pub(crate) fn close(&self) {
            self.window.close();
        }
    }
}

#[cfg(target_os = "linux")]
#[allow(unused_imports)]
pub(crate) use platform::{
    PurgeHostWindow, ScopedHostWindow, evaluate_script, evaluate_script_in_world,
};

/// Explicit compile-gated unavailable stub for non-Linux targets. This source
/// stub was inspected but not cross-compiled or tested on a non-Linux host in
/// this slice; it returns an error rather than implying platform support.
#[cfg(not(target_os = "linux"))]
pub(crate) struct ScopedHostWindow {
    pub(crate) record: Arc<WindowRecord>,
}

#[cfg(not(target_os = "linux"))]
impl ScopedHostWindow {
    pub(crate) fn build(
        record: Arc<WindowRecord>,
        _trusted_origin: String,
        _webkit_dir: PathBuf,
        _on_closed: CloseHook,
        _extra_init_script: Option<String>,
        _on_reopen: Option<ReopenHook>,
    ) -> anyhow::Result<Self> {
        let _ = record.phase();
        anyhow::bail!(
            "native scoped host windows are unavailable on this platform (Linux GTK/WebKitGTK only)"
        )
    }

    pub(crate) fn close(&self) {}
    pub(crate) fn present(&self) -> bool {
        false
    }
    pub(crate) fn is_closed(&self) -> bool {
        true
    }
}

#[cfg(not(target_os = "linux"))]
#[allow(unused_imports)]
pub(crate) fn evaluate_script(_window: &ScopedHostWindow, _script: &str) -> Result<String, String> {
    Err("native scoped host windows are unavailable on this platform".into())
}

#[cfg(not(target_os = "linux"))]
#[allow(unused_imports)]
pub(crate) fn evaluate_script_in_world(
    _window: &ScopedHostWindow,
    _world: Option<&str>,
    _script: &str,
) -> Result<String, String> {
    Err("native scoped host windows are unavailable on this platform".into())
}

#[cfg(not(target_os = "linux"))]
pub(crate) struct PurgeHostWindow;

#[cfg(not(target_os = "linux"))]
impl PurgeHostWindow {
    pub(crate) fn build(
        _trusted_origin: &str,
        _webkit_dir: &std::path::Path,
    ) -> anyhow::Result<Self> {
        anyhow::bail!(
            "native scoped purge host is unavailable on this platform (Linux GTK/WebKitGTK only)"
        )
    }

    pub(crate) fn purge_scope(&self, _scope: &PurgeScope) -> Result<(), String> {
        Err("native scoped purge host is unavailable on this platform".into())
    }

    pub(crate) fn close(&self) {}
}
