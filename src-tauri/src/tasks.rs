//! Process-wide observation of work already scheduled by the resource manager.
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

const ACTIVE_LIMIT: usize = 16;
const HISTORY_LIMIT: usize = 48;

#[derive(Default)]
pub struct Tasks {
    book: Mutex<Book>,
}
#[derive(Default)]
struct Book {
    next: u64,
    rows: VecDeque<Entry>,
}
struct Entry {
    number: u64,
    owner: String,
    request: u64,
    kind: String,
    detached: bool,
    path: String,
    state: &'static str,
    started: Instant,
    elapsed: Option<Duration>,
    cancel: Arc<AtomicBool>,
    bytes: Option<(u64, u64)>,
    scanned: Option<u64>,
    matches: Option<u64>,
    detail: Option<String>,
    items: Option<(usize, usize, Option<u8>)>,
}

pub struct Run {
    tasks: Arc<Tasks>,
    number: u64,
    pub cancel: Arc<AtomicBool>,
}

impl Tasks {
    pub fn start(
        self: &Arc<Self>,
        owner: &str,
        request: u64,
        kind: &str,
        path: &Path,
    ) -> Result<Run, String> {
        let mut book = self.book.lock().unwrap();
        let mut active = 0;
        for row in book.rows.iter().filter(|row| row.elapsed.is_none()) {
            if row.owner == owner && row.request == request {
                return Err("Ese identificador ya está en uso".into());
            }
            active += 1;
        }
        if active >= ACTIVE_LIMIT {
            return Err("Hay demasiadas operaciones en curso".into());
        }
        book.next += 1;
        let number = book.next;
        let cancel = Arc::new(AtomicBool::new(false));
        book.rows.push_back(Entry {
            number,
            owner: owner.into(),
            request,
            kind: kind.into(),
            detached: false,
            path: path.to_string_lossy().into_owned(),
            state: "queued",
            started: Instant::now(),
            elapsed: None,
            cancel: cancel.clone(),
            bytes: None,
            scanned: None,
            matches: None,
            detail: None,
            items: None,
        });
        Ok(Run {
            tasks: self.clone(),
            number,
            cancel,
        })
    }

    pub fn list(&self) -> Vec<Value> {
        self.book.lock().unwrap().rows.iter().rev().filter(|r| r.kind != "indexSearch").map(|r| {
            let active = r.elapsed.is_none();
            json!({"id":r.number,"kind":r.kind,"detached":r.detached,"path":r.path,"state":r.state,"bytesDone":r.bytes.map(|(d,_)|d),"bytesTotal":r.bytes.map(|(_,t)|t),"scanned":r.scanned,"matches":r.matches,
                   "detail":r.detail,"itemsDone":r.items.map(|v|v.0),"itemsTotal":r.items.map(|v|v.1),"itemPercent":r.items.and_then(|v|v.2),"elapsedSeconds":r.elapsed.unwrap_or_else(||r.started.elapsed()).as_secs(),
                   "canCancel":active && !(r.kind=="indexRemove" && r.state=="running") && !r.cancel.load(Ordering::Relaxed)})
        }).collect()
    }
    pub fn cancel(&self, number: u64) -> bool {
        let book = self.book.lock().unwrap();
        let Some(row) = book
            .rows
            .iter()
            .find(|r| r.number == number && r.elapsed.is_none())
        else {
            return false;
        };
        row.cancel.store(true, Ordering::Relaxed);
        true
    }
    pub fn detach(&self, owner: &str, request: u64) -> Result<(), String> {
        let mut book = self.book.lock().unwrap();
        let row = book
            .rows
            .iter_mut()
            .rev()
            .find(|r| r.owner == owner && r.request == request)
            .ok_or("La tarea ya no está disponible")?;
        if !matches!(
            row.kind.as_str(),
            "hash"
                | "indexBuild"
                | "convert"
                | "imageSimilarity"
                | "contentIndex"
                | "semanticIndex"
        ) {
            return Err("Esta tarea necesita su vista de resultados".into());
        }
        row.detached = true;
        Ok(())
    }
    pub fn cancel_owner(&self, owner: &str, request: Option<u64>) {
        for row in &self.book.lock().unwrap().rows {
            if row.elapsed.is_none()
                && !row.detached
                && row.owner == owner
                && request.is_none_or(|id| id == row.request)
            {
                row.cancel.store(true, Ordering::Relaxed);
            }
        }
    }
}

impl Run {
    fn edit(&self, update: impl FnOnce(&mut Entry)) {
        if let Some(row) = self
            .tasks
            .book
            .lock()
            .unwrap()
            .rows
            .iter_mut()
            .find(|r| r.number == self.number)
        {
            update(row);
        }
    }
    pub fn running(&self) {
        self.edit(|r| r.state = "running");
    }
    pub fn hash_progress(&self, done: u64, total: u64) {
        self.edit(|r| r.bytes = Some((done, total)));
    }
    pub fn progress(&self, value: &Value) {
        if let (Some(scanned), Some(matches)) = (value["scanned"].as_u64(), value["count"].as_u64())
        {
            self.count_progress(scanned, matches);
        }
    }
    pub fn count_progress(&self, scanned: u64, matches: u64) {
        self.edit(|r| {
            r.scanned = Some(scanned);
            r.matches = Some(matches);
        });
    }
    pub fn conversion_progress(&self, done: usize, total: usize, percent: Option<u8>) {
        self.edit(|row| row.items = Some((done, total, percent)));
    }
    pub fn finish(
        &self,
        result: Result<(), &str>,
        cancelled: bool,
        detail: Option<String>,
        skip: bool,
    ) {
        let mut book = self.tasks.book.lock().unwrap();
        if skip {
            book.rows.retain(|r| r.number != self.number);
            return;
        }
        if let Some(row) = book
            .rows
            .iter_mut()
            .find(|r| r.number == self.number && r.elapsed.is_none())
        {
            row.state = if cancelled {
                "cancelled"
            } else if result.is_err() {
                "failed"
            } else {
                "completed"
            };
            row.detail = if cancelled {
                detail
            } else {
                match (result.err(), detail) {
                    (Some(error), Some(summary)) => Some(format!(
                        "{summary} · {}",
                        error.chars().take(512).collect::<String>()
                    )),
                    (Some(error), None) => Some(error.chars().take(512).collect()),
                    (None, detail) => detail,
                }
            };
            row.elapsed = Some(row.started.elapsed());
            if book.rows.iter().filter(|r| r.elapsed.is_some()).count() > HISTORY_LIMIT {
                if let Some(i) = book.rows.iter().position(|r| r.elapsed.is_some()) {
                    book.rows.remove(i);
                }
            }
        }
    }
}
impl Drop for Run {
    fn drop(&mut self) {
        self.finish(
            Err("Se interrumpió el trabajador"),
            self.cancel.load(Ordering::Relaxed),
            None,
            false,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn independent_windows_cancel_the_right_generation() {
        let tasks = Arc::new(Tasks::default());
        let path = Path::new("/tmp");
        let a = tasks.start("main", 1, "search", path).unwrap();
        let b = tasks.start("explorer-1", 1, "hash", path).unwrap();
        assert!(tasks.start("main", 1, "search", path).is_err());
        assert!(tasks.detach("main", 1).is_err());
        tasks.detach("explorer-1", 1).unwrap();
        tasks.cancel_owner("explorer-1", None);
        assert!(!b.cancel.load(Ordering::Relaxed));
        b.running();
        assert!(tasks.cancel(b.number));
        assert!(!a.cancel.load(Ordering::Relaxed));
        b.finish(Err("Cancelada"), true, None, false);
        assert!(!tasks.cancel(b.number));
        let next = tasks.start("explorer-1", 1, "hash", path).unwrap();
        drop(b);
        assert!(!next.cancel.load(Ordering::Relaxed));
        tasks.cancel_owner("main", None);
        assert!(a.cancel.load(Ordering::Relaxed));
        assert_eq!(tasks.list()[1]["state"], "cancelled");
    }
    #[test]
    fn bounds_history_without_evicting_active_work() {
        let tasks = Arc::new(Tasks::default());
        let path = Path::new("/");
        let active = tasks.start("main", 0, "hash", path).unwrap();
        for id in 1..70 {
            let job = tasks.start("main", id, "search", path).unwrap();
            job.progress(&json!({"scanned":4,"count":1}));
            job.finish(Ok(()), false, None, false);
        }
        assert_eq!(tasks.list().len(), HISTORY_LIMIT + 1);
        assert_eq!(tasks.list()[0]["scanned"], 4);
        assert!(tasks.cancel(active.number));
        let skipped = tasks.start("main", 1000, "indexRefresh", path).unwrap();
        skipped.finish(Ok(()), false, None, true);
        drop(skipped);
        assert_eq!(tasks.list().len(), HISTORY_LIMIT + 1);
    }
}
