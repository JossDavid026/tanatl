//! A bounded, serial transfer queue. All filesystem work runs on its worker;
//! request handlers only update state and signal cancellation/conflict decisions.
use crate::files::operations::{self, PublishChoice};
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
    shared: Arc<Shared>,
}
struct Shared {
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
    history: Arc<crate::history::History>,
    data: Mutex<JobData>,
    changed: Condvar,
    cancelled: AtomicBool,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct JobData {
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
    pub(crate) fn with_history(history: Arc<crate::history::History>) -> Self {
        let shared = Arc::new(Shared {
            history,
            queue: Mutex::new(Queue {
                jobs: VecDeque::new(),
            }),
            changed: Condvar::new(),
            stopped: AtomicBool::new(false),
            next_id: AtomicU64::new(1),
        });
        let worker = Arc::clone(&shared);
        thread::Builder::new()
            .name("fluent-transfers".into())
            .spawn(move || worker_loop(worker))
            .expect("No se pudo iniciar la cola de transferencias");
        Self { shared }
    }
    pub(crate) fn call(&self, method: &str, args: &[Value]) -> Option<Result<Value, String>> {
        Some(match method {
            "transferStart" => self.start(args.first().unwrap_or(&Value::Null)),
            "transferList" => {
                let queue = self.shared.queue.lock().unwrap();
                Ok(
                    json!({"ok":1,"jobs":queue.jobs.iter().map(|job| serde_json::to_value(&*job.data.lock().unwrap()).unwrap()).collect::<Vec<_>>()}),
                )
            }
            "transferCancel" | "transferRetry" | "transferResolve" => self.update(method, args),
            _ => return None,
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
                .position(|job| terminal(job.data.lock().unwrap().state))
                .ok_or("El historial está lleno")?;
            queue.jobs.remove(position);
        }
        let id = format!(
            "transfer-{}",
            self.shared.next_id.fetch_add(1, Ordering::Relaxed)
        );
        queue.jobs.push_back(Arc::new(Job {
            history: self.shared.history.clone(),
            data: Mutex::new(JobData {
                id: id.clone(),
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
        }));
        self.shared.changed.notify_one();
        Ok(json!({"ok":1,"id":id}))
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
            "transferCancel" => {
                if !terminal(data.state) {
                    if !data.can_cancel {
                        return Err("La transferencia ya está confirmando el resultado; espera a que termine".into());
                    }
                    job.cancelled.store(true, Ordering::Release);
                    if data.state == "queued" {
                        data.state = "cancelled";
                        data.phase = "cancelled";
                        data.can_cancel = false;
                        data.can_retry = true;
                    }
                    job.changed.notify_all();
                }
            }
            "transferRetry" => {
                if !matches!(data.state, "failed" | "cancelled") {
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
impl Drop for TransferManager {
    fn drop(&mut self) {
        self.shared.stopped.store(true, Ordering::Release);
        for job in &self.shared.queue.lock().unwrap().jobs {
            job.cancelled.store(true, Ordering::Release);
            job.changed.notify_all();
        }
        self.shared.changed.notify_all();
    }
}
fn terminal(state: &str) -> bool {
    matches!(state, "completed" | "failed" | "cancelled")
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
                    .find(|job| job.data.lock().unwrap().state == "queued")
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
        if let Err(error) = run_job(&job) {
            let mut data = job.data.lock().unwrap();
            data.state = if job.cancelled.load(Ordering::Acquire) {
                "cancelled"
            } else {
                "failed"
            };
            data.can_cancel = false;
            data.can_retry = data.completed.len() < data.sources.len();
            data.phase = data.state;
            data.error = Some(error);
            data.conflict = None;
            data.speed_bytes_per_second = 0.0;
            data.eta_seconds = None;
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
fn run_job(job: &Job) -> Result<(), String> {
    let (sources, destination, moving) = {
        let data = job.data.lock().unwrap();
        (
            data.sources.clone(),
            data.destination.clone(),
            data.action == "move",
        )
    };
    for source in &sources {
        check_cancel(job).map_err(|e| e.to_string())?;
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
        let mut last_update = Instant::now() - Duration::from_secs(1);
        let mut pending = 0u64;
        let mut progress = |bytes: u64, path: &Path| -> io::Result<()> {
            if job.data.lock().unwrap().can_cancel {
                check_cancel(job)?;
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
        let target = destination.join(source.file_name().unwrap());
        if moving && same_entry(&source, &target) {
            mark_done(
                job,
                &source,
                json!({"ok":1,"source":source,"target":target,"action":"skipped","sourceRetained":true}),
            );
            continue;
        }
        let choice = match fs::symlink_metadata(&target) {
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
                        );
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
        match operations::transfer_managed(
            &source,
            &destination,
            moving,
            choice,
            &mut progress,
            &mut before_publish,
        ) {
            Ok(mut result) => {
                if replaced {
                    result["undoUnavailable"] = json!(true);
                }
                mark_done(job, &source, result);
                job.data.lock().unwrap().can_cancel = true;
            }
            Err(failure) => {
                if let Some(mut result) = failure.published {
                    if replaced {
                        result["undoUnavailable"] = json!(true);
                    }
                    mark_done(job, &source, result);
                }
                return Err(failure.message);
            }
        }
    }
    let mut data = job.data.lock().unwrap();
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

fn mark_done(job: &Job, source: &Path, result: Value) {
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
    let mut data = job.data.lock().unwrap();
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
    check_cancel(job)?;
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
    fn list(manager: &TransferManager) -> Vec<Value> {
        manager.call("transferList", &[]).unwrap().unwrap()["jobs"]
            .as_array()
            .unwrap()
            .clone()
    }
    fn wait_state(manager: &TransferManager, id: &str, state: &str) -> Value {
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
