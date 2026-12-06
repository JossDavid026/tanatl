//! Sample locally visible writers for one bounded batch. No background polling.
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{self, Read},
    os::unix::fs::MetadataExt,
    path::Path,
    time::{Duration, Instant},
};
type Key = (u64, u64);
pub(super) struct Writers {
    pub(super) open: HashSet<Key>,
    pub(super) truncated: bool,
}
pub(super) fn inspect(
    targets: &HashSet<Key>,
    mut check: impl FnMut() -> io::Result<()>,
) -> io::Result<Writers> {
    let mut result = Writers {
        open: HashSet::new(),
        truncated: false,
    };
    if targets.is_empty() {
        return Ok(result);
    }
    let uid = rustix::process::geteuid().as_raw();
    let started = Instant::now();
    let mut descriptors = 0usize;
    for entry in fs::read_dir("/proc")? {
        check()?;
        let Ok(process) = entry else {
            continue;
        };
        if !process
            .file_name()
            .as_encoded_bytes()
            .iter()
            .all(u8::is_ascii_digit)
            || !process.metadata().is_ok_and(|m| m.uid() == uid)
        {
            continue;
        }
        let base = process.path();
        let Ok(fds) = fs::read_dir(base.join("fd")) else {
            continue;
        };
        for fd in fds.flatten() {
            descriptors += 1;
            if descriptors.is_multiple_of(64) {
                check()?;
                if started.elapsed() > Duration::from_millis(350) || descriptors >= 32768 {
                    result.truncated = true;
                    return Ok(result);
                }
            }
            let Ok(m) = fs::metadata(fd.path()) else {
                continue;
            };
            let key = (m.dev(), m.ino());
            if !targets.contains(&key) || result.open.contains(&key) {
                continue;
            }
            let mut info = String::new();
            let path = base.join("fdinfo").join(fd.file_name());
            if File::open(path)
                .and_then(|f| f.take(4096).read_to_string(&mut info))
                .is_ok()
                && info
                    .lines()
                    .find_map(|line| {
                        u32::from_str_radix(line.strip_prefix("flags:")?.trim(), 8).ok()
                    })
                    .is_some_and(|flags| flags & 3 != 0)
                && fs::metadata(fd.path()).is_ok_and(|now| (now.dev(), now.ino()) == key)
            {
                result.open.insert(key);
                if result.open.len() == targets.len() {
                    return Ok(result);
                }
            }
        }
    }
    Ok(result)
}
pub(crate) fn check_retirement(path: &Path) -> io::Result<()> {
    let m = fs::symlink_metadata(path)?;
    let key = (m.dev(), m.ino());
    let result = inspect(&HashSet::from([key]), || Ok(()))?;
    if result.truncated || result.open.contains(&key) {
        return Err(io::Error::other(
            "No se pudo descartar una escritura activa. Se conserva el origen",
        ));
    }
    Ok(())
}
