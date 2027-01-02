//! Reconstruct a local board from fresh reviewed bindings, not inventory claims.
use super::*;
use crate::approvals::{ApprovalLease, Card, Resource, Target, Transport};
use crate::modules::store::InstalledModule;

pub(in crate::http::app_access) struct Snapshot {
    definition: SharedDashboard,
    epoch: uuid::Uuid,
    machine: String,
    modules: Vec<(InstalledModule, String)>,
}

impl Snapshot {
    pub(in crate::http::app_access) async fn load(
        state: &Arc<AppState>,
        machine: &str,
        id: &str,
        create: bool,
    ) -> Option<Self> {
        if state.config().machine_id != machine {
            return None;
        }
        let (definition, epoch, _) = {
            let _lock = state.dashboards_lock.lock().await;
            home_snapshot(state, id, create)?
        };
        // Remote card renewal needs independent fresh peer bindings. Never
        // silently present a local subset as approval for the complete board.
        if definition
            .visible
            .iter()
            .any(|(key, shown)| *shown && key.contains(':'))
        {
            return None;
        }
        let store = state.modules.clone();
        let machine = machine.to_owned();
        tokio::task::spawn_blocking(move || {
            let mut modules = Vec::new();
            for module in store.installed() {
                if module.state.enabled
                    && module.manifest.overview.is_some()
                    && definition.shows(&module.manifest.id, module.manifest.overview_default)
                {
                    let binding = store.approval_id(&module, &machine)?;
                    modules.push((module, binding));
                }
            }
            if modules.is_empty()
                || modules.len() > 128
                || definition.visible.iter().any(|(key, shown)| {
                    *shown && !modules.iter().any(|(m, _)| &m.manifest.id == key)
                })
            {
                return None;
            }
            modules.sort_by(|(a, _), (b, _)| a.manifest.id.cmp(&b.manifest.id));
            Some(Self {
                definition,
                epoch,
                machine,
                modules,
            })
        })
        .await
        .ok()
        .flatten()
    }

    pub(in crate::http::app_access) fn resource(&self) -> Resource {
        Resource::Board {
            id: self.definition.id.clone(),
            epoch: self.epoch,
            cards: self
                .modules
                .iter()
                .map(|(module, approval)| Card {
                    target: Target {
                        machine: self.machine.clone(),
                        transport: Transport::Local,
                    },
                    module: module.manifest.id.clone(),
                    approval: approval.clone(),
                })
                .collect(),
        }
    }

    pub(in crate::http::app_access) fn presentation(&self) -> Value {
        json!({
            "name": self.definition.name,
            "cards": self.modules.iter().map(|(m, _)| json!({
                "module": m.manifest.id, "name": m.manifest.name,
                "machine": self.machine, "permissions": m.state.granted_permissions,
            })).collect::<Vec<_>>(),
        })
    }

    pub(in crate::http::app_access) async fn unchanged(&self, state: &AppState) -> bool {
        let _lock = state.dashboards_lock.lock().await;
        self.current(state)
    }

    fn current(&self, state: &AppState) -> bool {
        let Some((definition, epoch, _)) = home_snapshot(state, &self.definition.id, false) else {
            return false;
        };
        self.machine == state.config().machine_id
            && epoch == self.epoch
            && definition.visible == self.definition.visible
            && definition.automatic_cards() == self.definition.automatic_cards()
            && self.modules.iter().all(|(module, _)| {
                state
                    .modules
                    .get(&module.manifest.id)
                    .is_some_and(|current| {
                        current.state.enabled
                            && current.manifest.overview.is_some()
                            && current.grant_id("") == module.grant_id("")
                            && current.grant_ids() == module.grant_ids()
                    })
            })
    }

    pub(in crate::http::app_access) async fn offer(
        self,
        state: &AppState,
        approval: ApprovalLease,
    ) -> Response {
        let _lock = state.dashboards_lock.lock().await;
        if !self.current(state) || approval.scope().resource != self.resource() {
            return *denied();
        }
        let owner = AccessLease::Scoped {
            id: uuid::Uuid::new_v4(),
            approval,
            home: None,
            card: None,
        };
        let mut cards = BTreeMap::new();
        for (module, _) in &self.modules {
            let (live, watch) = tokio::sync::watch::channel(());
            let mut lease = owner.clone();
            if let AccessLease::Scoped { card, .. } = &mut lease {
                *card = Some(watch);
            }
            cards.insert(
                module.manifest.id.clone(),
                Page {
                    scope: Scope::Card {
                        grants: json!(module.grant_ids()),
                        default: module.manifest.overview_default,
                    },
                    launch: Launch {
                        machine: self.machine.clone(),
                        node: "local".into(),
                        module: module.manifest.id.clone(),
                    },
                    host: String::new(),
                    owner: lease,
                    peer: None,
                    destination: None,
                    instance: module
                        .grant_id("")
                        .map(|id| id.to_string())
                        .unwrap_or_default(),
                    binding: None,
                    _live: live,
                },
            );
        }
        let identity = fingerprint(
            &json!([
                "remembered-board-v1",
                self.machine,
                self.definition.id,
                self.epoch
            ])
            .to_string(),
        );
        let instance = hex::encode(fingerprint(
            &json!(
                cards
                    .iter()
                    .map(|(key, p)| (key, &p.instance))
                    .collect::<Vec<_>>()
            )
            .to_string(),
        ));
        let response = json!({ "title": self.definition.name, "expires_in_secs": TTL.as_secs(), "lease_expires_in_secs": 300 });
        let icon = self.definition.home_icon().map(str::to_owned);
        let board = Board {
            id: self.definition.id,
            epoch: self.epoch,
            deleted: AtomicBool::new(false),
            cards,
            icon,
            limited: false,
        };
        super::offer(
            state,
            Page {
                scope: Scope::Board(Arc::new(board)),
                launch: Launch {
                    machine: self.machine,
                    node: String::new(),
                    module: String::new(),
                },
                host: format!("{}.pages.orqella.invalid", hex::encode(&identity[..24])),
                owner,
                peer: None,
                destination: None,
                instance,
                binding: None,
                _live: tokio::sync::watch::channel(()).0,
            },
            response,
        )
    }
}
