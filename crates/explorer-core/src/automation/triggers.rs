use super::*;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum TriggerMode {
    Change,
    Scheduled,
    Open,
}

#[derive(Clone)]
pub struct Subscription {
    pub id: u64,
    pub revision: u64,
    pub mode: TriggerMode,
    pub sources: Vec<PathBuf>,
    pub minutes: u64,
    pub priority: u8,
}
#[derive(Clone, Serialize, Deserialize)]
struct Grant {
    boot: String,
    roots: BTreeMap<PathBuf, Identity>,
    destination: Identity,
}
impl Grant {
    fn overlaps(&self, other: &Self) -> bool {
        self.roots
            .values()
            .any(|r| r.same_directory_inode(&other.destination))
            || other
                .roots
                .values()
                .any(|r| r.same_directory_inode(&self.destination))
    }
    fn check(&self, rule: &Rule) -> Result<(), String> {
        if !rule.executable()
            || rule.action != Operation::Copy
            || self.boot != journal::boot().map_err(|e| e.to_string())?
            || rule.sources.len() != self.roots.len()
            || self.overlaps(self)
        {
            return Err("La autorización automática debe renovarse con una simulación".into());
        }
        let pairs = rule.sources.iter().map(|p| (p, self.roots.get(p))).chain(
            rule.destination
                .iter()
                .map(|p| (p, Some(&self.destination))),
        );
        for (p, expected) in pairs {
            let current = Identity::fd(&journal::folder(p).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
            if !current.recoverable() || !expected.is_some_and(|i| i.directory_matches(&current)) {
                return Err(format!(
                    "Cambió la carpeta autorizada o su montaje · {}",
                    p.display()
                ));
            }
        }
        Ok(())
    }
}
pub(super) fn configure(
    core: &ExplorerCore,
    book: &mut Value,
    index: usize,
    opts: &Value,
) -> Result<Value, String> {
    let entry = &book["rules"][index];
    let revision = entry["revision"]
        .as_u64()
        .and_then(|r| r.checked_add(1))
        .ok_or("Revisión inválida")?;
    let mode = opts["mode"].as_str().ok_or("Elige un modo")?;
    if mode == "manual" {
        let row = &mut book["rules"][index];
        row["enabled"] = json!(false);
        row["mode"] = json!("manual");
        row["revision"] = json!(revision);
        row.as_object_mut().unwrap().remove("grant");
    } else {
        let _: TriggerMode =
            serde_json::from_value(json!(mode)).map_err(|_| "Disparador no disponible")?;
        let minutes = opts["minutes"].as_u64().unwrap_or(15);
        if opts["confirmed"] != true || !(1..=10080).contains(&minutes) {
            return Err("Confirma el modo y el intervalo de 1 a 10080 minutos".into());
        }
        let rule: Rule =
            serde_json::from_value(entry["rule"].clone()).map_err(|e| e.to_string())?;
        let stamp = stamp(&rule)?;
        let mut previews = core.automation_previews.lock().unwrap();
        let preview = previews
            .iter_mut()
            .find(|p| {
                p.created.elapsed() <= Duration::from_secs(600)
                    && !p.token.is_empty()
                    && opts["token"] == p.token
                    && p.stamp == stamp
                    && p.revisions
                        .iter()
                        .any(|(id, r)| entry["id"] == *id && entry["revision"] == *r)
            })
            .ok_or("Simula la revisión guardada antes de habilitarla")?;
        let plan = preview.plan.as_ref().ok_or("Vuelve a simular la regla")?;
        let grant = Grant {
            boot: plan.boot.clone(),
            roots: preview.roots.clone(),
            destination: plan.destination.clone(),
        };
        grant.check(&rule)?;
        for row in book["rules"]
            .as_array()
            .ok_or("Catálogo dañado")?
            .iter()
            .filter(|r| r["enabled"] == true && r["id"] != entry["id"])
        {
            let other: Grant =
                serde_json::from_value(row["grant"].clone()).map_err(|e| e.to_string())?;
            if grant.overlaps(&other) {
                return Err("Una carpeta de salida alimentaría otra regla automática".into());
            }
        }
        preview.plan = None;
        let row = &mut book["rules"][index];
        row["grant"] = json!(grant);
        row["enabled"] = json!(true);
        row["mode"] = json!(mode);
        row["minutes"] = json!(minutes);
        row["revision"] = json!(revision);
    }
    storage::save(&core.config_dir, STORE, book)?;
    Ok(json!({"ok":1,"revision":revision}))
}
pub(super) fn validate(row: &Value) -> Result<(), String> {
    if row["enabled"] != true {
        return Err("La regla automática está deshabilitada".into());
    }
    let grant: Grant = serde_json::from_value(row["grant"].clone()).map_err(|e| e.to_string())?;
    let rule: Rule = serde_json::from_value(row["rule"].clone()).map_err(|e| e.to_string())?;
    grant.check(&rule)
}

pub fn subscriptions(core: &ExplorerCore) -> Result<Vec<Subscription>, String> {
    if !core.transfers.available() {
        return Ok(Vec::new());
    }
    let book = storage::load(&core.config_dir, STORE, json!({"rules":[]}))?;
    let mut list = Vec::new();
    for row in book["rules"]
        .as_array()
        .ok_or("Catálogo dañado")?
        .iter()
        .filter(|r| r["enabled"] == true)
    {
        let rule: Rule = serde_json::from_value(row["rule"].clone()).map_err(|e| e.to_string())?;
        list.push(Subscription {
            id: row["id"].as_u64().ok_or("Regla sin ID")?,
            revision: row["revision"].as_u64().ok_or("Falta revisión")?,
            mode: serde_json::from_value(row["mode"].clone()).map_err(|e| e.to_string())?,
            sources: rule.sources,
            minutes: row["minutes"]
                .as_u64()
                .filter(|m| (1..=10080).contains(m))
                .ok_or("Intervalo inválido")?,
            priority: rule.priority,
        });
    }
    list.sort_by_key(|s| std::cmp::Reverse(s.priority));
    Ok(list)
}

/// Internal desktop event, never accepts file paths or permission from the renderer.
/// True asks the dispatcher to retry after backoff when the resource budget allows it.
pub fn trigger(
    core: &ExplorerCore,
    subscription: &Subscription,
    cancel: &AtomicBool,
) -> Result<bool, String> {
    let result = run_trigger(core, subscription, cancel);
    if let Err(error) = &result {
        if !cancel.load(Ordering::Acquire) {
            let book = storage::load(&core.config_dir, STORE, Value::Null)?;
            if let Some(row) = book["rules"].as_array().and_then(|rows| {
                rows.iter().find(|r| {
                    r["id"] == subscription.id
                        && r["revision"] == subscription.revision
                        && r["enabled"] == true
                })
            }) {
                Run::trigger_failure(core, row, error)?;
            }
        }
    }
    result
}
fn run_trigger(
    core: &ExplorerCore,
    subscription: &Subscription,
    cancel: &AtomicBool,
) -> Result<bool, String> {
    if let Some(active) = core.transfers.rule_state(subscription.id) {
        return Ok(active);
    }
    let load = || -> Result<Value, String> {
        let book = storage::load(&core.config_dir, STORE, Value::Null)?;
        let row = book["rules"]
            .as_array()
            .and_then(|rs| {
                rs.iter().find(|r| {
                    r["id"] == subscription.id
                        && r["revision"] == subscription.revision
                        && r["enabled"] == true
                })
            })
            .ok_or("Autorización caducada")?
            .clone();
        validate(&row)?;
        Ok(row)
    };
    let row = load()?;
    let rule: Rule = serde_json::from_value(row["rule"].clone()).map_err(|e| e.to_string())?;
    let budget = core.resources.budget();
    if core.resources.describe(&rule.sources[0])["limited"] == true
        || core.transfers.activity().load(Ordering::Acquire)
    {
        return Ok(true);
    }
    let _permit = core.resources.acquire(
        crate::performance::Priority::Background,
        &[&rule.sources[0]],
        Some(cancel),
    )?;
    let result = simulate_limited(core, &rule, cancel, |_, _| {}, Some(budget.batch.max(1)))?;
    if cancel.load(Ordering::Acquire) || result["executableCount"] == 0 {
        return Ok(false);
    }
    let _lock = core.tool_preferences.lock().unwrap();
    let row = load()?;
    if core.transfers.rule_state(subscription.id).is_none() {
        execution::start(
            core,
            &row,
            result["runToken"]
                .as_str()
                .ok_or("Simulación sin selección")?,
            false,
            true,
        )?;
    }
    Ok(result["truncated"] == true)
}
