//! Fleet snapshots use absolute identities on the wire. Never resolve through a
//! display name, substitute an installed copy or import another hub's routes.
use super::*;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::http) struct FleetSnapshot {
    pub(super) destination: String,
    pub(super) dashboard: DashboardSyncPayload,
    pub(super) icon: Option<String>,
}

fn identity(machine: &str, module: &str) -> std::result::Result<(), String> {
    if machine == "local"
        || util::validate_module_id(machine).is_err()
        || util::validate_module_id(module).is_err()
    {
        return Err("Invalid fleet card identity".into());
    }
    Ok(())
}

impl DashboardSyncPayload {
    pub(super) fn qualify(&mut self, source: &str) -> std::result::Result<(), String> {
        self.remap(|key| {
            let (machine, module) = key.split_once(':').unwrap_or((source, key));
            identity(machine, module)?;
            if machine == source && key.contains(':') {
                return Err("A hub-local card must use a bare module ID".into());
            }
            Ok(format!("{machine}:{module}"))
        })
    }

    fn remap(
        &mut self,
        key: impl Fn(&str) -> std::result::Result<String, String>,
    ) -> std::result::Result<(), String> {
        self.visible = std::mem::take(&mut self.visible)
            .into_iter()
            .map(|(id, shown)| Ok((key(&id)?, shown)))
            .collect::<std::result::Result<_, String>>()?;
        validate_visible(&self.visible)?;
        for (profile, layout) in &mut self.layouts {
            validate_layout(profile, layout)?;
            strip_sync_extensions(layout);
            for field in ["order", "fullWidth"] {
                if let Some(entries) = layout.get_mut(field).and_then(Value::as_array_mut) {
                    for entry in entries {
                        *entry = Value::String(key(entry.as_str().expect("validated layout key"))?);
                    }
                }
            }
            for field in ["sizes", "positions"] {
                if let Some(entries) = layout.get_mut(field).and_then(Value::as_object_mut) {
                    for (id, geometry) in std::mem::take(entries) {
                        entries.insert(key(&id)?, geometry);
                    }
                }
            }
            validate_layout(profile, layout)?;
        }
        Ok(())
    }
}

impl FleetSnapshot {
    pub(super) fn localize(&mut self) -> std::result::Result<(), String> {
        if self.icon.as_ref().is_some_and(|v| !valid_icon(v)) {
            return Err("Invalid dashboard icon".into());
        }
        self.dashboard.remap(|key| {
            let (machine, module) = key.split_once(':').ok_or("Fleet cards require a machine")?;
            identity(machine, module)?;
            Ok(if machine == self.destination {
                module.to_owned()
            } else {
                key.to_owned()
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fleet_round_trip_keeps_three_instances_offline_slots_and_private_extensions_local() {
        let mut dashboard: DashboardSyncPayload = serde_json::from_value(json!({
            "id":"ops","name":"Ops","visible":{"sample":true,"b:sample":true,"c:sample":true,"missing:other":false},
            "layouts":{"desktop":{"order":["sample","b:sample","c:sample"],"fullWidth":["b:sample"],
                "positions":{"sample":{"x":1,"y":3,"secret":true},"b:sample":{"x":5,"y":1}},
                "sizes":{"c:sample":{"height":7}},"private":true},"mobile":{"order":["c:sample","sample","b:sample"]}}
        })).unwrap();
        dashboard.qualify("a").unwrap();
        let mut packet = FleetSnapshot {
            destination: "b".into(),
            dashboard,
            icon: None,
        };
        packet.localize().unwrap();
        let mut doc = DashboardDocument::default();
        let saved = merge_dashboard(&mut doc, packet.dashboard.clone(), None).unwrap();
        assert_eq!(saved.visible.len(), 4);
        assert!(!saved.visible["missing:other"]);
        assert_eq!(
            saved.layouts["desktop"],
            json!({"order":["a:sample","sample","c:sample"],
            "fullWidth":["sample"],"positions":{"a:sample":{"x":1,"y":3},"sample":{"x":5,"y":1}},
            "sizes":{"c:sample":{"height":7}}})
        );
        assert_eq!(
            saved.layouts["mobile"]["order"],
            json!(["c:sample", "a:sample", "sample"])
        );
        packet.dashboard.qualify("b").unwrap();
        packet.destination = "a".into();
        packet.localize().unwrap();
        assert_eq!(
            packet.dashboard.layouts["mobile"]["order"],
            json!(["c:sample", "sample", "b:sample"])
        );
        packet.dashboard.visible.insert("sample".into(), true);
        assert!(packet.localize().is_err());
    }
}
