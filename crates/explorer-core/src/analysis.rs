//! On-demand directory tools. Only size candidates are read for duplicate detection.
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs::{self, File, Metadata, OpenOptions},
    io::Read,
    os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

const MAX_ENTRIES: usize = 200_000;
type Inventory = BTreeMap<PathBuf, Metadata>;

fn check(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        Err("Análisis cancelado".into())
    } else {
        Ok(())
    }
}

pub(crate) fn inventory(
    root: &Path,
    mut checkpoint: impl FnMut() -> Result<(), String>,
    mut skipped: Option<&mut usize>,
) -> Result<Inventory, String> {
    let mut entries = Inventory::new();
    let mut pending = vec![PathBuf::new()];
    let mut visited = HashSet::new();
    while let Some(relative) = pending.pop() {
        checkpoint()?;
        let directory = root.join(&relative);
        let fd = OpenOptions::new()
            .read(true)
            .custom_flags(
                (rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::NOFOLLOW).bits() as i32,
            )
            .open(&directory);
        let fd = match fd {
            Ok(fd) => fd,
            Err(_) if skipped.is_some() && !relative.as_os_str().is_empty() => {
                **skipped.as_mut().unwrap() += 1;
                continue;
            }
            Err(e) => return Err(format!("{}: {e}", directory.display())),
        };
        let meta = fd.metadata().map_err(|e| e.to_string())?;
        if !visited.insert((meta.dev(), meta.ino())) {
            if let Some(count) = skipped.as_deref_mut() {
                *count += 1;
                continue;
            }
            return Err(format!("Directorio repetido en {}", directory.display()));
        }
        use std::os::fd::AsRawFd;
        for entry in
            fs::read_dir(format!("/proc/self/fd/{}", fd.as_raw_fd())).map_err(|e| e.to_string())?
        {
            checkpoint()?;
            let entry = entry.map_err(|e| e.to_string())?;
            let key = relative.join(entry.file_name());
            if key.to_str().is_none() {
                return Err("Una ruta no se puede representar en la interfaz UTF-8".into());
            }
            let metadata = match fs::symlink_metadata(entry.path()) {
                Ok(m) => m,
                Err(_) if skipped.is_some() => {
                    **skipped.as_mut().unwrap() += 1;
                    continue;
                }
                Err(e) => return Err(format!("{}: {e}", key.display())),
            };
            if metadata.is_dir() {
                pending.push(key.clone());
            }
            entries.insert(key, metadata);
            if entries.len() > MAX_ENTRIES {
                return Err("Más de 200 000 entradas. Selecciona una subcarpeta.".into());
            }
        }
    }
    Ok(entries)
}

pub(crate) fn regular_file(path: &Path) -> std::io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("Se necesita un archivo regular"));
    }
    Ok(file)
}

fn fingerprint(meta: &Metadata) -> (u64, u64, u64, i64, i64) {
    (
        meta.dev(),
        meta.ino(),
        meta.len(),
        meta.ctime(),
        meta.ctime_nsec(),
    )
}

fn verify_read(path: &Path, file: &File, expected: &Metadata) -> std::io::Result<()> {
    if fingerprint(&file.metadata()?) != fingerprint(expected)
        || fingerprint(&fs::symlink_metadata(path)?) != fingerprint(expected)
    {
        return Err(std::io::Error::other(format!(
            "{} cambió durante la lectura",
            path.display()
        )));
    }
    Ok(())
}

fn hash(
    path: &Path,
    expected: &Metadata,
    cancel: &AtomicBool,
    mut progress: impl FnMut(u64, u64),
) -> Result<String, String> {
    let mut calculate = || -> std::io::Result<String> {
        let mut file = regular_file(path)?;
        let mut digest = Sha256::new();
        let mut buf = [0u8; 65536];
        let mut count = 0u64;
        let mut next_update = std::time::Instant::now();
        loop {
            check(cancel).map_err(std::io::Error::other)?;
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            digest.update(&buf[..n]);
            count += n as u64;
            if std::time::Instant::now() >= next_update {
                progress(count, expected.len());
                next_update = std::time::Instant::now() + std::time::Duration::from_millis(200);
            }
        }
        verify_read(path, &file, expected)?;
        progress(count, expected.len());
        Ok(format!("{:x}", digest.finalize()))
    };
    calculate().map_err(|e| format!("{}: {e}", path.display()))
}

fn storage(root: &Path, entries: &Inventory, cancel: &AtomicBool) -> Result<Value, String> {
    let mut children = BTreeMap::<PathBuf, u64>::new();
    let mut files = Vec::new();
    let mut categories = BTreeMap::<&str, u64>::new();
    let mut seen = HashSet::new();
    for (path, m) in entries {
        check(cancel)?;
        let top = path.iter().next().unwrap();
        let size = children.entry(top.into()).or_default();
        if seen.insert((m.dev(), m.ino())) {
            let bytes = m.blocks().saturating_mul(512);
            *size = size.saturating_add(bytes);
            if m.is_file() {
                files.push((bytes, path));
                let ext = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("")
                    .to_lowercase();
                let category = if path
                    .components()
                    .any(|p| p.as_os_str() == ".cache" || p.as_os_str() == "__pycache__")
                {
                    "Cachés"
                } else if crate::search::is_video(&ext) {
                    "Videos"
                } else if crate::search::is_image(&ext) {
                    "Imágenes"
                } else if matches!(
                    ext.as_str(),
                    "mp3" | "flac" | "ogg" | "opus" | "wav" | "m4a"
                ) {
                    "Audio"
                } else if matches!(ext.as_str(), "zip" | "7z" | "gz" | "xz" | "zst" | "rar") {
                    "Comprimidos"
                } else {
                    "Otros archivos"
                };
                *categories.entry(category).or_default() += bytes;
            }
        }
    }
    files.sort_unstable_by(|a, b| b.cmp(a));
    let mut rows: Vec<_> = children.into_iter().collect();
    rows.sort_by_key(|row| std::cmp::Reverse(row.1));
    check(cancel)?;
    Ok(
        json!({"categories":categories,"children":rows.iter().map(|(p,size)|json!({"path":root.join(p),"size":size,"directory":entries[p].is_dir()})).collect::<Vec<_>>(),
    "largest":files.iter().take(100).map(|(size,p)|json!({"path":root.join(p),"size":size})).collect::<Vec<_>>()}),
    )
}

pub(crate) fn duplicates(
    root: &Path,
    entries: &Inventory,
    cancel: &AtomicBool,
) -> Result<Value, String> {
    let mut sizes = BTreeMap::<u64, Vec<&PathBuf>>::new();
    let mut seen = HashSet::new();
    for (path, m) in entries {
        check(cancel)?;
        if m.is_file() && seen.insert((m.dev(), m.ino())) {
            sizes.entry(m.len()).or_default().push(path);
        }
    }
    let mut groups = Vec::new();
    for (size, paths) in sizes.into_iter().rev().filter(|(_, paths)| paths.len() > 1) {
        let mut hashes = BTreeMap::<String, Vec<&PathBuf>>::new();
        if size <= 2 * SAMPLE_BYTES as u64 {
            for relative in paths {
                let digest = hash(&root.join(relative), &entries[relative], cancel, |_, _| {})?;
                hashes.entry(digest).or_default().push(relative);
            }
        } else {
            let mut samples = BTreeMap::<[u8; 32], Vec<&PathBuf>>::new();
            for relative in paths {
                let sample = sample_hash(&root.join(relative), &entries[relative], cancel)?;
                samples.entry(sample).or_default().push(relative);
            }
            for candidates in samples.into_values().filter(|paths| paths.len() > 1) {
                for relative in candidates {
                    let digest = hash(&root.join(relative), &entries[relative], cancel, |_, _| {})?;
                    hashes.entry(digest).or_default().push(relative);
                }
            }
        }
        for (digest, paths) in hashes.into_iter().filter(|(_, paths)| paths.len() > 1) {
            let mut verified: Vec<Vec<&PathBuf>> = Vec::new();
            for relative in paths {
                let mut found = false;
                for group in &mut verified {
                    let reference = group[0];
                    if same_contents(
                        (&root.join(reference), &entries[reference]),
                        (&root.join(relative), &entries[relative]),
                        cancel,
                    )? {
                        group.push(relative);
                        found = true;
                        break;
                    }
                }
                if !found {
                    verified.push(vec![relative]);
                }
            }
            for group in verified.into_iter().filter(|group| group.len() > 1) {
                groups.push(json!({"hash":digest,"size":size,
                    "paths":group.iter().map(|path| root.join(path)).collect::<Vec<_>>()}));
            }
        }
    }
    Ok(json!({"groups":groups}))
}

const SAMPLE_BYTES: usize = 64 * 1024;

fn sample_hash(path: &Path, expected: &Metadata, cancel: &AtomicBool) -> Result<[u8; 32], String> {
    let read = || -> std::io::Result<_> {
        let file = regular_file(path)?;
        let mut digest = Sha256::new();
        let mut buffer = [0; SAMPLE_BYTES];
        for offset in [0, expected.len() - SAMPLE_BYTES as u64] {
            check(cancel).map_err(std::io::Error::other)?;
            file.read_exact_at(&mut buffer, offset)?;
            digest.update(buffer);
        }
        verify_read(path, &file, expected)?;
        Ok(digest.finalize().into())
    };
    read().map_err(|error| format!("{}: {error}", path.display()))
}

fn same_contents(
    (left, left_meta): (&Path, &Metadata),
    (right, right_meta): (&Path, &Metadata),
    cancel: &AtomicBool,
) -> Result<bool, String> {
    let compare = || -> std::io::Result<_> {
        let a = regular_file(left)?;
        let b = regular_file(right)?;
        let mut left_sample = [0; SAMPLE_BYTES];
        let mut right_sample = [0; SAMPLE_BYTES];
        let mut equal = true;
        let mut offset = 0;
        while offset < left_meta.len() {
            check(cancel).map_err(std::io::Error::other)?;
            let bytes = (left_meta.len() - offset).min(SAMPLE_BYTES as u64) as usize;
            a.read_exact_at(&mut left_sample[..bytes], offset)?;
            b.read_exact_at(&mut right_sample[..bytes], offset)?;
            if left_sample[..bytes] != right_sample[..bytes] {
                equal = false;
                break;
            }
            offset += bytes as u64;
        }
        verify_read(left, &a, left_meta)?;
        verify_read(right, &b, right_meta)?;
        Ok(equal)
    };
    compare().map_err(|error| format!("{} / {}: {error}", left.display(), right.display()))
}

fn compare(
    left: &Path,
    right: &Path,
    a: &Inventory,
    b: &Inventory,
    cancel: &AtomicBool,
) -> Result<Value, String> {
    let mut rows = Vec::new();
    for p in a.keys().chain(b.keys()).collect::<BTreeSet<_>>() {
        check(cancel)?;
        let state = match (a.get(p), b.get(p)) {
            (Some(x), Some(y)) if x.is_dir() && y.is_dir() => continue,
            (Some(x), Some(y)) if x.is_file() && y.is_file() => {
                if x.len() == y.len()
                    && hash(&left.join(p), x, cancel, |_, _| {})?
                        == hash(&right.join(p), y, cancel, |_, _| {})?
                {
                    "equal"
                } else {
                    "changed"
                }
            }
            (Some(x), Some(y)) if x.is_symlink() && y.is_symlink() => {
                if fs::read_link(left.join(p)).map_err(|e| e.to_string())?
                    == fs::read_link(right.join(p)).map_err(|e| e.to_string())?
                {
                    "equal"
                } else {
                    "changed"
                }
            }
            (Some(_), None) => "left",
            (None, Some(_)) => "right",
            _ => "type",
        };
        rows.push(json!({"path":p,"state":state,
            "leftFile":a.get(p).is_some_and(|meta|meta.is_file()),
            "rightFile":b.get(p).is_some_and(|meta|meta.is_file())}));
    }
    Ok(json!({"rows":rows}))
}

pub fn run(
    mode: &str,
    root: &Path,
    other: Option<&Path>,
    cancel: &AtomicBool,
) -> Result<Value, String> {
    run_with_progress(mode, root, other, cancel, |_, _| {})
}

pub fn run_with_progress(
    mode: &str,
    root: &Path,
    other: Option<&Path>,
    cancel: &AtomicBool,
    progress: impl FnMut(u64, u64),
) -> Result<Value, String> {
    if !root.is_absolute() {
        return Err("Selecciona una ruta absoluta".into());
    }
    if mode == "hash" {
        let m = fs::symlink_metadata(root).map_err(|e| e.to_string())?;
        return Ok(json!({"hash":hash(root,&m,cancel,progress)?}));
    }
    let mut skipped = 0;
    let entries = inventory(
        root,
        || check(cancel),
        (mode == "storage").then_some(&mut skipped),
    )?;
    match mode {
        "storage" => {
            let mut result = storage(root, &entries, cancel)?;
            result["skipped"] = json!(skipped);
            Ok(result)
        }
        "duplicates" => duplicates(root, &entries, cancel),
        "compare" => {
            let right = other
                .filter(|p| p.is_absolute())
                .ok_or("Selecciona la segunda carpeta")?;
            compare(
                root,
                right,
                &entries,
                &inventory(right, || check(cancel), None)?,
                cancel,
            )
        }
        _ => Err("Análisis desconocido".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn duplicates_verify_the_middle_after_the_size_and_sample_prefilter() {
        let dir = tempfile::tempdir().unwrap();
        let baseline = vec![31; 3 * SAMPLE_BYTES];
        let mut different = baseline.clone();
        different[SAMPLE_BYTES] = 42;
        for (name, bytes) in [("a", &baseline), ("b", &baseline), ("c", &different)] {
            fs::write(dir.path().join(name), bytes).unwrap();
        }
        let result = run("duplicates", dir.path(), None, &AtomicBool::new(false)).unwrap();
        let groups = result["groups"].as_array().unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(
            groups[0]["paths"],
            json!([dir.path().join("a"), dir.path().join("b")])
        );
    }

    #[test]
    fn compare_content_and_link_targets_and_deduplicate_hardlinks() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let flag = AtomicBool::new(false);
        for (name, content) in [("same", "1"), ("changed", "2"), ("alias", "1")] {
            fs::write(a.path().join(name), content).unwrap();
        }
        for (name, content) in [("same", "1"), ("changed", "3"), ("right", "4")] {
            fs::write(b.path().join(name), content).unwrap();
        }
        fs::hard_link(a.path().join("same"), a.path().join("hard")).unwrap();
        std::os::unix::fs::symlink(b.path(), a.path().join("link")).unwrap();
        std::os::unix::fs::symlink(a.path(), b.path().join("link")).unwrap();
        let comparison = run("compare", a.path(), Some(b.path()), &flag).unwrap();
        let rows = comparison["rows"].as_array().unwrap();
        for (name, state) in [
            ("same", "equal"),
            ("changed", "changed"),
            ("link", "changed"),
            ("alias", "left"),
            ("right", "right"),
        ] {
            assert!(rows
                .iter()
                .any(|r| r["path"] == name && r["state"] == state));
        }
        let duplicates = run("duplicates", a.path(), None, &flag).unwrap();
        assert_eq!(duplicates["groups"].as_array().unwrap().len(), 1);
        assert_eq!(
            duplicates["groups"][0]["paths"].as_array().unwrap().len(),
            2
        );
        let disk = run("storage", a.path(), None, &flag).unwrap();
        assert_eq!(disk["largest"].as_array().unwrap().len(), 3);
        flag.store(true, Ordering::Relaxed);
        assert!(run("storage", a.path(), None, &flag).is_err());
    }
}
