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

fn invalid() -> io::Error {
    io::Error::other("Cambió la regla o una condición de la simulación. Revisa la selección")
}

impl Rule {
    fn checked_metadata(
        &self,
        path: &Path,
        cancel: &AtomicBool,
    ) -> io::Result<(fs::Metadata, Extra)> {
        let parent = path.parent().ok_or_else(invalid)?;
        let fd = journal::folder(parent)?;
        let anchored = PathBuf::from(format!("/proc/self/fd/{}", fd.as_raw_fd()))
            .join(path.file_name().ok_or_else(invalid)?);
        let meta = fs::symlink_metadata(&anchored)?;
        if (self.kind == Kind::File && !meta.is_file())
            || (self.kind == Kind::Folder && !meta.is_dir())
            || !meta
                .modified()?
                .elapsed()
                .is_ok_and(|d| d >= Duration::from_secs(2))
        {
            return Err(invalid());
        }
        let patterns = self.validate().map_err(io::Error::other)?;
        let extra = Extra {
            dimensions: self
                .conditions
                .iter()
                .any(|c| matches!(c, Condition::MinWidth(_) | Condition::MinHeight(_)))
                .then(|| image_size(&anchored))
                .flatten(),
            audio: (self.action == Operation::ByAlbum
                || self
                    .conditions
                    .iter()
                    .any(|c| matches!(c, Condition::Artist(_) | Condition::Album(_))))
            .then(|| crate::conversion::audio_tags(&anchored, cancel))
            .flatten(),
            duplicate: false,
        };
        let now = Local::now().timestamp();
        let mut matches = self
            .conditions
            .iter()
            .zip(patterns)
            .map(|(c, p)| c.matches(path, &anchored, &meta, p.as_ref(), now, &extra));
        if !self.conditions.is_empty()
            && !(if self.any {
                matches.any(|m| m)
            } else {
                matches.all(|m| m)
            })
        {
            return Err(invalid());
        }
        Ok((meta, extra))
    }

    pub(super) fn executable(&self) -> bool {
        (self.kind == Kind::File
            && (self.action == Operation::Copy || self.action.moves() || self.action.edits())
            || self.action == Operation::CreateFolder)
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
    if !rule.executable()
        || ((rule.action.moves() || rule.action == Operation::Rename) && !authorize_move)
        || (automatic && rule.action != Operation::Copy)
    {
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
    let destination = rule
        .execution_root()
        .ok_or("Falta el destino autorizado")?
        .to_owned();
    let run = Run {
        automatic,
        id: entry["id"].as_u64().ok_or("Regla sin identificador")?,
        revision: entry["revision"].as_u64().ok_or("Falta la revisión")?,
        name: rule.name,
        stamp,
        nonce: token.to_owned(),
        moving: rule.action.moves(),
    };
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
        let rule = self.authorized_rule(config, path, destination)?;
        if rule.action.edits()
            || self.moving != moving
            || rule.action.moves() != moving
            || rule.action.organizes() != subdirectory.is_some()
        {
            return Err(invalid());
        }
        let (metadata, extra) = rule.checked_metadata(path, cancel)?;
        if let Some(expected) = subdirectory {
            let target =
                destination_parts(&rule, path, &metadata, &extra).map_err(io::Error::other)?;
            if target.parent() != Some(expected) || target.file_name() != path.file_name() {
                return Err(invalid());
            }
        }
        Ok(())
    }

    pub(crate) fn check_edit(
        &self,
        config: &Path,
        path: &Path,
        destination: &Path,
        expected: &Edit,
        completed_effect: bool,
        cancel: &AtomicBool,
    ) -> io::Result<()> {
        let rule = self.authorized_rule(config, path, destination)?;
        if self.automatic
            || self.moving
            || rule.edit(path).map_err(io::Error::other)?.as_ref() != Some(expected)
        {
            return Err(invalid());
        }
        if !completed_effect {
            rule.checked_metadata(path, cancel)?;
        }
        Ok(())
    }

    fn authorized_rule(&self, config: &Path, path: &Path, destination: &Path) -> io::Result<Rule> {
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
            || rule.execution_root() != Some(destination)
            || !rule.sources.iter().any(|dir| dir == parent)
            || rule.excluded.iter().any(|p| path.starts_with(p))
            || row["conflict"] != "skip"
        {
            return Err(invalid());
        }
        Ok(rule)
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
