use super::*;
use std::{io, sync::Mutex};

/// Stored in the transfer ledger. The rule itself stays in the versioned catalog.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Run {
    pub(crate) id: u64,
    revision: u64,
    pub(crate) name: String,
    stamp: [u8; 32],
    nonce: String,
    #[serde(default)]
    automatic: bool,
    pub(crate) moving: bool,
}

impl Rule {
    pub(super) fn executable(&self) -> bool {
        self.kind == Kind::File
            && (self.action == Operation::Copy || self.action.moves())
            && !self
                .conditions
                .iter()
                .any(|c| matches!(c, Condition::Duplicate(_)))
    }
}
pub(super) fn start(
    core: &ExplorerCore,
    entry: &Value,
    token: &str,
    authorize_move: bool,
    automatic: bool,
) -> Result<Value, String> {
    let rule: Rule = serde_json::from_value(entry["rule"].clone()).map_err(|e| e.to_string())?;
    if !rule.executable() || (rule.action.moves() && (!authorize_move || automatic)) {
        return Err(
            "La acción requiere una autorización de movimiento o solo admite simulación".into(),
        );
    }
    let stamp = stamp(&rule)?;
    let mut previews = core.automation_previews.lock().unwrap();
    let preview = previews
        .iter_mut()
        .find(|p| {
            !token.is_empty()
                && p.token == token
                && p.revisions
                    .iter()
                    .any(|(id, rev)| entry["id"] == *id && entry["revision"] == *rev)
                && p.stamp == stamp
                && p.created.elapsed() <= Duration::from_secs(600)
        })
        .ok_or("Vuelve a simular la revisión guardada")?;
    let mut plan = preview.plan.take().ok_or("Esta simulación ya se utilizó")?;
    drop(previews);
    if plan.items.is_empty() {
        return Err("La simulación no contiene entradas ejecutables".into());
    }
    let run = Run {
        automatic,
        id: entry["id"].as_u64().ok_or("Regla sin identificador")?,
        revision: entry["revision"].as_u64().ok_or("Falta la revisión")?,
        name: rule.name,
        stamp,
        nonce: token.to_owned(),
        moving: rule.action.moves(),
    };
    let destination = rule.destination.ok_or("Falta el destino autorizado")?;
    let args = json!({"sources":plan.items.keys().collect::<Vec<_>>(),"destination":destination,"action":if run.moving {"move"}else{"copy"}});
    plan.rule = Some(run);
    let _admission = core.network_lifecycle.lock().unwrap();
    core.transfers.start_selected(&args, Some(plan))
}
impl Run {
    pub(crate) fn check(
        &self,
        config: &Path,
        path: &Path,
        destination: &Path,
        moving: bool,
        subdirectory: Option<&Path>,
        cancel: &AtomicBool,
    ) -> io::Result<()> {
        let invalid = || {
            io::Error::other(
                "Cambió la regla o una condición de la simulación. Revisa la selección",
            )
        };
        let book = storage::load(config, STORE, Value::Null).map_err(io::Error::other)?;
        let row = book["rules"]
            .as_array()
            .and_then(|r| {
                r.iter()
                    .find(|row| row["id"] == self.id && row["revision"] == self.revision)
            })
            .ok_or_else(invalid)?;
        let rule: Rule = serde_json::from_value(row["rule"].clone()).map_err(io::Error::other)?;
        if self.automatic {
            triggers::validate(row).map_err(io::Error::other)?;
        }
        let parent = path.parent().ok_or_else(invalid)?;
        if !rule.executable()
            || stamp(&rule).map_err(io::Error::other)? != self.stamp
            || self.moving != moving
            || rule.action.moves() != moving
            || rule.action.organizes() != subdirectory.is_some()
            || rule.destination.as_deref() != Some(destination)
            || !rule.sources.iter().any(|dir| dir == parent)
            || rule.excluded.iter().any(|p| path.starts_with(p))
            || row["conflict"] != "skip"
        {
            return Err(invalid());
        }
        let fd = journal::folder(parent)?;
        let anchored = PathBuf::from(format!("/proc/self/fd/{}", fd.as_raw_fd()))
            .join(path.file_name().ok_or_else(invalid)?);
        let meta = fs::symlink_metadata(&anchored)?;
        if !meta.is_file()
            || !meta
                .modified()?
                .elapsed()
                .is_ok_and(|d| d >= Duration::from_secs(2))
        {
            return Err(invalid());
        }
        let patterns = rule.validate().map_err(io::Error::other)?;
        let extra = Extra {
            dimensions: rule
                .conditions
                .iter()
                .any(|c| matches!(c, Condition::MinWidth(_) | Condition::MinHeight(_)))
                .then(|| image_size(&anchored))
                .flatten(),
            audio: (rule.action == Operation::ByAlbum
                || rule
                    .conditions
                    .iter()
                    .any(|c| matches!(c, Condition::Artist(_) | Condition::Album(_))))
            .then(|| crate::conversion::audio_tags(&anchored, cancel))
            .flatten(),
            duplicate: false,
        };
        let now = Local::now().timestamp();
        let mut matches = rule
            .conditions
            .iter()
            .zip(patterns)
            .map(|(c, p)| c.matches(path, &anchored, &meta, p.as_ref(), now, &extra));
        if !rule.conditions.is_empty()
            && !(if rule.any {
                matches.any(|m| m)
            } else {
                matches.all(|m| m)
            })
        {
            return Err(invalid());
        }
        if let Some(expected) = subdirectory {
            let target = destination_parts(&rule, path, &meta, &extra).map_err(io::Error::other)?;
            if target.parent() != Some(expected) || target.file_name() != path.file_name() {
                return Err(invalid());
            }
        }
        Ok(())
    }
    pub(super) fn trigger_failure(
        core: &ExplorerCore,
        entry: &Value,
        error: &str,
    ) -> Result<(), String> {
        let rule: Rule =
            serde_json::from_value(entry["rule"].clone()).map_err(|e| e.to_string())?;
        let id = entry["id"].as_u64().ok_or("Falta la regla")?;
        let revision = entry["revision"].as_u64().ok_or("Falta la revisión")?;
        let run = Self {
            automatic: true,
            id,
            revision,
            stamp: stamp(&rule)?,
            name: rule.name,
            moving: false,
            nonce: format!("trigger-{id}-{revision}"),
        };
        run.record(&core.config_dir, "failed", "", &[], Some(error))
    }
    pub(crate) fn record(
        &self,
        config: &Path,
        state: &str,
        transfer: &str,
        results: &[Value],
        error: Option<&str>,
    ) -> Result<(), String> {
        // Queue admission and cancellation can call this from different threads.
        static WRITE: Mutex<()> = Mutex::new(());
        let _lock = WRITE.lock().unwrap();
        let mut records = history(config)?;
        let rows = records
            .as_array_mut()
            .ok_or("Historial de automatizaciones inválido")?;
        if state == "completed"
            && rows
                .iter()
                .any(|r| r["run"] == self.nonce && r["state"] == state)
        {
            return Ok(());
        }
        rows.retain(|r| r["run"] != self.nonce);
        rows.insert(0,json!({"ruleId":self.id,"revision":self.revision,"run":self.nonce,"name":self.name,
            "transfer":transfer,"state":state,"time":Local::now().to_rfc3339(),"processed":results.len(),"entries":results,
            "skipped":results.iter().filter(|r|r["action"]=="skipped").count(),"error":error}));
        rows.truncate(100);
        // Bound private path history on small disks while keeping the newest run.
        let mut size = 0;
        let mut count = 0;
        for row in rows.iter() {
            size += serde_json::to_vec(row).map_err(|e| e.to_string())?.len();
            if count > 0 && size > 4 << 20 {
                break;
            }
            count += 1;
        }
        rows.truncate(count);
        storage::save(config, "automation-runs", &records).map(|_| ())
    }
}
pub(super) fn history(config: &Path) -> Result<Value, String> {
    let runs = storage::load(config, "automation-runs", json!([]))?;
    if !runs.is_array() {
        return Err("Historial de automatizaciones inválido".into());
    }
    Ok(runs)
}
