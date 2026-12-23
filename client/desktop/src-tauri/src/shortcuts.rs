use super::{focus_id, unique_download_path};
use anyhow::{Context, Result, ensure};
use orqella_desktop_gateway::ShortcutCreator;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use tauri::Manager;

pub(super) fn creator(app: &tauri::AppHandle, hub: &str) -> ShortcutCreator {
    let app = app.clone();
    let hub = hub.to_owned();
    let pending = std::sync::Mutex::new(());
    Arc::new(move |request| {
        let _guard = pending
            .try_lock()
            .map_err(|_| anyhow::anyhow!("shortcut pending"))?;
        let (label, link) = destination(
            request.module,
            request.node,
            request.hub,
            &hub,
            &request.label,
        )?;
        let directory = if request.launcher {
            ensure!(cfg!(target_os = "linux"));
            app.path().data_dir()?.join("applications")
        } else {
            app.path().desktop_dir()?
        };
        ensure!(directory.is_absolute());
        let (ext, body) = document(&label, &link)?;
        let path = unique_download_path(&directory, &format!("Orqella - {label}.{ext}"));
        if !confirm(
            &app,
            format!(
                "Create this Orqella shortcut?\n\n{link}\n\n{}",
                path.display()
            ),
        )? {
            return Ok(false);
        }
        save(&path, &body)?;
        Ok(true)
    })
}

fn destination(
    module: String,
    node: String,
    hub: String,
    expected: &str,
    label: &str,
) -> Result<(String, String)> {
    ensure!(hub == expected && focus_id(&hub) && focus_id(&node) && focus_id(&module));
    let link = format!("orqella://module/{module}?hub={hub}&node={node}");
    let mut name = String::new();
    for c in label
        .chars()
        .filter(|c| c.is_alphanumeric() || " ._-·".contains(*c))
    {
        if name.len() + c.len_utf8() > 128 {
            break;
        }
        name.push(c);
    }
    let name = name.trim_matches([' ', '.']);
    Ok((
        if name.is_empty() {
            module
        } else {
            name.to_owned()
        },
        link,
    ))
}

fn save(path: &Path, body: &str) -> Result<()> {
    std::fs::create_dir_all(path.parent().context("shortcut directory")?)?;
    let mut options = std::fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(if cfg!(target_os = "linux") {
            0o700
        } else {
            0o600
        });
    }
    let mut file = options.create_new(true).write(true).open(path)?;
    file.write_all(body.as_bytes())?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn document(label: &str, link: &str) -> Result<(&'static str, String)> {
    // Use the installed executable, not a temporary AppImage mount or a
    // system URL handler that may belong to a different installation.
    let binary = match std::env::var_os("APPIMAGE") {
        Some(path) => std::path::PathBuf::from(path),
        None => std::env::current_exe()?,
    };
    ensure!(binary.is_absolute());
    let exe = binary.to_str().context("executable path")?;
    ensure!(!exe.contains(['\r', '\n', '%', '"', '\\', '$', '`']));
    Ok((
        "desktop",
        format!(
            "[Desktop Entry]\nType=Application\nName=Orqella - {label}\nExec=\"{exe}\" \"{link}\"\nIcon=io.orqella.desktop\nTerminal=false\nCategories=Utility;\n"
        ),
    ))
}

#[cfg(target_os = "windows")]
fn document(_: &str, link: &str) -> Result<(&'static str, String)> {
    Ok(("url", format!("[InternetShortcut]\r\nURL={link}\r\n")))
}

#[cfg(target_os = "macos")]
fn document(_: &str, link: &str) -> Result<(&'static str, String)> {
    let escaped = link.replace('&', "&amp;");
    Ok((
        "inetloc",
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict><key>URL</key><string>{escaped}</string></dict></plist>\n"
        ),
    ))
}

#[cfg(target_os = "linux")]
fn confirm(app: &tauri::AppHandle, message: String) -> Result<bool> {
    use gtk::prelude::*;
    let window = app.get_webview_window("main").context("main window")?;
    let (send, receive) = std::sync::mpsc::channel();
    app.run_on_main_thread(move || {
        let Ok(parent) = window.gtk_window() else {
            return;
        };
        let dialog = gtk::MessageDialog::new(
            Some(&parent),
            gtk::DialogFlags::MODAL,
            gtk::MessageType::Question,
            gtk::ButtonsType::OkCancel,
            &message,
        );
        dialog.set_default_response(gtk::ResponseType::Cancel);
        let accepted = dialog.run() == gtk::ResponseType::Ok;
        dialog.close();
        let _ = send.send(accepted);
    })?;
    Ok(receive.recv()?)
}

#[cfg(not(target_os = "linux"))]
fn confirm(_: &tauri::AppHandle, message: String) -> Result<bool> {
    Ok(rfd::MessageDialog::new()
        .set_title("Orqella Desktop")
        .set_description(message)
        .set_buttons(rfd::MessageButtons::OkCancel)
        .show()
        == rfd::MessageDialogResult::Ok)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn emit_test_shortcut() {
        let (name, url) = destination(
            "sample".into(),
            "local".into(),
            "shortcut-test".into(),
            "shortcut-test",
            "Sample",
        )
        .unwrap();
        let (ext, body) = document(&name, &url).unwrap();
        let root = std::env::var_os("RUNNER_TEMP").unwrap();
        save(&Path::new(&root).join(format!("Sample.{ext}")), &body).unwrap();
    }

    #[test]
    fn launcher_round_trips_without_commands_or_overwrites() {
        let make = |hub: &str, node: &str| {
            destination(
                "a.b".into(),
                node.into(),
                hub.into(),
                "desk",
                "../Test\nExec=bad%f\\\"$",
            )
        };
        assert!(make("other", "local").is_err());
        assert!(make("desk", "peer&path=private").is_err());
        let (label, link) = make("desk", "peer").unwrap();
        assert_eq!(label, "TestExecbadf");
        assert_eq!(
            super::super::focus_query(&url::Url::parse(&link).unwrap()).unwrap(),
            "?focus=a.b&focusNode=peer&focusHub=desk"
        );
        let (ext, body) = document(&label, &link).unwrap();
        assert!(body.replace("&amp;", "&").contains(&link));
        #[cfg(target_os = "linux")]
        assert_eq!(
            body.lines()
                .filter(|line| line.starts_with("Exec="))
                .count(),
            1
        );
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let path = dir.join(format!("Orqella - {label}.{ext}"));
        save(&path, &body).unwrap();
        assert!(save(&path, "other").is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), body);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
