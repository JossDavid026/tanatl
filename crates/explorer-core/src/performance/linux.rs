//! Linux observations used on demand. Missing kernel counters stay unknown.
use serde::Serialize;
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Hardware {
    pub logical: usize,
    pub physical: Option<usize>,
    pub cpu_quota: Option<f64>,
    pub total_mib: Option<u64>,
    pub available_mib: Option<u64>,
    pub memory_limit_mib: Option<u64>,
    pub load: Option<f64>,
    pub cpu_pressure: Option<f64>,
    pub memory_pressure: Option<f64>,
    pub io_pressure: Option<f64>,
    pub on_battery: Option<bool>,
    pub ac_online: Option<bool>,
    pub battery_percent: Option<u64>,
}
fn read(path: impl AsRef<Path>) -> Option<String> {
    fs::read_to_string(path).ok()
}
fn number(path: impl AsRef<Path>) -> Option<u64> {
    read(path)?.trim().parse().ok()
}
fn minimum<T: PartialOrd + Copy>(value: &mut Option<T>, next: T) {
    if value.is_none_or(|old| next < old) {
        *value = Some(next);
    }
}
fn meminfo(text: &str, name: &str) -> Option<u64> {
    text.lines()
        .find_map(|line| line.strip_prefix(name))?
        .split_whitespace()
        .next()?
        .parse::<u64>()
        .ok()
        .map(|kb| kb / 1024)
}
fn psi(text: &str) -> Option<f64> {
    text.lines()
        .find(|s| s.starts_with("some "))?
        .split_whitespace()
        .find_map(|s| s.strip_prefix("avg10="))?
        .parse()
        .ok()
}

fn apply_cgroups(hw: &mut Hardware, leaf: &Path, root: &Path) {
    for dir in leaf.ancestors().take_while(|p| p.starts_with(root)) {
        if let Some(limit) = number(dir.join("memory.max")) {
            minimum(&mut hw.memory_limit_mib, limit >> 20);
            if let Some(used) = number(dir.join("memory.current")) {
                minimum(&mut hw.available_mib, limit.saturating_sub(used) >> 20);
            }
        }
        if let Some(raw) = read(dir.join("cpu.max")) {
            let mut parts = raw.split_whitespace();
            if let (Some(q), Some(p)) = (
                parts.next().and_then(|n| n.parse::<u64>().ok()),
                parts.next().and_then(|n| n.parse::<u64>().ok()),
            ) {
                if p > 0 {
                    minimum(&mut hw.cpu_quota, q as f64 / p as f64);
                }
            }
        }
    }
    for (name, field) in [
        ("cpu.pressure", &mut hw.cpu_pressure),
        ("memory.pressure", &mut hw.memory_pressure),
        ("io.pressure", &mut hw.io_pressure),
    ] {
        if let Some(local) = read(leaf.join(name)).as_deref().and_then(psi) {
            *field = Some(local.max(field.unwrap_or(0.0)));
        }
    }
}
fn cores() -> Option<usize> {
    let status = read("/proc/self/status")?;
    let allowed = status
        .lines()
        .find_map(|s| s.strip_prefix("Cpus_allowed_list:"))?;
    let ranges: Vec<_> = allowed
        .trim()
        .split(',')
        .filter_map(|s| {
            let (a, b) = s.split_once('-').unwrap_or((s, s));
            Some(a.parse::<usize>().ok()?..=b.parse::<usize>().ok()?)
        })
        .collect();
    let mut ids = HashSet::new();
    for cpu in read("/proc/cpuinfo")?.split("\n\n") {
        let field = |key: &str| {
            cpu.lines()
                .filter_map(|s| s.split_once(':'))
                .find(|(k, _)| k.trim() == key)
                .and_then(|(_, v)| v.trim().parse::<usize>().ok())
        };
        if field("processor").is_some_and(|id| ranges.iter().any(|r| r.contains(&id))) {
            ids.insert((field("physical id")?, field("core id")?));
        }
    }
    (!ids.is_empty()).then_some(ids.len())
}
pub fn sample() -> Hardware {
    let mem = read("/proc/meminfo").unwrap_or_default();
    let mut hw = Hardware {
        logical: std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1),
        physical: cores(),
        total_mib: meminfo(&mem, "MemTotal:"),
        available_mib: meminfo(&mem, "MemAvailable:"),
        load: read("/proc/loadavg").and_then(|s| s.split_whitespace().next()?.parse().ok()),
        cpu_pressure: read("/proc/pressure/cpu").as_deref().and_then(psi),
        memory_pressure: read("/proc/pressure/memory").as_deref().and_then(psi),
        io_pressure: read("/proc/pressure/io").as_deref().and_then(psi),
        ..Default::default()
    };
    let root = Path::new("/sys/fs/cgroup");
    if let Some(group) = read("/proc/self/cgroup").and_then(|s| {
        s.lines()
            .find_map(|l| l.strip_prefix("0::"))
            .map(str::to_owned)
    }) {
        let path = Path::new(&group);
        if !path
            .components()
            .any(|c| c == std::path::Component::ParentDir)
        {
            let leaf = root.join(group.trim_start_matches('/'));
            apply_cgroups(&mut hw, if leaf.is_dir() { &leaf } else { root }, root);
        }
    }
    if let Ok(entries) = fs::read_dir("/sys/class/power_supply") {
        for entry in entries.flatten() {
            let p = entry.path();
            match read(p.join("type")).as_deref().map(str::trim) {
                Some("Battery") => {
                    match read(p.join("status")).as_deref().map(str::trim) {
                        Some("Discharging") => hw.on_battery = Some(true),
                        Some("Charging" | "Full" | "Not charging") => {
                            hw.on_battery.get_or_insert(false);
                        }
                        _ => (),
                    }
                    if let Some(n) = number(p.join("capacity")) {
                        minimum(&mut hw.battery_percent, n.min(100));
                    }
                }
                Some("Mains" | "USB" | "USB_C" | "USB_PD") => {
                    if let Some(n) = number(p.join("online")) {
                        hw.ac_online = Some(hw.ac_online.unwrap_or(false) || n == 1);
                    }
                }
                _ => (),
            }
        }
    }
    hw
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Storage {
    Unknown,
    Remote,
    Ssd,
    Nvme,
    Hdd,
}
struct Mount {
    path: PathBuf,
    storage: Storage,
    kind: String,
}
fn block_storage(path: &Path) -> Storage {
    let Ok(dev) = fs::canonicalize(path) else {
        return Storage::Unknown;
    };
    if dev.starts_with("/sys/devices/virtual") {
        return Storage::Unknown;
    }
    match dev
        .ancestors()
        .find_map(|p| number(p.join("queue/rotational")))
    {
        Some(0) if dev.components().any(|c| c.as_os_str() == "nvme") => Storage::Nvme,
        Some(0) => Storage::Ssd,
        Some(1) => Storage::Hdd,
        _ => Storage::Unknown,
    }
}

fn device_storage(device: &str, kind: &str, source: &str) -> Storage {
    if !device.starts_with("0:") {
        return block_storage(&Path::new("/sys/dev/block").join(device));
    }
    if kind != "btrfs" || !source.starts_with("/dev/") {
        return Storage::Unknown;
    }
    // The mount id of a Btrfs subvolume is virtual. Check every member of
    // the matching filesystem before attributing a storage class to it.
    let Some(node) = fs::canonicalize(source).ok() else {
        return Storage::Unknown;
    };
    let Some(name) = node.file_name() else {
        return Storage::Unknown;
    };
    let Ok(volumes) = fs::read_dir("/sys/fs/btrfs") else {
        return Storage::Unknown;
    };
    for volume in volumes.flatten() {
        let dir = volume.path().join("devices");
        if !dir.join(name).exists() {
            continue;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return Storage::Unknown;
        };
        let mut storage = None;
        for entry in entries {
            let Ok(entry) = entry else {
                return Storage::Unknown;
            };
            let current = block_storage(&entry.path());
            if storage.is_some_and(|other| other != current) {
                return Storage::Unknown;
            }
            storage = Some(current);
        }
        return storage.unwrap_or(Storage::Unknown);
    }
    Storage::Unknown
}

#[derive(Default)]
pub struct Mounts(Vec<Mount>);
impl Mounts {
    pub fn read() -> Self {
        Self::parse(&read("/proc/self/mountinfo").unwrap_or_default())
    }
    pub(super) fn parse(text: &str) -> Self {
        let mut devices = std::collections::HashMap::new();
        let mut mounts: Vec<_> = text
            .lines()
            .filter_map(|line| {
                let (left, right) = line.split_once(" - ")?;
                let mut fields = left.split_whitespace().skip(2);
                let device = fields.next()?;
                let path = fields
                    .nth(1)?
                    .replace("\\040", " ")
                    .replace("\\011", "\t")
                    .replace("\\012", "\n")
                    .replace("\\134", "\\");
                let mut right = right.split_whitespace();
                let kind = right.next()?;
                let source = right.next()?;
                let storage = *devices
                    .entry((device, kind, source))
                    .or_insert_with(|| device_storage(device, kind, source));
                Some(Mount {
                    path: path.into(),
                    storage,
                    kind: kind.into(),
                })
            })
            .collect();
        mounts.sort_by_key(|m| std::cmp::Reverse(m.path.as_os_str().len()));
        Self(mounts)
    }
    fn mount(&self, path: &Path) -> Option<&Mount> {
        self.0.iter().find(|m| path.starts_with(&m.path))
    }
    pub fn remote(&self, path: &Path) -> bool {
        self.mount(path).is_some_and(|m| {
            matches!(
                m.kind.as_str(),
                "nfs"
                    | "nfs4"
                    | "cifs"
                    | "smb3"
                    | "fuse.sshfs"
                    | "fuse.gvfsd-fuse"
                    | "fuse.rclone"
                    | "davfs"
                    | "fuse.davfs"
            )
        })
    }
    pub(super) fn local_tree(&self, path: &Path) -> bool {
        let local = |m: &Mount| {
            matches!(
                m.kind.as_str(),
                "ext2"
                    | "ext3"
                    | "ext4"
                    | "btrfs"
                    | "xfs"
                    | "f2fs"
                    | "bcachefs"
                    | "zfs"
                    | "tmpfs"
                    | "vfat"
                    | "exfat"
                    | "ntfs3"
            )
        };
        self.mount(path).is_some_and(local)
            && !self.0.iter().any(|m| m.path.starts_with(path) && !local(m))
    }
    pub fn storage(&self, path: &Path) -> Storage {
        if self.remote(path) {
            return Storage::Remote;
        }
        self.mount(path).map_or(Storage::Unknown, |m| m.storage)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn enclosing_cgroup_caps_available_memory_and_cpu() {
        let root = tempfile::tempdir().unwrap();
        let leaf = root.path().join("child");
        fs::create_dir(&leaf).unwrap();
        fs::write(root.path().join("memory.max"), (1024u64 << 20).to_string()).unwrap();
        fs::write(
            root.path().join("memory.current"),
            (900u64 << 20).to_string(),
        )
        .unwrap();
        fs::write(root.path().join("cpu.max"), "50000 100000").unwrap();
        fs::write(leaf.join("cpu.max"), "max 100000").unwrap();
        let mut hw = Hardware {
            available_mib: Some(4000),
            ..Default::default()
        };
        apply_cgroups(&mut hw, &leaf, root.path());
        assert_eq!(hw.cpu_quota, Some(0.5));
        assert_eq!(hw.available_mib, Some(124));
        assert_eq!(psi("some avg10=13.40 avg60=0.00"), Some(13.4));
    }
    #[test]
    fn remote_classification_uses_most_specific_mount_and_component_boundaries() {
        let m=Mounts::parse("1 0 0:5 / / rw - ext4 /dev/foo rw\n2 1 0:6 / /Mi\\040NAS rw - nfs4 nas rw\n3 2 0:7 / /Mi\\040NAS/local rw - tmpfs tmpfs rw");
        assert!(m.remote(Path::new("/Mi NAS/file")));
        assert!(!m.remote(Path::new("/Mi NAS/local/file")));
        assert!(!m.remote(Path::new("/Mi NAS 2")));
        assert!(!m.local_tree(Path::new("/")));
        assert!(!m.local_tree(Path::new("/Mi NAS")));
        assert!(m.local_tree(Path::new("/Mi NAS/local")));
        assert!(m.local_tree(Path::new("/ordinary")));
    }
}
