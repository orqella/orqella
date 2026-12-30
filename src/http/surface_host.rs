//! Built-in work-view entry. Static presentation carries no authority; the
//! session and module endpoints still verify every read and operation.
use super::*;
pub(super) mod entries;

pub(super) async fn entry(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if !state.config().server.dashboard {
        return StatusCode::NOT_FOUND.into_response();
    }
    shell::document(
        &state,
        &headers,
        crate::shells::ShellPage {
            html: include_str!("../../surface-host/index.html").into(),
            descriptor: json!({
                "product": null,
                "api_min": crate::shells::API_MIN,
                "api_max": crate::shells::API_VERSION,
            }),
            revision: None,
            version: env!("CARGO_PKG_VERSION").into(),
            source: crate::shells::ShellSource::Embedded,
            generation: None,
            installation: "surfacehost".into(),
        },
    )
}

pub(super) async fn asset(Path(file): Path<String>) -> Response {
    let source = match file.as_str() {
        "host.js" => include_str!("../../surface-host/host.js"),
        "board.js" => include_str!("../../surface-host/board.js"),
        "app.js" => include_str!("../../surface-host/app.js"),
        "services.js" => include_str!("../../surface-host/services.js"),
        "instance-tabs.js" => include_str!("../../surface-host/instance-tabs.js"),
        "apps.js" => include_str!("../../shell-kit/apps.js"),
        "workspace.js" => include_str!("../../shell-kit/workspace.js"),
        "destinations.js" => include_str!("../../shell-kit/destinations.js"),
        "kit.js" => include_str!("../../shell-kit/kit.js"),
        "surfaces.js" => include_str!("../../shell-kit/surfaces.js"),
        "origins.js" => include_str!("../../shell-kit/origins.js"),
        "broker.js" => include_str!("../../shell-kit/broker.js"),
        "recording.js" => include_str!("../../shell-kit/recording.js"),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    shell_control::js(source)
}
