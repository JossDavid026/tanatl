//! A bounded, serial transfer queue. All filesystem work runs on its worker;
//! request handlers only update state and signal cancellation/conflict decisions.
mod edits;
pub(crate) mod journal;
pub(crate) mod layout;
use crate::files::operations::{self, PublishChoice};
use journal::{Event, Identity, Ledger, Phase, Selection};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Condvar, Mutex,
    },
    thread,
    time::{Duration, Instant, UNIX_EPOCH},
};

const MAX_WAITING: usize = 32;
const MAX_HISTORY: usize = 64;
const MAX_SOURCES: usize = 1000;

pub(crate) struct TransferManager {
    worker: Option<thread::JoinHandle<()>>,
    shared: Arc<Shared>,
}
struct Shared {
    lease: Option<fs::File>,
    unavailable: bool,
    busy_io: Arc<AtomicBool>,
    recovery_errors: Vec<String>,
    journal: Option<PathBuf>,
    history: Arc<crate::history::History>,
    queue: Mutex<Queue>,
    changed: Condvar,
    stopped: AtomicBool,
    next_id: AtomicU64,
}
struct Queue {
    jobs: VecDeque<Arc<Job>>,
}
struct Job {
    journal: Option<PathBuf>,
    suspended: AtomicBool,
    save_on_stop: AtomicBool,
    history: Arc<crate::history::History>,
    data: Mutex<JobData>,
    changed: Condvar,
    cancelled: AtomicBool,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct JobData {
    #[serde(skip)]
    mount_identity: String,
    rule_name: Option<String>,
    rate_kib: u64,
    #[serde(skip)]
    ledger: Option<Ledger>,
    #[serde(skip)]
    recovering: bool,
    #[serde(skip)]
    journal_status: Phase,
    id: String,
    state: &'static str,
    phase: &'static str,
    can_cancel: bool,
    can_retry: bool,
    action: &'static str,
    sources: Vec<PathBuf>,
    destination: PathBuf,
    #[serde(skip)]
    network_mount: Option<PathBuf>,
    source: Option<PathBuf>,
    current_path: Option<PathBuf>,
    bytes_total: u64,
    bytes_done: u64,
    files_total: u64,
    files_done: u64,
    speed_bytes_per_second: f64,
    eta_seconds: Option<u64>,
    error: Option<String>,
    conflict: Option<Value>,
    results: Vec<Value>,
    #[serde(skip)]
    completed: BTreeSet<PathBuf>,
    #[serde(skip)]
    sizes: BTreeMap<PathBuf, (u64, u64)>,
    #[serde(skip)]
    decision: Option<Choice>,
    #[serde(skip)]
    apply_all: Option<Choice>,
    #[serde(skip)]
    conflict_number: u64,
}
#[derive(Clone, Copy)]
enum Choice {
    Replace,
    Skip,
    KeepBoth,
}
impl TransferManager {
    #[cfg(test)]
    pub(crate) fn new() -> Self {
        Self::with_history(Arc::new(crate::history::History::default()))
    }
    #[cfg(test)]
    pub(crate) fn with_history(history: Arc<crate::history::History>) -> Self {
        Self::open(history, None).expect("Cola temporal")
    }

    pub(crate) fn open(
        history: Arc<crate::history::History>,
        journal: Option<PathBuf>,
    ) -> Result<Self, String> {
        let mut jobs = VecDeque::new();
        let mut next = 1;
        let mut recovery_errors = Vec::new();
        let mut lease = None;
        let mut unavailable = false;
        if let Some(dir) = &journal {
            fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            if let Some(parent) = dir.parent() {
                fs::File::open(parent)
                    .and_then(|p| p.sync_all())
                    .map_err(|e| e.to_string())?;
            }
            let fd = crate::search::open_directory(dir).map_err(|e| e.to_string())?;
            match rustix::fs::flock(&fd, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
                Ok(()) => lease = Some(fd),
                Err(rustix::io::Errno::WOULDBLOCK) => {
                    unavailable = true;
                    recovery_errors
                        .push("Otra instancia tiene abierto el diario de transferencias".into());
                }
                Err(e) => {
                    return Err(format!(
                        "No se pudo bloquear el diario de transferencias: {e}"
                    ))
                }
            }
        }
        if let Some(dir) = journal.as_ref().filter(|_| !unavailable) {
            for entry in fs::read_dir(dir).map_err(|e| e.to_string())? {
                let path = entry.map_err(|e| e.to_string())?.path();
                let Some(id) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                if let Some(partial) = id
                    .strip_prefix("transfer-")
                    .and_then(|n| n.strip_suffix("-partial"))
                    .and_then(|n| n.parse::<u64>().ok())
                {
                    next = next.max(partial.saturating_add(1));
                    continue;
                }
                let Some(number) = id
                    .strip_prefix("transfer-")
                    .and_then(|s| s.parse::<u64>().ok())
                else {
                    continue;
                };
                if path.extension() != Some("json".as_ref()) {
                    continue;
                }
                let restore = || -> Result<Arc<Job>, String> {
                    let record = journal::load(dir, id).map_err(|e| e.to_string())?;
                    let sources = record["sources"]
                        .as_array()
                        .ok_or("Registro de transferencia inválido")?
                        .iter()
                        .map(absolute_path)
                        .collect::<Result<Vec<_>, _>>()?;
                    if sources.is_empty() {
                        return Err("Registro vacío".into());
                    }
                    if !matches!(record["action"].as_str(), Some("copy" | "move"))
                        || sources.len() > MAX_SOURCES
                        || sources.iter().collect::<BTreeSet<_>>().len() != sources.len()
                    {
                        return Err("Operación o selección inválida en el diario".into());
                    }
                    let destination = absolute_path(&record["destination"])?;
                    let network = record
                        .get("networkMount")
                        .filter(|v| !v.is_null())
                        .map(absolute_path)
                        .transpose()?;
                    let job = Self::make_job(
                        history.clone(),
                        journal.clone(),
                        id.to_string(),
                        sources,
                        destination,
                        network,
                        record["action"] == "move",
                        record["mountIdentity"].as_str().unwrap_or("").to_string(),
                    );
                    {
                        let mut data = job.data.lock().unwrap();
                        data.recovering = true;
                        data.rate_kib = record["rateKib"].as_u64().unwrap_or(0).min(1048576);
                        data.ledger = match record.get("version") {
                            Some(v) if v == 2 || v == 3 || v == 4 => {
                                let ledger: Option<Ledger> =
                                    serde_json::from_value(record["ledger"].clone())
                                        .map_err(|e| format!("Diario inválido: {e}"))?;
                                let valid = match (&ledger, v.as_u64()) {
                                    (Some(l), Some(4)) => {
                                        l.rule.is_some()
                                            && record["action"] == "copy"
                                            && !l.edits.is_empty()
                                            && l.items.keys().eq(l.edits.keys())
                                            && l.items
                                                .values()
                                                .all(|item| item.subdirectory.is_none())
                                    }
                                    (Some(l), Some(3)) => {
                                        l.edits.is_empty()
                                            && !l.folders.is_empty()
                                            && l.rule.is_some()
                                            && record["action"] == "move"
                                            && l.items
                                                .values()
                                                .all(|item| item.subdirectory.is_some())
                                    }
                                    (Some(l), Some(2)) => {
                                        l.edits.is_empty()
                                            && l.folders.is_empty()
                                            && l.items
                                                .values()
                                                .all(|item| item.subdirectory.is_none())
                                    }
                                    (None, Some(2)) => true,
                                    _ => false,
                                };
                                if !valid {
                                    return Err("La versión del diario no corresponde a las operaciones registradas".into());
                                }
                                ledger
                            }
                            None | Some(Value::Number(_))
                                if record["version"].is_null() || record["version"] == 1 =>
                            {
                                None
                            }
                            _ => return Err("Versión de diario desconocida".into()),
                        };
                        data.rule_name = data
                            .ledger
                            .as_ref()
                            .and_then(|l| l.rule.as_ref())
                            .map(|r| r.name.clone());
                        let finished = record["finished"] == true
                            && data.ledger.as_ref().is_some_and(|l| {
                                data.sources.iter().all(|p| l.items.contains_key(p))
                            })
                            && data.ledger.as_ref().is_some_and(|l| {
                                l.items.values().all(|v| v.phase == Phase::Completed)
                            });
                        let review =
                            data.ledger.as_ref().is_none_or(|l| {
                                data.sources.iter().any(|p| !l.items.contains_key(p))
                            }) || record["status"] == "needsIntervention";
                        data.state = if finished {
                            "completed"
                        } else if review {
                            "review"
                        } else {
                            "saved"
                        };
                        data.phase = data.state;
                        data.can_cancel = false;
                        data.can_retry = !finished && !review;
                        data.journal_status = if review {
                            Phase::NeedsIntervention
                        } else {
                            Phase::Interrupted
                        };
                        if review {
                            data.error = Some(record["error"].as_str().unwrap_or("La identidad o la fase no permiten reanudar. Revisa el origen, el destino y los temporales antes de iniciar una operación nueva.").into());
                        }
                        if finished && (record["version"] == 3 || record["version"] == 4) {
                            data.results = data
                                .ledger
                                .as_ref()
                                .unwrap()
                                .items
                                .values()
                                .filter_map(|item| item.outcome.clone())
                                .collect();
                            data.completed = data.sources.iter().cloned().collect();
                            data.files_done = data.results.len() as u64;
                            data.files_total = data.files_done;
                            if let Err(error) = job.history(&data, "completed") {
                                data.error = Some(error);
                            }
                        }
                    }
                    Ok(job)
                };
                match restore() {
                    Ok(job) => jobs.push_back(job),
                    Err(error) => recovery_errors.push(format!("{id}: {error}")),
                }
                next = next.max(number.saturating_add(1));
            }
        }
        let shared = Arc::new(Shared {
            lease,
            unavailable,
            busy_io: Default::default(),
            recovery_errors,
            history,
            journal,
            queue: Mutex::new(Queue { jobs }),
            changed: Condvar::new(),
            stopped: AtomicBool::new(false),
            next_id: AtomicU64::new(next),
        });
        let worker = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name("fluent-transfers".into())
            .spawn(move || worker_loop(worker))
            .expect("No se pudo iniciar la cola de transferencias");
        Ok(Self {
            shared,
            worker: Some(worker),
        })
    }
    pub(crate) fn call(&self, method: &str, args: &[Value]) -> Option<Result<Value, String>> {
        Some(match method {
            "transferStart" => self.start(args.first().unwrap_or(&Value::Null)),
            "transferList" => {
                let queue = self.shared.queue.lock().unwrap();
                Ok(
                    json!({"ok":1,"recoveryErrors":self.shared.recovery_errors,"jobs":queue.jobs.iter().map(|job| {let mut v=serde_json::to_value(&*job.data.lock().unwrap()).unwrap();v["paused"]=json!(job.suspended.load(Ordering::Acquire));v}).collect::<Vec<_>>()}),
                )
            }
            "transferCancel" | "transferSave" | "transferPause" | "transferResume"
            | "transferRetry" | "transferResolve" => self.update(method, args),
            _ => return None,
        })
    }
    pub(crate) fn activity(&self) -> Arc<AtomicBool> {
        self.shared.busy_io.clone()
    }

    pub(crate) fn available(&self) -> bool {
        !self.shared.unavailable
    }
    pub(crate) fn rule_state(&self, id: u64) -> Option<bool> {
        self.shared
            .queue
            .lock()
            .unwrap()
            .jobs
            .iter()
            .find_map(|job| {
                let data = job.data.lock().unwrap();
                let pending = !terminal(data.state);
                ((pending || matches!(data.state, "review" | "saved" | "failed"))
                    && data
                        .ledger
                        .as_ref()
                        .and_then(|l| l.rule.as_ref())
                        .is_some_and(|r| r.id == id))
                .then_some(pending)
            })
    }
    pub(crate) fn uses_path(&self, path: &Path) -> bool {
        self.shared.queue.lock().unwrap().jobs.iter().any(|job| {
            let data = job.data.lock().unwrap();
            !terminal(data.state)
                && (data.destination.starts_with(path)
                    || data.sources.iter().any(|source| source.starts_with(path)))
        })
    }
    pub(crate) fn retry_network_destination(&self, id: &str) -> Option<(PathBuf, PathBuf)> {
        let queue = self.shared.queue.lock().unwrap();
        queue.jobs.iter().find_map(|job| {
            let data = job.data.lock().unwrap();
            if data.id != id {
                return None;
            }
            Some((data.network_mount.clone()?, data.destination.clone()))
        })
    }

    fn start(&self, options: &Value) -> Result<Value, String> {
        self.start_selected(options, None)
    }
    pub(crate) fn start_selected(
        &self,
        options: &Value,
        plan: Option<Ledger>,
    ) -> Result<Value, String> {
        if self.shared.unavailable {
            return Err("Otra instancia tiene abierto el diario de transferencias".into());
        }
        let requested = options["sources"]
            .as_array()
            .filter(|s| !s.is_empty() && s.len() <= MAX_SOURCES)
            .ok_or("Selecciona entre 1 y 1000 archivos o carpetas")?;
        let moving = match options["action"].as_str() {
            Some("copy") => false,
            Some("move") => true,
            _ => return Err("La operación debe ser copiar o mover".into()),
        };
        let network_mount = options.get("networkMount").map(absolute_path).transpose()?;
        let destination = absolute_path(&options["destination"])?;
        let destination = fs::canonicalize(destination)
            .map_err(|e| format!("No se pudo abrir la carpeta de destino: {e}"))?;
        if !destination.is_dir() {
            return Err("El destino debe ser una carpeta".into());
        }
        let mut sources = Vec::new();
        for requested in requested {
            let source = absolute_path(requested)?;
            let name = source
                .file_name()
                .ok_or("No se puede transferir la raíz del sistema")?;
            let parent = fs::canonicalize(source.parent().ok_or("Origen sin carpeta padre")?)
                .map_err(|e| format!("No se pudo abrir el origen: {e}"))?;
            let source = parent.join(name);
            let metadata = fs::symlink_metadata(&source)
                .map_err(|e| format!("No se pudo leer el origen: {e}"))?;
            if metadata.is_dir() && destination.starts_with(&source) {
                return Err("No se puede transferir una carpeta dentro de ella misma".into());
            }
            if sources
                .iter()
                .any(|other: &PathBuf| source.starts_with(other) || other.starts_with(&source))
            {
                return Err("La selección contiene rutas repetidas o carpetas superpuestas".into());
            }
            sources.push(source);
        }
        let mut queue = self.shared.queue.lock().unwrap();
        if queue
            .jobs
            .iter()
            .filter(|job| !terminal(job.data.lock().unwrap().state))
            .count()
            >= MAX_WAITING
        {
            return Err("La cola está llena; espera a que termine una transferencia".into());
        }
        while queue.jobs.len() >= MAX_HISTORY {
            let position = queue
                .jobs
                .iter()
                .position(|job| matches!(job.data.lock().unwrap().state, "completed" | "cancelled"))
                .ok_or("El historial está lleno")?;
            if let Some(job) = queue.jobs.get(position) {
                let data = job.data.lock().unwrap();
                job.forget(&data)?;
            }
            queue.jobs.remove(position);
        }
        let id = format!(
            "transfer-{}",
            self.shared.next_id.fetch_add(1, Ordering::Relaxed)
        );
        let mount_identity = destination_mount(&destination)?;
        let job = Self::make_job(
            self.shared.history.clone(),
            self.shared.journal.clone(),
            id.clone(),
            sources,
            destination,
            network_mount,
            moving,
            mount_identity,
        );
        {
            let mut data = job.data.lock().unwrap();
            if let Some(config) = self.shared.journal.as_ref().and_then(|p| p.parent()) {
                data.rate_kib = crate::connections::rate(
                    config,
                    data.sources
                        .iter()
                        .cloned()
                        .chain(std::iter::once(data.destination.clone())),
                )?;
            }
            data.ledger = match plan {
                Some(plan) => {
                    if plan.items.len() != data.sources.len()
                        || !data.sources.iter().all(|p| plan.items.contains_key(p))
                        || Some(data.destination.as_path())
                            != options["destination"].as_str().map(Path::new)
                    {
                        return Err("La selección simulada cambió".into());
                    }
                    data.rule_name = plan.rule.as_ref().map(|r| r.name.clone());
                    Some(plan)
                }
                None => Ledger::prepare(&data.sources, &data.destination).ok(),
            };
            job.persist(&data)?;
            #[cfg(test)]
            inject_crash(Phase::Prepared);
        }
        queue.jobs.push_back(job);
        self.shared.changed.notify_one();
        Ok(json!({"ok":1,"id":id}))
    }
    #[allow(clippy::too_many_arguments)]
    fn make_job(
        history: Arc<crate::history::History>,
        journal: Option<PathBuf>,
        id: String,
        sources: Vec<PathBuf>,
        destination: PathBuf,
        network_mount: Option<PathBuf>,
        moving: bool,
        mount_identity: String,
    ) -> Arc<Job> {
        Arc::new(Job {
            history,
            journal,
            suspended: AtomicBool::new(false),
            save_on_stop: AtomicBool::new(false),
            data: Mutex::new(JobData {
                id,
                mount_identity,
                rule_name: None,
                rate_kib: 0,
                ledger: None,
                recovering: false,
                journal_status: Phase::Prepared,
                state: "queued",
                phase: "queued",
                can_cancel: true,
                can_retry: false,
                action: if moving { "move" } else { "copy" },
                sources,
                network_mount,
                destination,
                source: None,
                current_path: None,
                bytes_total: 0,
                bytes_done: 0,
                files_total: 0,
                files_done: 0,
                speed_bytes_per_second: 0.0,
                eta_seconds: None,
                error: None,
                conflict: None,
                results: Vec::new(),
                completed: BTreeSet::new(),
                sizes: BTreeMap::new(),
                decision: None,
                apply_all: None,
                conflict_number: 0,
            }),
            changed: Condvar::new(),
            cancelled: AtomicBool::new(false),
        })
    }
    fn update(&self, method: &str, args: &[Value]) -> Result<Value, String> {
        let options = args.first().unwrap_or(&Value::Null);
        let id = options
            .as_str()
            .or_else(|| options["id"].as_str())
            .ok_or("Falta el identificador de transferencia")?;
        let queue = self.shared.queue.lock().unwrap();
        let job = queue
            .jobs
            .iter()
            .find(|job| job.data.lock().unwrap().id == id)
            .ok_or("La transferencia ya no está en el historial")?;
        let mut data = job.data.lock().unwrap();
        match method {
            "transferPause" => {
                if !data.can_cancel || !matches!(data.state, "queued" | "running" | "planning") {
                    return Err("Esta fase no se puede pausar".into());
                }
                job.suspended.store(true, Ordering::Release);
            }
            "transferResume" => {
                job.suspended.store(false, Ordering::Release);
                job.changed.notify_all();
                self.shared.changed.notify_one();
            }
            "transferCancel" | "transferSave" => {
                if method == "transferCancel" && terminal(data.state) {
                    job.forget(&data)?;
                    data.state = "cancelled";
                    data.phase = "cancelled";
                }
                if !terminal(data.state) {
                    if !data.can_cancel {
                        return Err("La transferencia ya está confirmando el resultado; espera a que termine".into());
                    }
                    let save = method == "transferSave";
                    job.save_on_stop.store(save, Ordering::Release);
                    if !save && data.state == "queued" {
                        job.forget(&data)?
                    }
                    job.cancelled.store(true, Ordering::Release);
                    if data.state == "queued" {
                        job.history(&data, if save { "saved" } else { "cancelled" })?;
                        data.state = if save { "saved" } else { "cancelled" };
                        data.phase = data.state;
                        data.can_cancel = false;
                        data.can_retry = true;
                    }
                    job.changed.notify_all();
                }
            }
            "transferRetry" => {
                if !data.can_retry || !matches!(data.state, "failed" | "cancelled" | "saved") {
                    return Err(
                        "Solo se pueden reintentar transferencias fallidas o canceladas".into(),
                    );
                }
                if queue
                    .jobs
                    .iter()
                    .filter(|other| {
                        !Arc::ptr_eq(other, job) && !terminal(other.data.lock().unwrap().state)
                    })
                    .count()
                    >= MAX_WAITING
                {
                    return Err("La cola está llena".into());
                }
                if data.completed.len() == data.sources.len() {
                    return Err("Todos los archivos ya tienen un resultado publicado; revisa las ubicaciones y el aviso antes de continuar".into());
                }
                if destination_mount(&data.destination)? != data.mount_identity {
                    return Err("Vuelve a montar el destino original antes de reanudar".into());
                }
                data.recovering = true;
                job.persist(&data)?;
                job.suspended.store(false, Ordering::Release);
                job.save_on_stop.store(false, Ordering::Release);
                job.cancelled.store(false, Ordering::Release);
                data.state = "queued";
                data.phase = "queued";
                data.can_cancel = true;
                data.can_retry = false;
                data.error = None;
                data.conflict = None;
                data.decision = None;
                data.apply_all = None;
                data.bytes_done = data
                    .completed
                    .iter()
                    .filter_map(|path| data.sizes.get(path))
                    .map(|size| size.0)
                    .sum();
                data.files_done = data
                    .completed
                    .iter()
                    .filter_map(|path| data.sizes.get(path))
                    .map(|size| size.1)
                    .sum();
                data.speed_bytes_per_second = 0.0;
                data.eta_seconds = None;
                self.shared.changed.notify_one();
            }
            _ => {
                let resolution = if options.is_object() {
                    options
                } else {
                    args.get(1).unwrap_or(&Value::Null)
                };
                if data.decision.is_some() {
                    return Err("La decisión de este conflicto ya se recibió".into());
                }
                if data.state != "conflict"
                    || data.conflict.as_ref().and_then(|c| c["id"].as_str())
                        != resolution["conflictId"].as_str()
                {
                    return Err(
                        "El conflicto cambió; revisa la información actual antes de continuar"
                            .into(),
                    );
                }
                let choice = match resolution["choice"].as_str() {
                    Some("replace") => Choice::Replace,
                    Some("skip") => Choice::Skip,
                    Some("keep_both") => Choice::KeepBoth,
                    _ => return Err("Elige reemplazar, omitir o conservar ambos".into()),
                };
                if matches!(choice, Choice::Replace)
                    && data
                        .conflict
                        .as_ref()
                        .is_some_and(|conflict| conflict["sameEntry"] == true)
                {
                    return Err("No se puede reemplazar el archivo de origen; elige conservar ambos u omitir".into());
                }
                data.decision = Some(choice);
                if resolution["applyToAll"].as_bool() == Some(true) {
                    data.apply_all = Some(choice);
                }
                job.changed.notify_all();
            }
        }
        Ok(json!({"ok":1,"id":id}))
    }
}
impl Job {
    fn config(&self) -> io::Result<&Path> {
        self.journal
            .as_ref()
            .and_then(|p| p.parent())
            .ok_or_else(|| io::Error::other("Falta el directorio del diario"))
    }
    fn history(&self, data: &JobData, state: &str) -> Result<(), String> {
        if let Some(run) = data.ledger.as_ref().and_then(|l| l.rule.as_ref()) {
            let results: Vec<_> = data
                .ledger
                .as_ref()
                .unwrap()
                .items
                .values()
                .filter_map(|i| i.outcome.clone())
                .collect();
            run.record(
                self.config().map_err(|e| e.to_string())?,
                state,
                &data.id,
                &results,
                data.error.as_deref(),
            )?;
        }
        Ok(())
    }
    fn forget(&self, data: &JobData) -> Result<(), String> {
        let Some(dir) = &self.journal else {
            return Ok(());
        };
        if data.ledger.is_some()
            && !matches!(data.state, "review")
            && data.journal_status != Phase::NeedsIntervention
            && data.ledger.as_ref().is_some_and(|l| {
                journal::folder(&data.destination)
                    .and_then(|d| Identity::fd(&d))
                    .is_ok_and(|id| l.destination.directory_matches(&id))
            })
        {
            crate::partial_copy::Checkpoint { dir, id: &data.id }
                .discard(&data.destination)
                .map_err(|e| e.to_string())?;
        }
        match fs::remove_file(dir.join(format!("{}.json", data.id))) {
            Ok(()) => fs::File::open(dir)
                .and_then(|d| d.sync_all())
                .map_err(|e| e.to_string()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }
    fn persist(&self, data: &JobData) -> Result<(), String> {
        let Some(dir) = &self.journal else {
            return Ok(());
        };
        let pending: Vec<_> = data
            .sources
            .iter()
            .filter(|p| !data.completed.contains(*p))
            .collect();
        let finished = pending.is_empty();
        let sources = if finished {
            json!(data.sources)
        } else {
            json!(pending)
        };
        let version = match data.ledger.as_ref() {
            Some(l) if !l.edits.is_empty() => 4,
            Some(l) if !l.folders.is_empty() => 3,
            _ => 2,
        };
        crate::storage::save(dir,&data.id,&json!({"version":version,"sources":sources,"finished":finished,"ledger":data.ledger,
            "status":data.journal_status,"rateKib":data.rate_kib,"error":data.error,"action":data.action,"destination":data.destination,"networkMount":data.network_mount,"mountIdentity":data.mount_identity})).map(|_|())
    }
}

fn review(job: &Job, message: impl ToString) -> String {
    let mut data = job.data.lock().unwrap();
    data.journal_status = Phase::NeedsIntervention;
    let message = format!("Requiere intervención · {}", message.to_string());
    data.error = Some(message.clone());
    if let Err(error) = job.persist(&data) {
        return format!("{message}. Diario: {error}");
    }
    message
}

fn checked_root(ledger: &Ledger, destination: &Path) -> io::Result<fs::File> {
    let root = journal::folder(destination)?;
    if !ledger.destination.directory_matches(&Identity::fd(&root)?) {
        return Err(io::Error::other(
            "Cambió el directorio de destino o su montaje",
        ));
    }
    Ok(root)
}

fn prepare_subdirectory(job: &Job, source: &Path, root_path: &Path) -> Result<PathBuf, String> {
    pause_point(job).map_err(|e| e.to_string())?;
    let mut data = job.data.lock().unwrap();
    let Some(ledger) = data.ledger.as_ref() else {
        return Ok(root_path.to_path_buf());
    };
    let item = &ledger.items[source];
    let Some(relative) = item.subdirectory.clone() else {
        return Ok(root_path.to_path_buf());
    };
    let root = checked_root(ledger, root_path);
    let folders = relative
        .ancestors()
        .filter_map(|path| {
            ledger
                .folders
                .get(path)
                .map(|state| (path.to_owned(), state.clone()))
        })
        .collect();
    let result = (|| -> io::Result<PathBuf> {
        let root = root?;
        let mut persist = |prefix: &Path, state| {
            check_cancel(job)?;
            data.ledger
                .as_mut()
                .unwrap()
                .folders
                .insert(prefix.to_path_buf(), state);
            job.persist(&data).map_err(io::Error::other)
        };
        layout::walk(root, &relative, &folders, Some(&mut persist))?
            .ok_or_else(|| io::Error::other("Falta la subcarpeta preparada"))?;
        Ok(root_path.join(relative))
    })();
    drop(data);
    result.map_err(|err| {
        if job.cancelled.load(Ordering::Acquire) {
            err.to_string()
        } else {
            review(job, err)
        }
    })
}

fn inject_crash_at(point: &str) {
    #[cfg(test)]
    if std::env::var("TANATL_TEST_CRASH_AT").as_deref() == Ok(point) {
        std::process::exit(83);
    }
    let _ = point;
}

fn reconcile(job: &Job) -> Result<(), String> {
    let (ledger, sources, destination, moving, recovering, done) = {
        let d = job.data.lock().unwrap();
        (
            d.ledger.clone(),
            d.sources.clone(),
            d.destination.clone(),
            d.action == "move",
            d.recovering,
            d.completed.clone(),
        )
    };
    if ledger.is_none() && !recovering {
        return Ok(());
    }
    let ledger = ledger.ok_or_else(|| review(job, "Diario anterior sin identidades"))?;
    struct Recovery {
        source: PathBuf,
        target: PathBuf,
        stage: PathBuf,
        publish: bool,
    }
    let check = || -> io::Result<Vec<Recovery>> {
        let root = checked_root(&ledger, &destination)?;
        let current = Identity::fd(&root)?;
        if ledger.boot != journal::boot()? {
            return Err(io::Error::other(
                "Cambió la identidad del destino, del montaje o del arranque",
            ));
        }
        let mut published = Vec::new();
        for path in sources.iter().filter(|p| !done.contains(*p)) {
            check_cancel(job)?;
            let item = ledger
                .items
                .get(path)
                .ok_or_else(|| io::Error::other("Falta la selección original"))?;
            if let Some(run) = &ledger.rule {
                run.check(
                    job.config()?,
                    path,
                    &destination,
                    moving,
                    item.subdirectory.as_deref(),
                    &job.cancelled,
                )?;
            }
            let relative = item.subdirectory.as_deref().unwrap_or(Path::new(""));
            let parent = layout::walk(root.try_clone()?, relative, &ledger.folders, None)?;
            let entry_directory = destination.join(relative);
            if recovering
                && (!current.recoverable()
                    || !item.selection.entry.regular_local()
                    || !item.selection.entry.recoverable()
                    || !item.selection.parent.recoverable())
            {
                return Err(io::Error::other(
                    "El tipo de entrada o volumen requiere una selección nueva",
                ));
            }
            if recovering {
                if let Some(name) = &item.retention {
                    return Err(io::Error::other(format!(
                        "Revisa el origen retenido en {} y el destino {}",
                        path.parent().unwrap().join(name).join("source").display(),
                        entry_directory.display()
                    )));
                }
            }
            let selected = Selection::read(path).map_err(|e| {
                io::Error::other(format!("No se pudo verificar {} · {e}", path.display()))
            })?;
            if !item.selection.agrees(&selected) {
                return Err(io::Error::other(format!(
                    "Cambió el origen o su directorio · {}",
                    path.display()
                )));
            }
            if recovering {
                match item.phase {
                    Phase::Prepared | Phase::Conflict | Phase::Running
                        if item.proof.is_none()
                            && item.retention.is_none()
                            && item.digest.is_none()
                            && !item.linking => {}
                    Phase::TemporaryCreated
                        if item.stage.as_ref().is_some_and(|name| {
                            name.file_name().is_some_and(|leaf| Path::new(leaf) == name)
                                && parent.as_ref().is_some_and(|parent| {
                                    Identity::at(parent, name.as_os_str())
                                        .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
                                })
                        }) => {}
                    Phase::ContentVerified | Phase::DestinationPublished
                        if !moving
                            && parent.as_ref().is_some_and(|parent| {
                                item.recognizes(parent, || check_cancel(job))
                                    .unwrap_or(false)
                            }) =>
                    {
                        let target = entry_directory.join(item.target.as_ref().unwrap());
                        parent.unwrap().sync_all()?;
                        published.push(Recovery {
                            source: path.clone(),
                            target,
                            stage: entry_directory.join(item.stage.as_ref().unwrap()),
                            publish: false,
                        });
                    }
                    Phase::ContentVerified
                        if !moving
                            && !item.linking
                            && item.proof.is_some()
                            && item.target.as_deref().is_some_and(|n| {
                                Some(n.as_os_str()) == path.file_name()
                                    && parent.as_ref().is_some_and(|parent| {
                                        Identity::at(parent, n.as_os_str())
                                            .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
                                    })
                            }) =>
                    {
                        published.push(Recovery {
                            source: path.clone(),
                            target: entry_directory.join(path.file_name().unwrap()),
                            stage: entry_directory.join(
                                item.stage
                                    .as_ref()
                                    .ok_or_else(|| io::Error::other("Falta el temporal"))?,
                            ),
                            publish: true,
                        });
                    }
                    _ => {
                        return Err(io::Error::other(format!(
                            "Resultado o temporal pendiente de revisión · {} · {}",
                            path.display(),
                            item.stage
                                .as_ref()
                                .map(|p| entry_directory.join(p).display().to_string())
                                .unwrap_or_else(|| entry_directory.display().to_string())
                        )))
                    }
                }
            }
        }
        Ok(published)
    };
    let published = check().map_err(|e| {
        if job.cancelled.load(Ordering::Acquire) {
            e.to_string()
        } else {
            review(job, e)
        }
    })?;
    for Recovery {
        source,
        target,
        stage,
        publish,
    } in published
    {
        if publish {
            let item = &ledger.items[&source];
            let resume = || -> io::Result<()> {
                use std::os::fd::AsRawFd;
                let parent = journal::folder(&destination)?;
                if !ledger
                    .destination
                    .directory_matches(&Identity::fd(&parent)?)
                {
                    return Err(io::Error::other("Cambió el destino"));
                }
                let payload = item.unpublished(&parent, || pause_point(job))?;
                let sparent = journal::folder(source.parent().unwrap())?;
                let name = source.file_name().unwrap();
                let mut file = fs::File::from(rustix::fs::openat(
                    &sparent,
                    name,
                    rustix::fs::OFlags::RDONLY
                        | rustix::fs::OFlags::NOFOLLOW
                        | rustix::fs::OFlags::NONBLOCK,
                    rustix::fs::Mode::empty(),
                )?);
                if !item.selection.entry.matches_stat(&file.metadata()?)
                    || Some(journal::digest(&mut file, || pause_point(job))?) != item.digest
                    || !item.selection.agrees(&Selection::read(&source)?)
                {
                    return Err(io::Error::other(
                        "El origen ya no coincide con la copia verificada",
                    ));
                }
                if let Some(run) = &ledger.rule {
                    run.check(
                        job.config()?,
                        &source,
                        &destination,
                        false,
                        None,
                        &job.cancelled,
                    )?;
                }
                {
                    let mut d = job.data.lock().unwrap();
                    check_cancel(job)?;
                    d.can_cancel = false;
                    d.ledger
                        .as_mut()
                        .unwrap()
                        .items
                        .get_mut(&source)
                        .unwrap()
                        .linking = true;
                    job.persist(&d).map_err(io::Error::other)?;
                    #[cfg(test)]
                    if std::env::var("TANATL_TEST_CRASH_AT").as_deref() == Ok("RecoveryIntent") {
                        std::process::exit(83);
                    }
                }
                if !ledger
                    .destination
                    .directory_matches(&Identity::fd(&journal::folder(&destination)?)?)
                    || !item.selection.agrees(&Selection::read(&source)?)
                {
                    return Err(io::Error::other(
                        "Cambió la selección durante la verificación",
                    ));
                }
                // AT_SYMLINK_FOLLOW on our own /proc descriptor publishes that
                // exact inode without overwriting a name or requiring privileges.
                rustix::fs::linkat(
                    rustix::fs::CWD,
                    format!("/proc/self/fd/{}", payload.as_raw_fd()),
                    &parent,
                    name,
                    rustix::fs::AtFlags::SYMLINK_FOLLOW,
                )?;
                parent.sync_all()?;
                record_event(job, &source, Event::Published(&target))?;
                let mut expected = item.clone();
                expected.linking = true;
                if !expected.recognizes(&parent, || check_cancel(job))? {
                    return Err(io::Error::other(
                        "Revisa el destino y los testigos publicados",
                    ));
                }
                Ok(())
            };
            if let Err(e) = resume() {
                if job.cancelled.load(Ordering::Acquire) {
                    return Err(e.to_string());
                }
                return Err(review(job, e));
            }
        }
        mark_done(
            job,
            &source,
            json!({"ok":1,"source":source,"target":target,"action":"copied","sourceRetained":true,"recovered":true,"undoUnavailable":true,"metadataWarnings":[format!("La carpeta de recuperación conserva un enlace testigo: {}", stage.display())]}),
        )?;
        job.data.lock().unwrap().can_cancel = true;
    }
    Ok(())
}

fn record_event(job: &Job, source: &Path, event: Event<'_>) -> io::Result<()> {
    let mut d = job.data.lock().unwrap();
    let destination = d.destination.clone();
    let ledger = d
        .ledger
        .as_mut()
        .ok_or_else(|| io::Error::other("Diario sin identidad"))?;
    let item = ledger
        .items
        .get_mut(source)
        .ok_or_else(|| io::Error::other("Falta la identidad del origen"))?;
    if let Some(run) = &ledger.rule {
        if matches!(event, Event::Opened(..) | Event::Verified { .. }) {
            run.check(
                job.config()?,
                source,
                &destination,
                run.moving,
                item.subdirectory.as_deref(),
                &job.cancelled,
            )?;
        }
    }
    let check_destination = || -> io::Result<fs::File> {
        let root = journal::folder(&destination)?;
        if !ledger.destination.directory_matches(&Identity::fd(&root)?) {
            return Err(io::Error::other("Cambió el directorio de destino"));
        }
        let relative = item.subdirectory.as_deref().unwrap_or(Path::new(""));
        layout::walk(root, relative, &ledger.folders, None)?
            .ok_or_else(|| io::Error::other("Falta la subcarpeta prevista"))
    };
    if item.subdirectory.is_some()
        && matches!(
            event,
            Event::Linking | Event::Published(_) | Event::Retiring(_)
        )
    {
        check_destination()?;
    }
    let name = source
        .file_name()
        .ok_or_else(|| io::Error::other("Origen inválido"))?;
    let phase = match event {
        Event::Opened(src, dst) => {
            if !Identity::fd(&check_destination()?)?.directory_matches(&Identity::fd(dst)?)
                || !item.selection.agrees(&Selection::at(src, name)?)
            {
                return Err(io::Error::other(
                    "La entrada cambió antes de preparar la transferencia",
                ));
            }
            item.stage = None;
            item.stage_identity = None;
            item.target = None;
            item.digest = None;
            item.proof = None;
            item.retention = None;
            item.linking = false;
            Phase::Running
        }
        Event::Stage(stage, fd) => {
            item.stage = stage.file_name().map(PathBuf::from);
            item.stage_identity = Some(Identity::fd(fd)?);
            Phase::TemporaryCreated
        }
        Event::Verified {
            source: captured,
            payload,
            digest,
            new_name,
        } => {
            if !item.selection.entry.matches_stat(captured)
                || !item.selection.agrees(&Selection::read(source)?)
            {
                return Err(io::Error::other(
                    "El archivo o su destino cambió antes de publicar",
                ));
            }
            let dest = check_destination()?;
            item.target = new_name.then(|| PathBuf::from(name));
            item.digest = digest;
            if let Some(payload) = payload.filter(|_| {
                new_name
                    && digest.is_some()
                    && job.journal.is_some()
                    && ledger.destination.recoverable()
            }) {
                let stage = payload;
                let name = item
                    .stage
                    .as_deref()
                    .ok_or_else(|| io::Error::other("Falta el directorio de trabajo"))?;
                if !item.stage_identity.as_ref().is_some_and(|expected| {
                    Identity::at(&dest, name.as_os_str())
                        .is_ok_and(|actual| expected.directory_matches(&actual))
                }) {
                    return Err(io::Error::other(
                        "Cambió la carpeta temporal antes de publicar",
                    ));
                }
                if rustix::fs::linkat(
                    stage,
                    "payload",
                    stage,
                    ".tanatl-witness",
                    rustix::fs::AtFlags::empty(),
                )
                .is_ok()
                {
                    fs::File::from(rustix::fs::openat(
                        stage,
                        "payload",
                        rustix::fs::OFlags::RDONLY
                            | rustix::fs::OFlags::NOFOLLOW
                            | rustix::fs::OFlags::NONBLOCK,
                        rustix::fs::Mode::empty(),
                    )?)
                    .sync_all()?;
                    stage.sync_all()?;
                    dest.sync_all()?;
                    item.proof = Some(Identity::at(stage, "payload".as_ref())?);
                }
            }
            Phase::ContentVerified
        }
        Event::Linking => {
            item.linking = true;
            Phase::ContentVerified
        }
        Event::Published(target) => {
            #[cfg(test)]
            if std::env::var("TANATL_TEST_CRASH_AT").as_deref() == Ok("PublicationGap") {
                std::process::exit(83);
            }

            item.target = target.file_name().map(PathBuf::from);
            Phase::DestinationPublished
        }
        Event::Retiring(path) => {
            item.retention = path.file_name().map(PathBuf::from);
            Phase::DestinationPublished
        }
        Event::Removed => Phase::SourceRemoved,
    };
    item.transition(phase);
    d.journal_status = phase;
    job.persist(&d).map_err(io::Error::other)?;
    #[cfg(test)]
    inject_crash(phase);
    Ok(())
}
#[cfg(test)]
fn inject_crash(phase: Phase) {
    if std::env::var("TANATL_TEST_CRASH_AT").ok().as_deref() == Some(&format!("{phase:?}")) {
        std::process::exit(83);
    }
}

fn destination_mount(path: &Path) -> Result<String, String> {
    let mountinfo = fs::read_to_string("/proc/self/mountinfo").map_err(|e| e.to_string())?;
    let mut best = None;
    for line in mountinfo.lines() {
        let Some((before, after)) = line.split_once(" - ") else {
            continue;
        };
        let fields: Vec<_> = before.split_whitespace().collect();
        if fields.len() < 5 {
            continue;
        }
        let mount = crate::unescape_mountinfo(fields[4]);
        if path.starts_with(&mount) && best.as_ref().is_none_or(|(len, _)| *len <= mount.len()) {
            let mut parts = after.split_whitespace();
            best = Some((
                mount.len(),
                format!(
                    "{} {} {} {}",
                    mount,
                    fields[3],
                    parts.next().unwrap_or(""),
                    parts.next().unwrap_or("")
                ),
            ));
        }
    }
    best.map(|(_, id)| id)
        .ok_or("Montaje de destino desconocido".into())
}
impl Drop for TransferManager {
    fn drop(&mut self) {
        self.shared.stopped.store(true, Ordering::Release);
        for job in &self.shared.queue.lock().unwrap().jobs {
            let _data = job.data.lock().unwrap();
            if !job.cancelled.load(Ordering::Acquire) {
                job.save_on_stop.store(true, Ordering::Release);
            }
            job.cancelled.store(true, Ordering::Release);
            job.changed.notify_all();
        }
        self.shared.changed.notify_all();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        if let Some(fd) = &self.shared.lease {
            // fork briefly duplicates CLOEXEC descriptors before exec. Release
            // explicitly once the only worker has stopped.
            let _ = rustix::fs::flock(fd, rustix::fs::FlockOperation::Unlock);
        }
    }
}
fn terminal(state: &str) -> bool {
    matches!(
        state,
        "completed" | "failed" | "cancelled" | "saved" | "review"
    )
}
fn absolute_path(value: &Value) -> Result<PathBuf, String> {
    let text = value.as_str().ok_or("La ruta debe ser texto")?;
    let path = PathBuf::from(text);
    if !path.is_absolute() || text.contains('\0') || (text.ends_with('/') && text != "/") {
        return Err("Usa rutas absolutas sin barra final".into());
    }
    Ok(path)
}
fn worker_loop(shared: Arc<Shared>) {
    loop {
        let job = {
            let mut queue = shared.queue.lock().unwrap();
            loop {
                if shared.stopped.load(Ordering::Acquire) {
                    return;
                }
                if let Some(job) = queue
                    .jobs
                    .iter()
                    .find(|job| {
                        !job.suspended.load(Ordering::Acquire)
                            && job.data.lock().unwrap().state == "queued"
                    })
                    .cloned()
                {
                    {
                        let mut data = job.data.lock().unwrap();
                        data.state = "planning";
                        data.phase = "planning";
                    }
                    break job;
                }
                queue = shared.changed.wait(queue).unwrap();
            }
        };
        shared.busy_io.store(true, Ordering::Release);
        let result = run_job(&job);
        shared.busy_io.store(false, Ordering::Release);
        if let Err(mut error) = result {
            let mut data = job.data.lock().unwrap();
            if let Some(stage) = data
                .source
                .as_ref()
                .and_then(|source| data.ledger.as_ref()?.items.get(source))
                .filter(|item| {
                    matches!(
                        item.phase,
                        Phase::TemporaryCreated
                            | Phase::ContentVerified
                            | Phase::DestinationPublished
                    )
                })
                .and_then(|item| {
                    let parent = data
                        .destination
                        .join(item.subdirectory.as_deref().unwrap_or(Path::new("")));
                    item.stage.as_ref().map(|name| parent.join(name))
                })
            {
                if !fs::symlink_metadata(&stage).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
                {
                    data.journal_status = Phase::NeedsIntervention;
                    error = format!("{error}. Revisa la carpeta temporal {}", stage.display());
                }
            }
            data.state = if data.journal_status == Phase::NeedsIntervention {
                "review"
            } else if job.save_on_stop.load(Ordering::Acquire) {
                "saved"
            } else if job.cancelled.load(Ordering::Acquire) {
                "cancelled"
            } else {
                "failed"
            };
            data.can_cancel = false;
            data.can_retry = data.state != "review" && data.completed.len() < data.sources.len();
            data.phase = data.state;
            data.error = Some(error);
            data.conflict = None;
            data.speed_bytes_per_second = 0.0;
            data.eta_seconds = None;
            if let Err(e) = job.history(&data, data.state) {
                data.error = Some(e);
            }
            if data.state != "cancelled" {
                if data.state != "review" {
                    data.journal_status = Phase::Interrupted;
                }
                if let Err(e) = job.persist(&data) {
                    data.state = "review";
                    data.can_retry = false;
                    data.error = Some(e);
                }
            }
            if data.state == "cancelled" {
                if let Err(e) = job.forget(&data) {
                    data.error = Some(e);
                }
            }
        }
    }
}
fn check_cancel(job: &Job) -> io::Result<()> {
    if job.cancelled.load(Ordering::Acquire) {
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Transferencia cancelada",
        ))
    } else {
        Ok(())
    }
}
fn pause_point(job: &Job) -> io::Result<()> {
    if job.suspended.load(Ordering::Acquire) {
        let mut data = job.data.lock().unwrap();
        while job.suspended.load(Ordering::Acquire) && !job.cancelled.load(Ordering::Acquire) {
            data = job.changed.wait(data).unwrap();
        }
    }
    check_cancel(job)
}
fn run_job(job: &Job) -> Result<(), String> {
    let editor = job
        .data
        .lock()
        .unwrap()
        .ledger
        .as_ref()
        .is_some_and(|l| !l.edits.is_empty());
    if editor {
        return edits::run(job);
    }
    reconcile(job)?;
    let (sources, destination_root, moving) = {
        let data = job.data.lock().unwrap();
        (
            data.sources.clone(),
            data.destination.clone(),
            data.action == "move",
        )
    };
    for source in &sources {
        pause_point(job).map_err(|e| e.to_string())?;
        if job.data.lock().unwrap().completed.contains(source) {
            continue;
        }
        let totals = plan(source, 0, job).map_err(|e| {
            format!(
                "No se pudo calcular la transferencia de {}: {e}",
                source.display()
            )
        })?;
        let mut data = job.data.lock().unwrap();
        data.sizes.insert(source.clone(), totals);
    }
    let (started, initial_bytes) = (Instant::now(), {
        let mut data = job.data.lock().unwrap();
        data.bytes_total = data.sizes.values().map(|s| s.0).sum();
        data.files_total = data.sizes.values().map(|s| s.1).sum();
        data.state = "running";
        data.phase = "copying";
        data.bytes_done
    });
    let rate = job.data.lock().unwrap().rate_kib * 1024;
    let mut next_byte = Instant::now();
    for source in sources {
        if job.data.lock().unwrap().completed.contains(&source) {
            continue;
        }
        check_cancel(job).map_err(|e| e.to_string())?;
        {
            let mut data = job.data.lock().unwrap();
            data.source = Some(source.clone());
            data.current_path = Some(source.clone());
        }
        if destination_mount(&destination_root)? != job.data.lock().unwrap().mount_identity {
            return Err("El destino ya no está montado en su ubicación original".into());
        }
        let mut last_update = Instant::now() - Duration::from_secs(1);
        let mut pending = 0u64;
        let mut progress = |bytes: u64, path: &Path| -> io::Result<()> {
            if job.data.lock().unwrap().can_cancel {
                pause_point(job)?;
            }
            if rate > 0 && bytes > 0 {
                // Progress can include the already transferred checkpoint prefix.
                // Limit each callback to the transfer buffer's worth of new IO.
                let n = bytes.min(128 * 1024);
                next_byte =
                    next_byte.max(Instant::now()) + Duration::from_secs_f64(n as f64 / rate as f64);
                while Instant::now() < next_byte {
                    pause_point(job)?;
                    thread::sleep(
                        next_byte
                            .saturating_duration_since(Instant::now())
                            .min(Duration::from_millis(50)),
                    );
                }
            }
            pending = pending.saturating_add(bytes);
            if last_update.elapsed() >= Duration::from_millis(80) {
                let (current_path, verifying) = progress_path(path, &source);
                let mut data = job.data.lock().unwrap();
                data.current_path = Some(current_path);
                if bytes > 0 {
                    data.phase = "copying";
                } else if verifying {
                    data.phase = "verifying";
                }
                data.bytes_done = data
                    .bytes_done
                    .saturating_add(pending)
                    .min(data.bytes_total);
                pending = 0;
                data.speed_bytes_per_second = data.bytes_done.saturating_sub(initial_bytes) as f64
                    / started.elapsed().as_secs_f64().max(0.001);
                data.eta_seconds = if data.speed_bytes_per_second > 0.0 {
                    Some(
                        ((data.bytes_total.saturating_sub(data.bytes_done)) as f64
                            / data.speed_bytes_per_second)
                            .ceil() as u64,
                    )
                } else {
                    None
                };
                last_update = Instant::now();
            }
            Ok(())
        };
        let destination = prepare_subdirectory(job, &source, &destination_root)?;
        let target = destination.join(source.file_name().unwrap());
        if moving && same_entry(&source, &target) {
            mark_done(
                job,
                &source,
                json!({"ok":1,"source":source,"target":target,"action":"skipped","sourceRetained":true}),
            )?;
            continue;
        }
        let choice = match fs::symlink_metadata(&target) {
            Ok(_) if job.data.lock().unwrap().rule_name.is_some() => {
                mark_done(
                    job,
                    &source,
                    json!({"ok":1,"source":source,"target":target,"action":"skipped","sourceRetained":true}),
                )?;
                continue;
            }
            Ok(_) => {
                let guard = operations::replacement_guard(&target, &mut progress)
                    .map_err(|e| format!("No se pudo comprobar el destino: {e}"))?;
                let selected = resolve_conflict(job, &source, &target)?;
                match selected {
                    Choice::Skip => {
                        mark_done(
                            job,
                            &source,
                            json!({"ok":1,"source":source,"target":target,"action":"skipped","sourceRetained":true}),
                        )?;
                        continue;
                    }
                    Choice::KeepBoth => PublishChoice::KeepBoth,
                    Choice::Replace => PublishChoice::Replace(guard),
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => PublishChoice::New,
            Err(error) => return Err(format!("No se pudo leer el destino: {error}")),
        };
        {
            let mut data = job.data.lock().unwrap();
            data.state = "running";
            data.phase = "copying";
        }
        let mut before_publish = |committing: bool| {
            let mut data = job.data.lock().unwrap();
            check_cancel(job)?;
            data.can_cancel = !committing;
            data.can_retry = false;
            data.phase = if committing { "publishing" } else { "copying" };
            Ok(())
        };
        let replaced = matches!(&choice, PublishChoice::Replace(_));
        let id = job.data.lock().unwrap().id.clone();
        let checkpoint = job
            .journal
            .as_ref()
            .map(|dir| crate::partial_copy::Checkpoint { dir, id: &id });
        let (journaled, force_staging) = {
            let d = job.data.lock().unwrap();
            (d.ledger.is_some(), d.rule_name.is_some() || d.recovering)
        };
        let mut observe = |event: Event<'_>| record_event(job, &source, event);
        match operations::transfer_checkpointed(
            &source,
            &destination,
            source.file_name().unwrap(),
            moving,
            choice,
            &mut progress,
            &mut before_publish,
            checkpoint.as_ref(),
            force_staging,
            journaled.then_some(&mut observe as &mut journal::Observer<'_>),
        ) {
            Ok(mut result) => {
                if replaced {
                    result["undoUnavailable"] = json!(true);
                }
                mark_done(job, &source, result)?;
                job.data.lock().unwrap().can_cancel = true;
            }
            Err(failure) => {
                if let Some(mut result) = failure.published {
                    if replaced {
                        result["undoUnavailable"] = json!(true);
                    }
                    let mut data = job.data.lock().unwrap();
                    data.results.push(result);
                    data.journal_status = Phase::NeedsIntervention;
                    job.persist(&data)?;
                }
                return Err(failure.message);
            }
        }
    }
    finish_job(job)
}

fn finish_job(job: &Job) -> Result<(), String> {
    let mut data = job.data.lock().unwrap();
    job.history(&data, "completed")?;
    job.forget(&data)?;
    data.state = "completed";
    data.phase = "completed";
    data.can_cancel = false;
    data.conflict = None;
    data.error = None;
    data.current_path = None;
    data.speed_bytes_per_second = 0.0;
    data.eta_seconds = Some(0);
    Ok(())
}
fn progress_path(path: &Path, source: &Path) -> (PathBuf, bool) {
    let expanded = path
        .strip_prefix("/proc/self/fd")
        .ok()
        .and_then(|rest| {
            let mut parts = rest.components();
            let descriptor = Path::new("/proc/self/fd").join(parts.next()?.as_os_str());
            fs::read_link(descriptor)
                .ok()
                .map(|directory| directory.join(parts.as_path()))
        })
        .unwrap_or_else(|| path.to_path_buf());
    if expanded.starts_with(source) {
        return (expanded, false);
    }
    let mut parts = expanded.components();
    while let Some(part) = parts.next() {
        if part
            .as_os_str()
            .to_string_lossy()
            .starts_with(".fluent-transfer-")
            && parts
                .next()
                .is_some_and(|component| component.as_os_str() == "payload")
        {
            return (source.join(parts.as_path()), true);
        }
    }
    (expanded, false)
}

fn mark_done(job: &Job, source: &Path, result: Value) -> Result<(), String> {
    let mut result = result;
    if result["undoUnavailable"] == true {
        job.history.barrier();
    } else if matches!(result["action"].as_str(), Some("copied" | "moved")) {
        if let Some(target) = result["target"].as_str() {
            let moved = result["action"] == "moved" && result["sourceRetained"] == false;
            if let Err(warning) = job.history.record(
                if moved { "Mover" } else { "Copiar" },
                vec![(
                    if moved { Some(source.to_owned()) } else { None },
                    PathBuf::from(target),
                )],
            ) {
                job.history.barrier();
                result["metadataWarnings"] = json!([warning]);
            }
        }
    }
    let release = result["recovered"] != true
        && matches!(result["action"].as_str(), Some("copied" | "moved"));
    let mut data = job.data.lock().unwrap();
    if let Some(item) = data.ledger.as_mut().and_then(|l| l.items.get_mut(source)) {
        item.outcome = Some(
            json!({"source":source,"target":result["target"],"action":result["action"],"sourceRetained":result["sourceRetained"]}),
        );
        item.transition(Phase::Completed);
    }
    data.journal_status = Phase::Completed;
    data.completed.insert(source.to_path_buf());
    data.results.push(result);
    data.bytes_done = data
        .completed
        .iter()
        .filter_map(|p| data.sizes.get(p))
        .map(|s| s.0)
        .sum();
    data.files_done = data
        .completed
        .iter()
        .filter_map(|p| data.sizes.get(p))
        .map(|s| s.1)
        .sum();
    job.persist(&data)?;
    inject_crash_at("ItemCompleted");
    if release {
        if let Some(item) = data
            .ledger
            .as_ref()
            .and_then(|l| l.items.get(source))
            .filter(|i| i.proof.is_some())
        {
            let ledger = data.ledger.as_ref().unwrap();
            let relative = item.subdirectory.as_deref().unwrap_or(Path::new(""));
            let result = checked_root(ledger, &data.destination)
                .and_then(|root| layout::walk(root, relative, &ledger.folders, None))
                .and_then(|dst| {
                    dst.ok_or_else(|| {
                        io::Error::other("Falta la subcarpeta para retirar el testigo")
                    })
                })
                .and_then(|dst| item.release_witness(&dst));
            if let Err(error) = result {
                let stage = data
                    .destination
                    .join(relative)
                    .join(item.stage.as_deref().unwrap_or(Path::new(".")));
                let last = data.results.last_mut().unwrap();
                if !last["metadataWarnings"].is_array() {
                    last["metadataWarnings"] = json!([]);
                }
                last["metadataWarnings"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!(format!(
                        "Revisa la carpeta de recuperación {} · {error}",
                        stage.display()
                    )));
            }
        }
    }
    Ok(())
}
fn resolve_conflict(job: &Job, source: &Path, target: &Path) -> Result<Choice, String> {
    let source_info = metadata_value(source)?;
    let target_info = metadata_value(target)?;
    let mut data = job.data.lock().unwrap();
    if let Some(choice) = data.apply_all {
        if !matches!(choice, Choice::Replace) || !same_entry(source, target) {
            return Ok(choice);
        }
    }
    data.conflict_number += 1;
    data.conflict = Some(
        json!({"id":format!("{}-conflict-{}",data.id,data.conflict_number),"source":source_info,"target":target_info,"sameEntry":same_entry(source,target)}),
    );
    data.journal_status = Phase::Conflict;
    if let Some(item) = data.ledger.as_mut().and_then(|l| l.items.get_mut(source)) {
        item.transition(Phase::Conflict);
    }
    job.persist(&data)?;
    data.state = "conflict";
    data.phase = "waiting";
    data.speed_bytes_per_second = 0.0;
    data.eta_seconds = None;
    loop {
        check_cancel(job).map_err(|e| e.to_string())?;
        if let Some(choice) = data.decision.take() {
            data.conflict = None;
            return Ok(choice);
        }
        data = job.changed.wait(data).unwrap();
    }
}
fn same_entry(source: &Path, target: &Path) -> bool {
    fs::symlink_metadata(source)
        .ok()
        .zip(fs::symlink_metadata(target).ok())
        .is_some_and(|(source, target)| {
            source.dev() == target.dev() && source.ino() == target.ino()
        })
}

fn metadata_value(path: &Path) -> Result<Value, String> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|e| format!("No se pudieron leer los datos de {}: {e}", path.display()))?;
    Ok(
        json!({"path":path,"size":metadata.len(),"modifiedAt":metadata.modified().ok().and_then(|t|t.duration_since(UNIX_EPOCH).ok()).map(|d|d.as_millis() as u64),"kind":if metadata.is_dir() {"directory"} else if metadata.file_type().is_symlink() {"symlink"} else {"file"}}),
    )
}
fn plan(path: &Path, depth: usize, job: &Job) -> io::Result<(u64, u64)> {
    pause_point(job)?;
    if depth > 256 {
        return Err(io::Error::other(
            "La carpeta supera el límite de profundidad",
        ));
    }
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() {
        return Ok((
            if metadata.is_file() {
                metadata.len()
            } else {
                0
            },
            1,
        ));
    }
    let mut result = (0u64, 0u64);
    for child in fs::read_dir(path)? {
        let child = plan(&child?.path(), depth + 1, job)?;
        result.0 = result.0.saturating_add(child.0);
        result.1 = result.1.saturating_add(child.1);
    }
    if result.1 == 0 {
        result.1 = 1;
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    pub(super) fn list(manager: &TransferManager) -> Vec<Value> {
        manager.call("transferList", &[]).unwrap().unwrap()["jobs"]
            .as_array()
            .unwrap()
            .clone()
    }
    pub(super) fn wait_state(manager: &TransferManager, id: &str, state: &str) -> Value {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let job = list(manager)
                .into_iter()
                .find(|job| job["id"] == id)
                .unwrap();
            if job["state"] == state {
                return job;
            }
            assert!(Instant::now() < deadline, "No llegó a {state}: {job}");
            thread::sleep(Duration::from_millis(5));
        }
    }
    fn start(
        manager: &TransferManager,
        sources: &[PathBuf],
        destination: &Path,
        action: &str,
    ) -> String {
        manager
            .call(
                "transferStart",
                &[json!({"sources":sources,"destination":destination,"action":action})],
            )
            .unwrap()
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned()
    }
    fn resolve(manager: &TransferManager, id: &str, job: &Value, choice: &str) {
        manager
            .call(
                "transferResolve",
                &[
                    json!(id),
                    json!({"conflictId":job["conflict"]["id"],"choice":choice,"applyToAll":false}),
                ],
            )
            .unwrap()
            .unwrap();
    }
    #[test]
    fn paused_queue_holds_a_large_copy_then_verifies_and_removes_the_checkpoint() {
        let tmp = tempfile::tempdir().unwrap();
        let large = tmp.path().join("large");
        let bytes = vec![51; 8 * 1024 * 1024];
        fs::write(&large, &bytes).unwrap();
        let blocker = tmp.path().join("block");
        fs::write(&blocker, "x").unwrap();
        let dest = tmp.path().join("out");
        fs::create_dir(&dest).unwrap();
        fs::write(dest.join("block"), "y").unwrap();
        let journal = tmp.path().join("journal");
        let queue = TransferManager::open(Default::default(), Some(journal.clone())).unwrap();
        let start = |p: &Path| {
            queue
                .start(&json!({"sources":[p],"destination":dest,"action":"copy"}))
                .unwrap()["id"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let old = start(&blocker);
        wait_state(&queue, &old, "conflict");
        let id = start(&large);
        queue.update("transferPause", &[json!(id)]).unwrap();
        queue.update("transferCancel", &[json!(old)]).unwrap();
        wait_state(&queue, &old, "cancelled");
        assert!(!dest.join("large").exists());
        assert_eq!(wait_state(&queue, &id, "queued")["paused"], true);
        queue.update("transferResume", &[json!(id)]).unwrap();
        wait_state(&queue, &id, "completed");
        assert_eq!(fs::read(dest.join("large")).unwrap(), bytes);
        assert_eq!(fs::read_dir(&dest).unwrap().count(), 2);
        assert_eq!(fs::read_dir(journal).unwrap().count(), 0);
    }
    #[test]
    fn reopening_restores_only_unpublished_sources_and_rechecks_conflicts() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("dest");
        let journal = dir.path().join("journal");
        fs::create_dir(&dest).unwrap();
        let first = dir.path().join("first");
        let next = dir.path().join("next");
        fs::write(&first, "one").unwrap();
        fs::write(&next, "two").unwrap();
        fs::write(dest.join("next"), "old").unwrap();
        let manager = TransferManager::open(Default::default(), Some(journal.clone())).unwrap();
        let id = manager
            .start(&json!({"action":"copy","sources":[first,next],"destination":dest}))
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned();
        wait_state(&manager, &id, "conflict");
        manager.update("transferSave", &[json!(id)]).unwrap();
        wait_state(&manager, &id, "saved");
        drop(manager);
        let restored = TransferManager::open(Default::default(), Some(journal.clone())).unwrap();
        let saved = wait_state(&restored, &id, "saved");
        assert_eq!(saved["sources"], json!([next]));
        restored.update("transferRetry", &[json!(id)]).unwrap();
        let conflict = wait_state(&restored, &id, "conflict");
        resolve(&restored, &id, &conflict, "replace");
        wait_state(&restored, &id, "completed");
        assert_eq!(fs::read_to_string(dest.join("next")).unwrap(), "two");
        assert_eq!(fs::read_dir(journal).unwrap().count(), 0);
    }
    #[test]
    fn copy_queue_reports_results_and_rejects_overlapping_selection() {
        let root = tempfile::tempdir().unwrap();
        let dest = root.path().join("dest");
        fs::create_dir(&dest).unwrap();
        let source = root.path().join("música & fotos.txt");
        fs::write(&source, b"contenido").unwrap();
        let manager = TransferManager::new();
        assert!(manager
            .call(
                "transferStart",
                &[json!({"sources":[source,source],"destination":dest,"action":"copy"})]
            )
            .unwrap()
            .is_err());
        let id = start(&manager, std::slice::from_ref(&source), &dest, "copy");
        let job = wait_state(&manager, &id, "completed");
        assert_eq!(job["bytesDone"], 9);
        assert_eq!(job["filesDone"], 1);
        assert_eq!(job["results"][0]["source"], json!(source));
        assert!(source.exists());
        assert_eq!(
            fs::read(dest.join(source.file_name().unwrap())).unwrap(),
            b"contenido"
        );
        assert!(!manager.uses_path(root.path()));
    }
    #[test]
    fn conflict_cancel_is_prompt_and_retry_only_moves_incomplete_items() {
        let root = tempfile::tempdir().unwrap();
        let dest = root.path().join("dest");
        fs::create_dir(&dest).unwrap();
        let first = root.path().join("first");
        let second = root.path().join("second");
        fs::write(&first, b"first").unwrap();
        fs::write(&second, b"second").unwrap();
        fs::write(dest.join("second"), b"existing").unwrap();
        let manager = TransferManager::new();
        let id = start(&manager, &[first.clone(), second.clone()], &dest, "move");
        let conflict = wait_state(&manager, &id, "conflict");
        assert_eq!(conflict["results"].as_array().unwrap().len(), 1);
        assert!(!first.exists());
        assert!(manager.uses_path(&dest));
        assert_eq!(conflict["conflict"]["target"]["size"], 8);
        assert!(manager
            .call(
                "transferResolve",
                &[json!({"id":id,"conflictId":"stale","choice":"replace"})]
            )
            .unwrap()
            .is_err());
        manager
            .call("transferCancel", &[json!(id)])
            .unwrap()
            .unwrap();
        wait_state(&manager, &id, "cancelled");
        assert!(second.exists());
        assert_eq!(fs::read(dest.join("second")).unwrap(), b"existing");
        manager
            .call("transferRetry", &[json!(id)])
            .unwrap()
            .unwrap();
        let conflict = wait_state(&manager, &id, "conflict");
        resolve(&manager, &id, &conflict, "keep_both");
        let completed = wait_state(&manager, &id, "completed");
        assert_eq!(completed["results"].as_array().unwrap().len(), 2);
        assert!(!second.exists());
        assert_eq!(fs::read(dest.join("second (1)")).unwrap(), b"second");
        assert!(!dest.join("first (1)").exists());
    }
    #[test]
    fn replacing_a_directory_replaces_the_whole_tree_without_merging() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("album");
        let dest = root.path().join("dest");
        fs::create_dir(&source).unwrap();
        fs::create_dir_all(dest.join("album")).unwrap();
        fs::write(source.join("new"), b"new").unwrap();
        fs::write(dest.join("album/old"), b"old").unwrap();
        let manager = TransferManager::new();
        let id = start(&manager, std::slice::from_ref(&source), &dest, "copy");
        let conflict = wait_state(&manager, &id, "conflict");
        assert_eq!(conflict["conflict"]["target"]["kind"], "directory");
        resolve(&manager, &id, &conflict, "replace");
        wait_state(&manager, &id, "completed");
        assert!(source.join("new").exists());
        assert!(dest.join("album/new").exists());
        assert!(!dest.join("album/old").exists());
    }
    #[test]
    fn changed_target_after_conflict_rejects_replacement_and_retains_source() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("file");
        let dest = root.path().join("dest");
        fs::create_dir(&dest).unwrap();
        fs::write(&source, b"source").unwrap();
        fs::write(dest.join("file"), b"before").unwrap();
        let manager = TransferManager::new();
        let id = start(&manager, std::slice::from_ref(&source), &dest, "move");
        let conflict = wait_state(&manager, &id, "conflict");
        fs::write(dest.join("file"), b"updated by another program").unwrap();
        resolve(&manager, &id, &conflict, "replace");
        let failed = wait_state(&manager, &id, "failed");
        assert!(failed["results"].as_array().unwrap().is_empty());
        assert_eq!(
            fs::read(dest.join("file")).unwrap(),
            b"updated by another program"
        );
        assert_eq!(fs::read(source).unwrap(), b"source");
    }
    #[test]
    fn same_folder_copy_can_keep_both_but_cannot_replace_itself() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("foto.jpg");
        fs::write(&source, b"original").unwrap();
        let manager = TransferManager::new();
        let id = start(&manager, std::slice::from_ref(&source), root.path(), "copy");
        let conflict = wait_state(&manager, &id, "conflict");
        assert_eq!(conflict["conflict"]["sameEntry"], true);
        assert!(manager
            .call(
                "transferResolve",
                &[
                    json!(id),
                    json!({"conflictId":conflict["conflict"]["id"],"choice":"replace"})
                ]
            )
            .unwrap()
            .is_err());
        resolve(&manager, &id, &conflict, "keep_both");
        wait_state(&manager, &id, "completed");
        assert_eq!(fs::read(&source).unwrap(), b"original");
        assert_eq!(
            fs::read(root.path().join("foto (1).jpg")).unwrap(),
            b"original"
        );
        let id = start(&manager, std::slice::from_ref(&source), root.path(), "move");
        let completed = wait_state(&manager, &id, "completed");
        assert_eq!(completed["results"][0]["action"], "skipped");
        assert!(source.exists());
    }
    #[test]
    fn queue_capacity_is_bounded_while_a_conflict_waits() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("file");
        let dest = root.path().join("dest");
        fs::create_dir(&dest).unwrap();
        fs::write(&source, b"source").unwrap();
        fs::write(dest.join("file"), b"existing").unwrap();
        let manager = TransferManager::new();
        let id = start(&manager, std::slice::from_ref(&source), &dest, "copy");
        wait_state(&manager, &id, "conflict");
        for _ in 1..MAX_WAITING {
            start(&manager, std::slice::from_ref(&source), &dest, "copy");
        }
        assert!(manager
            .call(
                "transferStart",
                &[json!({"sources":[source],"destination":dest,"action":"copy"})]
            )
            .unwrap()
            .is_err());
        assert_eq!(list(&manager).len(), MAX_WAITING);
    }

    #[test]
    fn queued_cancel_never_starts_and_active_work_prevents_unmount() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("file");
        let dest = root.path().join("dest");
        fs::create_dir(&dest).unwrap();
        fs::write(&source, b"source").unwrap();
        fs::write(dest.join("file"), b"existing").unwrap();
        let manager = TransferManager::new();
        let active = start(&manager, std::slice::from_ref(&source), &dest, "copy");
        wait_state(&manager, &active, "conflict");
        let queued = start(&manager, std::slice::from_ref(&source), &dest, "move");
        manager
            .call("transferCancel", &[json!(queued)])
            .unwrap()
            .unwrap();
        let job = wait_state(&manager, &queued, "cancelled");
        assert!(job["results"].as_array().unwrap().is_empty());
        assert!(source.exists());
        assert!(manager.uses_path(root.path()));
    }
}

#[cfg(test)]
pub(crate) mod recovery_tests;
