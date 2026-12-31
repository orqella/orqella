use super::*;

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(in crate::http) enum Destination {
    Module { id: String },
    Board { id: String },
    App { id: String },
}

impl From<&Resource> for Destination {
    fn from(resource: &Resource) -> Self {
        match resource {
            Resource::Module { id, .. } => Self::Module { id: id.clone() },
            Resource::Board { id, .. } => Self::Board { id: id.clone() },
            Resource::App { mount, .. } => Self::App { id: mount.clone() },
        }
    }
}

pub(super) enum Snapshot {
    Module(Box<InstalledModule>, String),
    Board(pages::board::remembered::Snapshot),
    App(crate::config::ProxyConfig, destination::BoundApp),
}

impl Snapshot {
    pub(super) async fn load(
        state: &Arc<AppState>,
        machine: &str,
        destination: &Destination,
        create: bool,
    ) -> Option<Self> {
        match destination {
            Destination::Module { id } => {
                let (module, binding) = module_binding(state, machine, id).await?;
                Some(Self::Module(Box::new(module), binding))
            }
            Destination::Board { id } => Some(Self::Board(
                pages::board::remembered::Snapshot::load(state, machine, id, create).await?,
            )),
            Destination::App { id } => {
                let config = state.config();
                if config.machine_id != machine || util::validate_module_id(id).is_err() {
                    return None;
                }
                let app = config.proxy(id)?.clone();
                app.host.as_ref()?;
                let bound = destination::BoundApp {
                    machine: machine.to_owned(),
                    binding: link::app_binding(state, &app),
                };
                Some(Self::App(app, bound))
            }
        }
    }

    pub(super) fn resource(&self) -> Resource {
        match self {
            Self::Module(module, binding) => Resource::Module {
                id: module.manifest.id.clone(),
                approval: binding.clone(),
            },
            Self::Board(board) => board.resource(),
            Self::App(app, bound) => Resource::App {
                mount: app.id.clone(),
                binding: bound.binding.clone(),
            },
        }
    }

    pub(super) fn presentation(&self) -> Value {
        match self {
            Self::Module(module, _) => {
                json!({ "name": module.manifest.name, "permissions": module.state.granted_permissions })
            }
            Self::Board(board) => board.presentation(),
            Self::App(app, _) => json!({ "name": app.title, "host": app.host }),
        }
    }

    pub(super) async fn unchanged(&self, state: &AppState) -> bool {
        match self {
            Self::Module(module, _) => {
                state
                    .modules
                    .get(&module.manifest.id)
                    .is_some_and(|current| {
                        current.state.enabled
                            && current.manifest.entry.is_some()
                            && current.grant_id("") == module.grant_id("")
                            && current.grant_ids() == module.grant_ids()
                    })
            }
            Self::Board(board) => board.unchanged(state).await,
            Self::App(app, bound) => state
                .config()
                .proxy(&app.id)
                .is_some_and(|app| bound.matches(state, app)),
        }
    }

    pub(super) async fn offer(
        self,
        state: &AppState,
        approval: durable::ApprovalLease,
    ) -> Response {
        match self {
            Self::Module(module, _) => pages::renewed_local(state, approval, &module),
            Self::Board(board) => board.offer(state, approval).await,
            Self::App(app, bound) => super::super::renewed_app(state, approval, &app, bound),
        }
    }
}
