//! Desktop-lifetime triggers. An idle installation owns neither a thread nor a watch.
use explorer_core::{
    automation::{subscriptions, trigger, Subscription, TriggerMode},
    ExplorerCore,
};
use notify::{
    event::{AccessKind, AccessMode},
    EventKind, RecursiveMode, Watcher,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Condvar, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

const QUIET: Duration = Duration::from_secs(3);
#[derive(Default)]
struct Wake {
    due: Mutex<BTreeMap<u64, Instant>>,
    changed: Condvar,
    stop: AtomicBool,
}
impl Wake {
    fn schedule(&self, id: u64, at: Instant) {
        self.due.lock().unwrap().insert(id, at);
        self.changed.notify_one();
    }
}
struct Active {
    subscriptions: Arc<Vec<Subscription>>,
    wake: Arc<Wake>,
    _watcher: Option<notify::RecommendedWatcher>,
    thread: Option<thread::JoinHandle<()>>,
}
impl Drop for Active {
    fn drop(&mut self) {
        {
            let _guard = self.wake.due.lock().unwrap();
            self.wake.stop.store(true, Ordering::Release);
        }
        self.wake.changed.notify_all();
        if let Some(worker) = self.thread.take() {
            let _ = worker.join();
        }
    }
}
#[derive(Default)]
pub(crate) struct Registry(Mutex<Option<Active>>);
impl Registry {
    pub(crate) fn reload(&self, core: Arc<ExplorerCore>) -> Result<(), String> {
        let mut slot = self.0.lock().unwrap();
        let rules = Arc::new(subscriptions(&core)?);
        let saved = slot
            .as_ref()
            .map(|active| {
                let due = active.wake.due.lock().unwrap();
                active
                    .subscriptions
                    .iter()
                    .filter_map(|r| due.get(&r.id).map(|t| ((r.id, r.revision), *t)))
                    .collect::<BTreeMap<_, _>>()
            })
            .unwrap_or_default();
        slot.take();
        if rules.is_empty() {
            return Ok(());
        }
        let wake = Arc::new(Wake::default());
        let mut dirs = BTreeSet::new();
        for rule in rules.iter() {
            if let Some(t) = saved.get(&(rule.id, rule.revision)) {
                wake.schedule(rule.id, *t);
            }
            match rule.mode {
                TriggerMode::Scheduled if !saved.contains_key(&(rule.id, rule.revision)) => wake
                    .schedule(
                        rule.id,
                        Instant::now() + Duration::from_secs(rule.minutes * 60),
                    ),
                TriggerMode::Change => dirs.extend(rule.sources.iter().cloned()),
                TriggerMode::Open | TriggerMode::Scheduled => {}
            }
        }
        let watcher = if dirs.is_empty() {
            None
        } else {
            let (events, specs) = (wake.clone(), rules.clone());
            let mut watcher =
                notify::recommended_watcher(move |result: notify::Result<notify::Event>| {
                    let event = result.as_ref().ok();
                    if event.is_some_and(|e| {
                        !e.need_rescan()
                            && !matches!(
                                e.kind,
                                EventKind::Create(_)
                                    | EventKind::Modify(_)
                                    | EventKind::Remove(_)
                                    | EventKind::Access(AccessKind::Close(AccessMode::Write))
                            )
                    }) {
                        return;
                    }
                    for spec in specs.iter().filter(|s| s.mode == TriggerMode::Change) {
                        if event.is_none_or(|e| {
                            e.need_rescan()
                                || e.paths.is_empty()
                                || e.paths.iter().any(|p| {
                                    spec.sources.iter().any(|s| p == s || p.parent() == Some(s))
                                })
                        }) {
                            events.schedule(spec.id, Instant::now() + QUIET);
                        }
                    }
                })
                .map_err(|e| e.to_string())?;
            for path in dirs {
                watcher
                    .watch(&path, RecursiveMode::NonRecursive)
                    .map_err(|e| format!("No se pudo observar {} · {e}", path.display()))?;
            }
            Some(watcher)
        };
        let (timer, specs) = (wake.clone(), rules.clone());
        let thread = thread::Builder::new()
            .name("tanatl-automatizacion".into())
            .spawn(move || dispatch(&core, &specs, &timer))
            .map_err(|e| e.to_string())?;
        *slot = Some(Active {
            subscriptions: rules,
            wake,
            _watcher: watcher,
            thread: Some(thread),
        });
        Ok(())
    }
    pub(crate) fn opened(&self, path: &Path) {
        if let Some(active) = self.0.lock().unwrap().as_ref() {
            for spec in active
                .subscriptions
                .iter()
                .filter(|s| s.mode == TriggerMode::Open && s.sources.iter().any(|p| p == path))
            {
                active.wake.schedule(spec.id, Instant::now() + QUIET);
            }
        }
    }
}
fn dispatch(core: &ExplorerCore, rules: &[Subscription], timer: &Wake) {
    let mut due = timer.due.lock().unwrap();
    loop {
        if timer.stop.load(Ordering::Acquire) {
            return;
        }
        let now = Instant::now();
        if let Some(rule) = rules
            .iter()
            .find(|r| due.get(&r.id).is_some_and(|t| *t <= now))
        {
            due.remove(&rule.id);
            drop(due);
            let retry = match trigger(core, rule, &timer.stop) {
                Ok(retry) => retry,
                Err(e) => {
                    eprintln!("Automatización {} · {e}", rule.id);
                    false
                }
            };
            due = timer.due.lock().unwrap();
            if retry || rule.mode == TriggerMode::Scheduled {
                let next = Instant::now()
                    + Duration::from_secs(if retry { 30 } else { rule.minutes * 60 });
                due.entry(rule.id)
                    .and_modify(|t| *t = next.min(*t))
                    .or_insert(next);
            }
            continue;
        }
        due = if let Some(next) = due.values().min().copied() {
            timer
                .changed
                .wait_timeout(due, next.saturating_duration_since(now))
                .unwrap()
                .0
        } else {
            timer.changed.wait(due).unwrap()
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;
    #[test]
    fn native_change_open_and_schedule_copy_once_and_stop_on_disable() {
        let temp = std::env::temp_dir().join(format!(
            "tanatl-triggers-{}",
            hex::encode(getrandom::u64().unwrap().to_le_bytes())
        ));
        fs::create_dir(&temp).unwrap();
        let core = Arc::new(
            ExplorerCore::with_dirs(temp.join("home"), temp.join("cfg"), temp.join("cache"))
                .unwrap(),
        );
        let scheduler = Registry::default();
        for mode in ["change", "open", "scheduled"] {
            let source = temp.join(format!("in-{mode}"));
            let dest = temp.join(format!("out-{mode}"));
            fs::create_dir(&source).unwrap();
            fs::create_dir(&dest).unwrap();
            let spec = json!({"version":1,"name":mode,"description":"","sources":[source],"destination":dest,"kind":"file","any":false,"conditions":[],"excluded":[],"action":"copy","limit":20,"priority":5});
            let id = core.call("automationSave", json!([spec])).unwrap()["id"].clone();
            let preview = explorer_core::automation::simulate(
                &core,
                &serde_json::from_value(spec).unwrap(),
                &AtomicBool::new(false),
                |_, _| {},
            )
            .unwrap();
            let opts =
                json!({"token":preview["runToken"],"mode":mode,"minutes":1,"confirmed":true});
            core.call("automationMode", json!([opts, id, 1])).unwrap();
            scheduler.reload(core.clone()).unwrap();
            fs::write(source.join("uno"), mode.as_bytes()).unwrap();
            if mode == "open" {
                scheduler.opened(&source);
                scheduler.opened(&source);
            }
            if mode == "scheduled" {
                let slot = scheduler.0.lock().unwrap();
                let active = slot.as_ref().unwrap();
                let deadline = active.wake.due.lock().unwrap()[&id.as_u64().unwrap()];
                assert!(
                    deadline.saturating_duration_since(Instant::now()) > Duration::from_secs(58)
                );
                if std::env::var_os("TANATL_QA_REAL_INTERVAL").is_none() {
                    active
                        .wake
                        .schedule(id.as_u64().unwrap(), Instant::now() + QUIET);
                }
            }
            let limit = Instant::now()
                + Duration::from_secs(
                    if mode == "scheduled" && std::env::var_os("TANATL_QA_REAL_INTERVAL").is_some()
                    {
                        100
                    } else {
                        45
                    },
                );
            loop {
                let runs = core.call("automationList", json!([])).unwrap();
                if runs["runs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|r| r["ruleId"] == id && r["state"] == "completed")
                {
                    break;
                }
                assert!(Instant::now() < limit, "{mode}: {runs}");
                thread::sleep(Duration::from_millis(50));
            }
            assert_eq!(fs::read(dest.join("uno")).unwrap(), mode.as_bytes());
            core.call("automationMode", json!([{"mode":"manual"},id,2]))
                .unwrap();
            scheduler.reload(core.clone()).unwrap();
            assert!(scheduler.0.lock().unwrap().is_none());
        }
        drop(core);
        fs::remove_dir_all(temp).unwrap();
    }
}
