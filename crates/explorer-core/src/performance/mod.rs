//! Shared admission for expensive reads. Navigation, cancellation and transfer
//! conflict resolution never queue behind decoders or directory analysis.
mod linux;
use linux::{Hardware, Mounts, Storage};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Condvar, Mutex,
    },
    time::{Duration, Instant},
};

const SAMPLE_INTERVAL: Duration = Duration::from_secs(10);
const STABILIZE: Duration = Duration::from_secs(45);
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Priority {
    Interactive,
    Active,
    Background,
}

#[derive(Clone, Copy, Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Budget {
    pub cpu: usize,
    pub storage: usize,
    pub network: usize,
    pub cache: usize,
    pub queue: usize,
    pub margin: usize,
    pub batch: usize,
    pub thumbnails: bool,
    pub refresh_indexes: bool,
    pub preview_side: u32,
    pub encoder_threads: usize,
    pub conversion_jobs: usize,
    pub conversion_memory_mib: usize,
    pub conversion_nice: i32,
    pub hardware_encoding: bool,
}
impl Budget {
    fn preset(id: &str) -> Self {
        let (cpu, storage, network, cache, queue, margin, batch, preview_side) = match id {
            "light" => (1, 1, 1, 8, 12, 0, 6, 1600),
            "power" => (6, 4, 3, 64, 48, 600, 30, 3200),
            _ => (3, 2, 2, 24, 24, 240, 16, 2400),
        };
        Self {
            cpu,
            storage,
            network,
            cache,
            queue,
            margin,
            batch,
            thumbnails: true,
            refresh_indexes: false,
            preview_side,
            encoder_threads: match id {
                "light" => 1,
                "power" => 4,
                _ => 2,
            },
            conversion_jobs: if id == "power" { 2 } else { 1 },
            conversion_memory_mib: 1536,
            conversion_nice: 5,
            hardware_encoding: true,
        }
    }
    fn custom(v: &Value) -> Self {
        let mut b = Self::preset("balanced");
        let n = |k: &str, default: usize, lo, hi| {
            v[k].as_u64()
                .and_then(|x| usize::try_from(x).ok())
                .unwrap_or(default)
                .clamp(lo, hi)
        };
        b.cpu = n("cpu", b.cpu, 1, 16);
        b.storage = n("storage", b.storage, 1, 16);
        b.network = n("network", b.network, 1, 8);
        b.cache = n("cache", b.cache, 4, 512);
        b.queue = n("queue", b.queue, 1, 96);
        b.margin = n("margin", b.margin, 0, 1500);
        b.encoder_threads = n("encoderThreads", b.encoder_threads, 1, 16);
        b.conversion_jobs = n("conversionJobs", b.conversion_jobs, 1, 4);
        b.conversion_memory_mib = n("conversionMemoryMib", 1536, 512, 3072);
        b.conversion_nice = n("conversionNice", 5, 0, 19) as i32;
        b.hardware_encoding = v["hardwareEncoding"].as_bool().unwrap_or(true);
        b.thumbnails = v["thumbnails"].as_bool().unwrap_or(true);
        b.refresh_indexes = v["refreshIndexes"].as_bool().unwrap_or(false);
        b.preview_side = n("previewSide", b.preview_side as usize, 800, 3200) as u32;
        b
    }
}

struct Waiter {
    id: u64,
    priority: Priority,
    remote: bool,
    conversion: bool,
    exclusive: Option<String>,
}
impl Waiter {
    fn budget(&self, mut b: Budget) -> Budget {
        if self.exclusive.as_deref() == Some("libreoffice") {
            b.encoder_threads = 1;
        } else {
            b.conversion_memory_mib = b.conversion_memory_mib.min(1536);
        }
        b
    }
}
struct State {
    transfer: Arc<AtomicBool>,
    refresh_power: bool,
    preference: String,
    custom: Budget,
    hw: Hardware,
    mounts: Mounts,
    sampled: Option<Instant>,
    recovering: Option<Instant>,
    constrained: bool,
    active: usize,
    conversions: usize,
    extra_threads: usize,
    reserved_mib: usize,
    exclusive: Vec<String>,
    remote: usize,
    next: u64,
    waiting: VecDeque<Waiter>,
}
impl State {
    fn observe(&mut self, hw: Hardware, now: Instant) {
        let busy = hw.available_mib.is_some_and(|n| n < 1024)
            || hw.memory_pressure.is_some_and(|n| n > 4.)
            || hw.io_pressure.is_some_and(|n| n > 20.)
            || hw.cpu_pressure.is_some_and(|n| n > 50.)
            || hw.load.is_some_and(|n| n > hw.logical as f64 * 1.5)
            || hw.on_battery == Some(true);
        if busy {
            self.constrained = true;
            self.recovering = None;
        } else if self.constrained
            && now.duration_since(*self.recovering.get_or_insert(now)) >= STABILIZE
        {
            self.constrained = false;
            self.recovering = None;
        }
        self.hw = hw;
    }
    fn effective(&self) -> (&str, Budget) {
        let hw = &self.hw;
        let cores = hw
            .logical
            .min(
                hw.cpu_quota
                    .map(|q| q.ceil() as usize)
                    .unwrap_or(usize::MAX),
            )
            .max(1);
        let ram = hw.memory_limit_mib.into_iter().chain(hw.total_mib).min();
        let id = match self.preference.as_str() {
            "light" | "balanced" | "power" | "custom" => self.preference.as_str(),
            _ if cores <= 2 || ram.is_some_and(|r| r <= 4096) => "light",
            _ if cores >= 8 && ram.is_some_and(|r| r >= 8192) => "power",
            _ => "balanced",
        };
        let mut b = if id == "custom" {
            self.custom
        } else {
            Budget::preset(id)
        };
        if id == "power" {
            b.refresh_indexes = self.refresh_power;
        }
        if self.transfer.load(Ordering::Acquire) {
            b.storage = 1;
            b.margin = 0;
            b.refresh_indexes = false;
        }
        // A full raster decoder can use substantially more RAM than its output.
        let memory_workers = hw
            .available_mib
            .map_or(2, |m| (m / 512).clamp(1, 16) as usize);
        b.cpu = b.cpu.min(cores).min(memory_workers);
        if self.constrained {
            b.cpu = 1;
            b.storage = 1;
            b.network = 1;
            b.margin = 0;
            b.batch = b.batch.min(6);
            b.cache = b.cache.min(8);
            b.refresh_indexes = false;
        }
        if self.constrained || self.transfer.load(Ordering::Acquire) {
            b.encoder_threads = 1;
            b.conversion_jobs = 1;
        }
        b.conversion_jobs = b.conversion_jobs.min(b.storage).min(b.cpu);
        let available = hw
            .available_mib
            .map_or(1536, |m| m.saturating_sub(256) as usize);
        b.conversion_memory_mib = b.conversion_memory_mib.min(available.max(128));
        b.conversion_jobs = b
            .conversion_jobs
            .min((available / b.conversion_memory_mib.min(1536)).max(1));
        // Leave a CPU slot for an interactive reader when the profile permits it.
        b.encoder_threads = b
            .encoder_threads
            .min((b.cpu.saturating_sub(1) / b.conversion_jobs).max(1));
        (id, b)
    }
    fn eligible(&self, w: &Waiter, b: Budget) -> bool {
        let b = w.budget(b);
        self.active < b.storage
            && self.active + self.extra_threads < b.cpu
            && (!w.remote || self.remote < b.network)
            && (!w.conversion
                || (self.conversions < b.conversion_jobs
                    && self.active + self.extra_threads + b.encoder_threads <= b.cpu
                    && (self.conversions == 0
                        || self.hw.available_mib.is_some_and(|m| {
                            m >= (self.reserved_mib + b.conversion_memory_mib + 256) as u64
                        }))
                    && !w
                        .exclusive
                        .as_ref()
                        .is_some_and(|id| self.exclusive.contains(id))))
    }
}
pub struct Resources {
    state: Mutex<State>,
    wake: Condvar,
}
impl Default for Resources {
    fn default() -> Self {
        Self {
            state: Mutex::new(State {
                transfer: Default::default(),
                refresh_power: false,
                preference: "auto".into(),
                custom: Budget::preset("balanced"),
                hw: Hardware::default(),
                mounts: Mounts::default(),
                sampled: None,
                recovering: None,
                constrained: false,
                active: 0,
                conversions: 0,
                extra_threads: 0,
                reserved_mib: 0,
                exclusive: Vec::new(),
                remote: 0,
                next: 0,
                waiting: VecDeque::new(),
            }),
            wake: Condvar::new(),
        }
    }
}
pub struct Permit<'a> {
    manager: &'a Resources,
    remote: bool,
    conversion: bool,
    exclusive: Option<String>,
    pub budget: Budget,
}
impl Drop for Permit<'_> {
    fn drop(&mut self) {
        let mut s = self.manager.state.lock().unwrap();
        s.active -= 1;
        if self.conversion {
            s.conversions -= 1;
            s.extra_threads -= self.budget.encoder_threads - 1;
            s.reserved_mib -= self.budget.conversion_memory_mib;
            if let Some(key) = &self.exclusive {
                s.exclusive.retain(|item| item != key);
            }
        }
        if self.remote {
            s.remote -= 1;
        }
        self.manager.wake.notify_all();
    }
}

impl Resources {
    pub(crate) fn watch_transfer(&self, activity: Arc<AtomicBool>) {
        self.state.lock().unwrap().transfer = activity;
    }
    pub fn configure(&self, settings: &Value) {
        let mut s = self.state.lock().unwrap();
        s.preference = settings["performance"]
            .as_str()
            .filter(|id| matches!(*id, "light" | "balanced" | "power" | "custom"))
            .unwrap_or("auto")
            .to_owned();
        s.refresh_power = settings["performanceIndexRefresh"]
            .as_bool()
            .unwrap_or(false);
        s.custom = Budget::custom(&settings["performanceCustom"]);
        self.wake.notify_all();
    }
    fn refresh(&self) {
        let now = Instant::now();
        {
            let mut s = self.state.lock().unwrap();
            if s.sampled
                .is_some_and(|t| now.saturating_duration_since(t) < SAMPLE_INTERVAL)
            {
                return;
            }
            s.sampled = Some(now);
        }
        let hw = linux::sample();
        let mounts = Mounts::read();
        let mut s = self.state.lock().unwrap();
        s.observe(hw, now);
        s.mounts = mounts;
        self.wake.notify_all();
    }
    pub fn budget(&self) -> Budget {
        self.refresh();
        self.state.lock().unwrap().effective().1
    }
    pub(crate) fn defer_refresh(&self) -> bool {
        self.refresh();
        let s = self.state.lock().unwrap();
        !s.effective().1.refresh_indexes
            || s.waiting.iter().any(|w| w.priority < Priority::Background)
    }
    pub(crate) fn defer_semantic_index(&self) -> bool {
        self.refresh();
        let s = self.state.lock().unwrap();
        s.constrained
            || s.transfer.load(Ordering::Acquire)
            || s.waiting.iter().any(|w| w.priority < Priority::Background)
    }
    pub(crate) fn may_refresh_index(&self, root: &Path) -> bool {
        if !self.budget().refresh_indexes {
            return false;
        }
        // Resolve aliases only for a requested automatic refresh. An unknown
        // mount or a remote submount requires an explicit manual scan.
        root.canonicalize()
            .is_ok_and(|p| Mounts::read().local_tree(&p))
    }
    pub fn describe(&self, path: &Path) -> Value {
        self.refresh();
        let s = self.state.lock().unwrap();
        let (id, mut budget) = s.effective();
        let storage = s.mounts.storage(path);
        if matches!(storage, Storage::Hdd | Storage::Remote) {
            budget.margin = 0;
            budget.batch = budget.batch.min(8);
        }
        if storage == Storage::Remote {
            budget.refresh_indexes = false;
        }
        json!({"profile":s.preference,"effective":id,"limited":s.constrained,"hardware":s.hw,"storageType":storage,
               "budget":budget,"active":s.active,"waiting":s.waiting.len()})
    }
    pub fn acquire(
        &self,
        priority: Priority,
        paths: &[&Path],
        cancel: Option<&AtomicBool>,
    ) -> Result<Permit<'_>, String> {
        self.acquire_for(priority, paths, cancel, false, None)
    }

    pub fn acquire_conversion(
        &self,
        paths: &[&Path],
        cancel: &AtomicBool,
    ) -> Result<Permit<'_>, String> {
        self.acquire_converter(paths, cancel, None)
    }

    pub fn acquire_converter(
        &self,
        paths: &[&Path],
        cancel: &AtomicBool,
        exclusive: Option<String>,
    ) -> Result<Permit<'_>, String> {
        self.acquire_for(Priority::Active, paths, Some(cancel), true, exclusive)
    }

    fn acquire_for(
        &self,
        priority: Priority,
        paths: &[&Path],
        cancel: Option<&AtomicBool>,
        conversion: bool,
        exclusive: Option<String>,
    ) -> Result<Permit<'_>, String> {
        self.refresh();
        let mut s = self.state.lock().unwrap();
        let remote = paths.iter().any(|path| s.mounts.remote(path));
        let id = s.next;
        s.next = s.next.wrapping_add(1);
        let mut w = Waiter {
            id,
            priority,
            remote,
            conversion,
            exclusive,
        };
        let mut budget = s.effective().1;
        let higher_waiting = s
            .waiting
            .iter()
            .any(|other| other.priority <= priority && s.eligible(other, budget));
        if !s.eligible(&w, budget) || higher_waiting {
            if s.waiting.len() >= budget.queue {
                return Err("La cola de lecturas está llena. Vuelve a intentarlo.".into());
            }
            s.waiting.push_back(w);
            loop {
                if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                    s.waiting.retain(|item| item.id != id);
                    self.wake.notify_all();
                    return Err("Operación cancelada".into());
                }
                budget = s.effective().1;
                let first = s
                    .waiting
                    .iter()
                    .enumerate()
                    .filter(|(_, w)| s.eligible(w, budget))
                    .min_by_key(|(_, w)| w.priority);
                if let Some((i, next)) = first {
                    if next.id == id {
                        w = s.waiting.remove(i).unwrap();
                        break;
                    }
                }
                s = if cancel.is_some() {
                    self.wake
                        .wait_timeout(s, Duration::from_millis(200))
                        .unwrap()
                        .0
                } else {
                    self.wake.wait(s).unwrap()
                };
            }
        }
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            self.wake.notify_all();
            return Err("Operación cancelada".into());
        }
        let budget = w.budget(budget);
        s.active += 1;
        if conversion {
            s.conversions += 1;
            s.extra_threads += budget.encoder_threads - 1;
            s.reserved_mib += budget.conversion_memory_mib;
            if let Some(key) = &w.exclusive {
                s.exclusive.push(key.clone());
            }
        }
        if w.remote {
            s.remote += 1;
        }
        self.wake.notify_all();
        Ok(Permit {
            manager: self,
            budget,
            exclusive: w.exclusive,
            remote,
            conversion,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn manager() -> Resources {
        let m = Resources::default();
        let mut s = m.state.lock().unwrap();
        s.sampled = Some(Instant::now());
        s.hw = Hardware {
            logical: 12,
            total_mib: Some(16384),
            available_mib: Some(10000),
            ..Default::default()
        };
        drop(s);
        m
    }
    #[test]
    fn compatible_settings_and_custom_limits() {
        let m = manager();
        let path = Path::new("/");
        for id in ["auto", "light", "balanced", "power"] {
            m.configure(&json!({"performance":id}));
            assert_eq!(m.describe(path)["profile"], id);
        }
        m.configure(&json!({"performance":"custom","performanceCustom":{"cpu":200,"queue":0,"cache":0,"margin":0,"thumbnails":false}}));
        let b = m.budget();
        assert_eq!(
            (b.cpu, b.queue, b.cache, b.margin, b.thumbnails),
            (12, 1, 4, 0, false)
        );
        m.configure(&json!({"theme":"dvg"}));
        assert_eq!(m.describe(path)["effective"], "power");
    }
    #[test]
    fn saved_preferences_survive_reopen_and_unknown_profile_defaults_to_auto() {
        use crate::ExplorerCore;
        let dir = tempfile::tempdir().unwrap();
        let open = || {
            ExplorerCore::with_dirs(
                dir.path().into(),
                dir.path().join("config"),
                dir.path().join("cache"),
            )
            .unwrap()
        };
        let first = open();
        let settings = json!({"theme":"dark","iconSize":"xl","performance":"custom","performanceCustom":{"queue":5}});
        first
            .call("saveCfg", json!(["settings", settings]))
            .unwrap();
        let reopened = open();
        assert_eq!(
            reopened.call("loadCfg", json!(["settings", {}])).unwrap(),
            settings
        );
        assert_eq!(
            reopened.resources.describe(dir.path())["budget"]["queue"],
            5
        );
        reopened
            .call(
                "saveCfg",
                json!(["settings",{"theme":"light","performance":"unexpected"}]),
            )
            .unwrap();
        assert_eq!(reopened.resources.describe(dir.path())["profile"], "auto");
    }
    #[test]
    fn conversion_reserves_threads_and_keeps_an_interactive_slot() {
        let manager = manager();
        manager.configure(&json!({"performance":"power"}));
        let cancel = AtomicBool::new(false);
        let running = manager.acquire_conversion(&[], &cancel).unwrap();
        let simultaneous = manager.acquire_conversion(&[], &cancel).unwrap();
        assert_eq!(simultaneous.budget.encoder_threads, 2);
        std::thread::scope(|scope| {
            let queued = scope.spawn(|| manager.acquire_conversion(&[], &cancel).is_err());
            let started = Instant::now();
            while manager.state.lock().unwrap().waiting.is_empty() {
                assert!(started.elapsed() < Duration::from_secs(5));
                std::thread::yield_now();
            }
            let read = manager.acquire(Priority::Active, &[], None).unwrap();
            cancel.store(true, Ordering::Relaxed);
            assert!(queued.join().unwrap());
            drop(read);
        });
        drop(simultaneous);
        drop(running);
        cancel.store(false, Ordering::Relaxed);
        assert!(manager.acquire_conversion(&[], &cancel).is_ok());
    }

    #[test]
    fn device_exclusivity_and_migrated_custom_policy() {
        let manager = manager();
        manager.configure(&json!({"performance":"custom","performanceCustom":{"cpu":6,"storage":4,"conversionJobs":2}}));
        let flag = AtomicBool::new(false);
        let gpu = manager
            .acquire_converter(&[], &flag, Some("gpu".into()))
            .unwrap();
        let state = manager.state.lock().unwrap();
        let slot = Waiter {
            id: 2,
            priority: Priority::Active,
            remote: false,
            conversion: true,
            exclusive: Some("gpu".into()),
        };
        assert!(!state.eligible(&slot, state.effective().1));
        assert!(state.eligible(
            &Waiter {
                exclusive: None,
                ..slot
            },
            state.effective().1
        ));
        assert_eq!(gpu.budget.conversion_memory_mib, 1536);
        drop(state);
        drop(gpu);
        manager.configure(&json!({"performance":"custom","performanceCustom":{"conversionMemoryMib":600,"hardwareEncoding":false,"conversionNice":18}}));
        let office = manager
            .acquire_converter(&[], &flag, Some("libreoffice".into()))
            .unwrap();
        assert_eq!(
            (
                office.budget.conversion_memory_mib,
                office.budget.conversion_nice
            ),
            (600, 18)
        );
        assert!(!office.budget.hardware_encoding);
    }

    #[test]
    fn waiting_for_a_permit_can_be_cancelled_while_another_job_remains_active() {
        use std::thread;
        let m = manager();
        m.configure(&json!({"performance":"light"}));
        let flag = AtomicBool::new(false);
        let _hold = m.acquire(Priority::Active, &[], None).unwrap();
        thread::scope(|scope| {
            let worker = scope.spawn(|| m.acquire(Priority::Background, &[], Some(&flag)).is_err());
            let start = Instant::now();
            while m.state.lock().unwrap().waiting.is_empty() {
                assert!(start.elapsed() < Duration::from_secs(5));
                thread::yield_now();
            }
            flag.store(true, Ordering::Release);
            assert!(worker.join().unwrap());
            assert!(m.state.lock().unwrap().waiting.is_empty());
        });
    }
    #[test]
    fn remote_limit_does_not_keep_an_available_local_slot_idle() {
        let m = manager();
        let remote = Path::new("/nas/a");
        m.state.lock().unwrap().mounts = Mounts::parse("10 1 0:1 / /nas rw - nfs4 host rw");
        m.configure(
            &json!({"performance":"custom","performanceCustom":{"cpu":4,"storage":3,"network":1}}),
        );
        let first = m.acquire(Priority::Active, &[remote], None).unwrap();
        std::thread::scope(|scope| {
            let w = scope.spawn(|| m.acquire(Priority::Active, &[remote], None).unwrap());
            let start = Instant::now();
            while m.state.lock().unwrap().waiting.is_empty() {
                assert!(start.elapsed() < Duration::from_secs(5));
                std::thread::yield_now();
            }
            let local = m
                .acquire(Priority::Background, &[Path::new("/local")], None)
                .unwrap();
            assert_eq!(m.state.lock().unwrap().active, 2);
            drop(local);
            drop(first);
            drop(w.join().unwrap());
        });
    }
    #[test]
    fn pressure_recovers_only_after_stabilization() {
        let m = manager();
        let mut s = m.state.lock().unwrap();
        let now = Instant::now();
        let healthy = s.hw.clone();
        s.observe(
            Hardware {
                available_mib: Some(120),
                ..healthy.clone()
            },
            now,
        );
        assert_eq!(s.effective().1.cpu, 1);
        s.observe(healthy.clone(), now + SAMPLE_INTERVAL);
        assert_eq!(s.effective().1.cpu, 1);
        s.observe(healthy, now + SAMPLE_INTERVAL + STABILIZE);
        assert!(s.effective().1.cpu > 1);
    }
    #[test]
    fn permits_are_bounded_prioritized_and_cancelable() {
        use std::{sync::mpsc, thread};
        let m = manager();
        m.configure(&json!({"performance":"custom","performanceCustom":{"cpu":1,"queue":2}}));
        let hold = m.acquire(Priority::Interactive, &[], None).unwrap();
        thread::scope(|scope| {
            let (tx, rx) = mpsc::channel();
            for (depth, priority) in [(1, Priority::Background), (2, Priority::Interactive)] {
                let tx = tx.clone();
                let mgr = &m;
                scope.spawn(move || {
                    let _p = mgr.acquire(priority, &[], None).unwrap();
                    tx.send(priority).unwrap();
                });
                let start = Instant::now();
                while m.state.lock().unwrap().waiting.len() != depth {
                    assert!(start.elapsed() < Duration::from_secs(5));
                    thread::yield_now();
                }
            }
            assert!(m.acquire(Priority::Active, &[], None).is_err());
            drop(hold);
            assert_eq!(rx.recv().unwrap(), Priority::Interactive);
            assert_eq!(rx.recv().unwrap(), Priority::Background);
        });
        assert!(m
            .acquire(Priority::Active, &[], Some(&AtomicBool::new(true)))
            .is_err());
        assert_eq!(m.state.lock().unwrap().active, 0);
    }
}
