//! Each leased app has its own GTK window. Dashboard and Desktop settings
//! use Tauri. Apps have private website data and no Tauri IPC.
use super::*;
use orqella_desktop_gateway::{AppView, AppViewOpener, NotificationRequest, NotificationSender};
use sha2::{Digest, Sha256};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::{Rc, Weak},
};
use tokio::sync::oneshot;
use webkit2gtk::{BackForwardListExt, LoadEvent, UserContentManagerExt, WebViewExt};
use wry::{WebViewBuilderExtUnix, WebViewExtUnix};

pub(super) fn opener(
    app: &tauri::AppHandle,
    state: &Arc<AppState>,
    profile: &str,
    machine: &str,
) -> AppViewOpener {
    let session = state.session.load(Ordering::SeqCst);
    let app = app.clone();
    let profile = profile.to_owned();
    let machine = machine.to_owned();
    Arc::new(move |owner, first, handoff, notify| {
        ensure_session_current(&app.state::<Arc<AppState>>(), session)?;
        let root = app.path().app_local_data_dir()?.join("app-profiles");
        create_private_dir(&root)?;
        let key = serde_json::to_vec(&(&profile, &machine, owner))?;
        let directory = root.join(format!("{:x}", Sha256::digest(key)));
        create_private_dir(&directory)?;
        let window = app
            .get_webview_window("main")
            .context("missing dashboard")?;
        let (ready, loaded) = oneshot::channel();
        let (done, closed) = oneshot::channel();
        let (next, navigate) = oneshot::channel();
        let (stop, destroy) = oneshot::channel();
        let (focus, raise) = tokio::sync::mpsc::channel(1);
        let (node, rest) = owner.split_once('|').context("missing app owner")?;
        let (mount, _) = rest.split_once('|').context("missing app mount")?;
        let launch = Launch {
            title: format!("{mount} · {node} — Orqella"),
            raise,
            first,
            handoff,
            directory,
            ready,
            done,
            navigate,
            destroy,
            notify,
        };
        let handle = app.clone();
        window.with_webview(move |platform| {
            if ensure_session_current(&handle.state::<Arc<AppState>>(), session).is_ok()
                && launch.attach(handle, platform.inner()).is_err()
            {
                tracing::warn!("could not attach the application view");
            }
        })?;
        Ok(AppView {
            loaded,
            closed,
            focus,
            navigate: Box::new(move |url| {
                next.send(url).map_err(|_| anyhow::anyhow!("app closed"))
            }),
            destroy: Box::new(move || {
                let _ = stop.send(());
            }),
        })
    })
}

thread_local! {
    // One WebKit context per persistent app directory, shared by every live
    // view of that app. Each live view holds a strong reference until its
    // webview drops, so the data manager and cookie storage stay stable.
    static CONTEXTS: RefCell<HashMap<PathBuf, Weak<RefCell<wry::WebContext>>>> =
        RefCell::new(HashMap::new());
}

fn shared_context(directory: PathBuf) -> Rc<RefCell<wry::WebContext>> {
    CONTEXTS.with(|contexts| {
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

struct Launch {
    title: String,
    raise: tokio::sync::mpsc::Receiver<()>,
    first: url::Url,
    handoff: bool,
    directory: PathBuf,
    ready: oneshot::Sender<()>,
    done: oneshot::Sender<()>,
    navigate: oneshot::Receiver<url::Url>,
    destroy: oneshot::Receiver<()>,
    notify: NotificationSender,
}

impl Launch {
    fn attach(mut self, app: tauri::AppHandle, dashboard: webkit2gtk::WebView) -> Result<()> {
        if !matches!(
            self.destroy.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ) {
            return Ok(());
        }
        let main = dashboard
            .toplevel()
            .and_then(|w| w.downcast::<gtk::Window>().ok())
            .context("missing dashboard window")?;
        let application = main.application().context("missing GTK application")?;
        let name = format!("orqella-app-{}", uuid::Uuid::new_v4().simple());
        let panel = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let back = gtk::Button::with_label("Back");
        let close = gtk::Button::with_label("Close app");
        back.set_tooltip_text(Some("Back (Alt+Left)"));
        close.set_tooltip_text(Some("Close this window (Ctrl+W)"));
        bar.pack_start(&back, false, false, 0);
        bar.pack_end(&close, false, false, 0);
        panel.pack_start(&bar, false, false, 4);

        let origin = self.first.origin();
        let allowed = origin.clone();
        let links = origin.clone();
        let navigation = app.clone();
        let downloads = app.clone();
        let completed = app.clone();
        let context = shared_context(self.directory.clone());
        let target = Rc::new(gtk::glib::WeakRef::<webkit2gtk::WebView>::new());
        let link_target = target.clone();
        let web = {
            let mut context = context.borrow_mut();
            wry::WebViewBuilder::new_with_web_context(&mut context)
                .with_initialization_script_for_main_only(
                    shell_marker_script(
                        std::env::var_os("WEBKIT_DMABUF_RENDERER_FORCE_SHM").is_some(),
                    ),
                    false,
                )
                .with_navigation_handler(move |value| {
                    url::Url::parse(&value).is_ok_and(|url| {
                        url.origin() == allowed
                            && url.username().is_empty()
                            && url.password().is_none()
                    })
                })
                .with_new_window_req_handler(move |value, _| {
                    if let Ok(url) = url::Url::parse(&value) {
                        if url.origin() == links {
                            if let Some(view) = link_target.upgrade() {
                                view.load_uri(url.as_str());
                            }
                        } else if new_window_action(&navigation.state::<Arc<AppState>>(), &url)
                            == NewWindowAction::External
                        {
                            open_external(url.as_str());
                        }
                    }
                    wry::NewWindowResponse::Deny
                })
                .with_download_started_handler(move |value, destination| {
                    url::Url::parse(&value).is_ok_and(|url| {
                        handle_download_event(
                            &downloads,
                            DownloadEvent::Requested { url, destination },
                        )
                    })
                })
                .with_download_completed_handler(move |value, path, success| {
                    if let Ok(url) = url::Url::parse(&value) {
                        handle_download_event(
                            &completed,
                            DownloadEvent::Finished { url, path, success },
                        );
                    }
                })
                .build_gtk(&panel)?
        };
        let view = web.webview();
        target.set(Some(&view));
        notifications(&view, &origin, self.notify)?;
        let ready = Cell::new(Some(self.ready));
        // None while the login page owns the view. A handoff may create
        // multiple history entries, none of which belong to the app.
        let boundary = Rc::new(Cell::new((!self.handoff).then_some(0)));
        let committed = Rc::new(Cell::new(false));
        let started = boundary.clone();
        let loaded = committed.clone();
        view.connect_load_changed(move |view, event| {
            if event == LoadEvent::Committed && started.get().is_some() {
                loaded.set(true);
            }
            if event == LoadEvent::Finished
                && view
                    .uri()
                    .and_then(|s| url::Url::parse(&s).ok())
                    .is_some_and(|u| u.origin() == origin)
                && let Some(tx) = ready.take()
            {
                let _ = tx.send(());
            }
        });

        let done = Rc::new(Cell::new(Some(self.done)));
        let finish = move || {
            if let Some(tx) = done.take() {
                let _ = tx.send(());
            }
        };
        let leave = finish.clone();
        let skip = boundary.clone();
        let active = committed.clone();
        let go_back = move || {
            if active.get()
                && let Some(first) = skip.get()
                && let Some(view) = target.upgrade()
                && let Some(history) = view.back_forward_list()
                && history.back_list().len() > first
                && let Some(item) = history.back_item()
            {
                // go_back can skip a pushState and revisit a spent login link.
                view.go_to_back_forward_list_item(&item);
                view.grab_focus();
            } else {
                leave();
            }
        };
        shortcuts(&app, &view, committed, go_back.clone(), finish.clone());
        back.connect_clicked(move |_| go_back());
        let leave = finish.clone();
        close.connect_clicked(move |_| leave());
        let leave = finish.clone();
        view.connect_close(move |_| leave());
        let leave = finish.clone();
        view.connect_web_process_terminated(move |_, _| leave());
        // Do not make these transient or modal: tiling compositors should
        // manage the dashboard and each app as independent top-levels.
        // Every launch gets its own window; never replace or reuse a sibling.
        let window = gtk::Window::new(gtk::WindowType::Toplevel);
        window.set_widget_name(&name);
        window.set_application(Some(&application));
        window.set_default_size(1120, 760);
        window.set_title(&self.title);
        window.add(&panel);
        let destroyed = window.connect_destroy(move |_| finish());
        app.state::<Arc<AppState>>()
            .app_windows
            .fetch_add(1, Ordering::SeqCst);
        window.show_all();
        window.present();
        view.grab_focus();
        view.load_uri(self.first.as_str());

        // GTK objects live and die on the UI thread. The gateway owns the
        // lifetime, including cancellations while a handoff is loading.
        gtk::glib::MainContext::default().spawn_local(async move {
            let mut navigating = self.handoff;
            loop {
                tokio::select! {
                    biased;
                    _ = &mut self.destroy => break,
                    next = &mut self.navigate, if navigating => {
                        navigating = false;
                        if let Ok(url) = next {
                            if let Some(history) = view.back_forward_list() {
                                boundary.set(Some(history.back_list().len() + 1));
                            }
                            view.load_uri(url.as_str());
                        }
                    }
                    Some(()) = self.raise.recv() => {
                        window.present();
                        view.grab_focus();
                    }
                }
            }
            window.disconnect(destroyed);
            if panel.parent().is_some() {
                window.remove(&panel);
                window.close();
            }
            drop(web);
            drop(view);
            drop(context);
            app.state::<Arc<AppState>>()
                .app_windows
                .fetch_sub(1, Ordering::SeqCst);
            retire_hidden_launcher(&app);
        });
        Ok(())
    }
}

// Only the isolated top-frame script can reach this message handler. Keep
// the existing postMessage contract without exposing a bridge to app code.
fn notifications(
    view: &webkit2gtk::WebView,
    origin: &url::Origin,
    send: NotificationSender,
) -> Result<()> {
    use webkit2gtk::{UserContentInjectedFrames, UserScript, UserScriptInjectionTime};
    let manager = view
        .user_content_manager()
        .context("missing content manager")?;
    let world = "orqella-app-notifications";
    let origin = origin.ascii_serialization();
    manager.connect_script_message_received(Some("notify"), move |_, message| {
        if let Some(value) = message.js_value()
            && let Ok(request) = serde_json::from_str::<NotificationRequest>(&value.to_string())
        {
            send(request.title, request.body);
        }
    });
    anyhow::ensure!(manager.register_script_message_handler_in_world("notify", world));
    let script = r#"
      if (location.origin === __ORIGIN__) addEventListener("message", event => {
        if (!event.isTrusted || event.source !== window || event.origin !== location.origin ||
            event.data?.type !== "orqella:notify") return;
        const {title, body = ""} = event.data;
        if (typeof title === "string" && typeof body === "string")
          webkit.messageHandlers.notify.postMessage(JSON.stringify({title, body}));
      });
    "#
    .replace("__ORIGIN__", &serde_json::to_string(&origin)?);
    manager.add_script(&UserScript::for_world(
        &script,
        UserContentInjectedFrames::TopFrame,
        UserScriptInjectionTime::Start,
        world,
        &[],
        &[],
    ));
    Ok(())
}

fn shortcuts(
    app: &tauri::AppHandle,
    view: &webkit2gtk::WebView,
    committed: Rc<Cell<bool>>,
    back: impl Fn() + 'static,
    close: impl Fn() + 'static,
) {
    use gtk::gdk::{ModifierType, keys::constants as key};
    use gtk::glib::Propagation::{Proceed, Stop};
    let app = app.clone();
    let zoom = Rc::new(Cell::new(
        app.state::<Arc<AppState>>()
            .zoom_index
            .load(Ordering::SeqCst),
    ));
    view.set_zoom_level(ZOOM_LEVELS[zoom.get()]);
    let scroll = zoom.clone();
    let delta = Cell::new(0.);
    view.connect_scroll_event(move |view, event| {
        use gtk::gdk::ScrollDirection;
        if !event.state().contains(ModifierType::CONTROL_MASK) {
            return Proceed;
        }
        let change = match event.direction() {
            ScrollDirection::Up => 1.,
            ScrollDirection::Down => -1.,
            ScrollDirection::Smooth => delta.get() - event.delta().1,
            _ => return Proceed,
        };
        if change.abs() >= 1. {
            delta.set(0.);
            scroll.set(zoom_index_after(scroll.get(), change.signum() as i32));
            view.set_zoom_level(ZOOM_LEVELS[scroll.get()]);
        } else {
            delta.set(change);
        }
        Stop
    });
    view.connect_key_press_event(move |view, event| {
        let ctrl = event.state().contains(ModifierType::CONTROL_MASK);
        let shift = event.state().contains(ModifierType::SHIFT_MASK);
        match event.keyval() {
            key::period | key::greater if ctrl && shift => show_recovery(&app),
            key::comma if ctrl => show_settings(&app),
            key::equal | key::plus | key::minus | key::_0 if ctrl => {
                let step = match event.keyval() {
                    key::_0 => 0,
                    key::minus => -1,
                    _ => 1,
                };
                zoom.set(zoom_index_after(zoom.get(), step));
                view.set_zoom_level(ZOOM_LEVELS[zoom.get()]);
            }
            key::F5 | key::r if event.keyval() == key::F5 || ctrl => {
                if committed.get() {
                    view.reload();
                }
            }
            key::Back => back(),
            key::Left if event.state().contains(ModifierType::MOD1_MASK) => back(),
            key::w if ctrl => close(),
            _ => return Proceed,
        }
        Stop
    });
}
