//! Cancellable filesystem search. Event names are suffixes; the desktop shell adds
//! the requesting window and search ID before forwarding them to a renderer.
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    fs,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

const MAX_SCANNED: usize = 1_000_000;
const MAX_PENDING_DIRECTORIES: usize = 50_000;

pub fn is_image(ext: &str) -> bool {
    matches!(
        ext,
        "jpg"
            | "jpeg"
            | "png"
            | "gif"
            | "webp"
            | "bmp"
            | "ico"
            | "tif"
            | "tiff"
            | "svg"
            | "avif"
            | "heic"
            | "heif"
    )
}

pub fn is_video(ext: &str) -> bool {
    matches!(
        ext,
        "mp4"
            | "mkv"
            | "webm"
            | "mov"
            | "avi"
            | "m4v"
            | "wmv"
            | "flv"
            | "mpeg"
            | "mpg"
            | "3gp"
            | "ts"
    )
}

/// A whole-name glob when `*` or `?` is present, otherwise a substring match.
/// Both inputs are Unicode-lowercased by the caller. This avoids regular
/// expression injection and treats punctuation literally.
fn matches_name(name: &str, query: &str, glob: bool) -> bool {
    if !glob {
        return name.contains(query);
    }
    let name: Vec<char> = name.chars().collect();
    let pattern: Vec<char> = query.chars().collect();
    let (mut n, mut p, mut star, mut retry) = (0, 0, None, 0);
    while n < name.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == name[n]) {
            n += 1;
            p += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some(p);
            p += 1;
            retry = n;
        } else if let Some(s) = star {
            retry += 1;
            n = retry;
            p = s + 1;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == '*' {
        p += 1;
    }
    p == pattern.len()
}

/// Breadth-first search. `max_depth == 0` searches root entries only. Symlinks
/// may match as entries, but are never followed, including a symlink root.
/// Cancellation still emits any pending results and a final `done` event.
pub fn search(
    root: &Path,
    query: &str,
    max_results: usize,
    max_depth: usize,
    cancel: &AtomicBool,
    emit: impl FnMut(&str, Value),
) -> Result<(), String> {
    search_filtered(
        root,
        query,
        max_results,
        max_depth,
        &Filters::default(),
        cancel,
        emit,
    )
}

#[derive(serde::Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct Filters {
    tag: String,
    extension: String,
    min_bytes: Option<u64>,
    max_bytes: Option<u64>,
    after_ms: Option<i64>,
    before_ms: Option<i64>,
    content: String,
}

impl Filters {
    fn matches(&self, path: &Path, kind: fs::FileType, cancel: &AtomicBool) -> bool {
        if !self.tag.is_empty() {
            let mut buf = [0; 256];
            let Ok(n) = rustix::fs::lgetxattr(path, "user.tanatl.tag", &mut buf[..]) else {
                return false;
            };
            if &buf[..n] != self.tag.as_bytes() {
                return false;
            }
        }
        if !self.extension.is_empty()
            && !path.extension().is_some_and(|e| {
                e.to_string_lossy().to_lowercase()
                    == self.extension.trim_start_matches('.').to_lowercase()
            })
        {
            return false;
        }
        if self.min_bytes.is_some()
            || self.max_bytes.is_some()
            || self.after_ms.is_some()
            || self.before_ms.is_some()
        {
            let Ok(m) = fs::symlink_metadata(path) else {
                return false;
            };
            if (self.min_bytes.is_some() || self.max_bytes.is_some()) && !m.is_file() {
                return false;
            }
            if self.min_bytes.is_some_and(|n| m.len() < n)
                || self.max_bytes.is_some_and(|n| m.len() > n)
            {
                return false;
            }
            if self.after_ms.is_some() || self.before_ms.is_some() {
                let Ok(time) = m.modified() else { return false };
                let ms = chrono::DateTime::<chrono::Utc>::from(time).timestamp_millis();
                if self.after_ms.is_some_and(|n| ms < n) || self.before_ms.is_some_and(|n| ms >= n)
                {
                    return false;
                }
            }
        }
        if self.content.is_empty() {
            return true;
        }
        if !kind.is_file() {
            return false;
        }
        use std::io::Read;
        let Ok(mut f) = crate::analysis::regular_file(path) else {
            return false;
        };
        let needle = self.content.as_bytes();
        let mut buf = vec![0; 65536 + needle.len()];
        let mut carry = 0;
        while !cancel.load(Ordering::Relaxed) {
            let Ok(n) = f.read(&mut buf[carry..]) else {
                return false;
            };
            if n == 0 || buf[carry..carry + n].contains(&0) {
                return false;
            }
            let used = carry + n;
            if memchr::memmem::find(&buf[..used], needle).is_some() {
                return true;
            }
            carry = (needle.len() - 1).min(used);
            buf.copy_within(used - carry..used, 0);
        }
        false
    }
}

pub fn search_filtered(
    root: &Path,
    query: &str,
    max_results: usize,
    max_depth: usize,
    filters: &Filters,
    cancel: &AtomicBool,
    mut emit: impl FnMut(&str, Value),
) -> Result<(), String> {
    if filters.content.len() > 4096 {
        return Err("El texto de búsqueda supera los 4096 bytes".into());
    }
    let query = query.trim().to_lowercase();
    if query.len() > 4096 {
        return Err("La consulta de búsqueda supera los 4096 bytes".into());
    }
    if query.is_empty() || cancel.load(Ordering::Relaxed) {
        emit(
            "done",
            json!({"count":0,"scanned":0,"capped":false,"cancelled":cancel.load(Ordering::Relaxed)}),
        );
        return Ok(());
    }
    let root_meta = fs::symlink_metadata(root)
        .map_err(|e| format!("No se pudo buscar en {}: {e}", root.display()))?;
    if !root_meta.is_dir() {
        return Err("La búsqueda debe comenzar en un directorio sin enlace simbólico".into());
    }
    // Opening the root must fail visibly; inaccessible descendants are skipped.
    fs::read_dir(root).map_err(|e| format!("No se pudo buscar en {}: {e}", root.display()))?;
    let glob = query.contains(['*', '?']);
    let limit = max_results.min(50_000);
    let depth_limit = max_depth.min(64);
    let mut queue = VecDeque::from([(root.to_path_buf(), 0_usize)]);
    let (mut count, mut scanned, mut capped) = (0, 0, limit == 0);
    let mut batch = Vec::with_capacity(40);
    let mut last_flush = Instant::now();
    let mut last_progress = Instant::now();
    'walk: while !capped {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let Some((dir, depth)) = queue.pop_front() else {
            break;
        };
        if !fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
            continue;
        }
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        for entry in entries {
            if cancel.load(Ordering::Relaxed) {
                break 'walk;
            }
            let Ok(entry) = entry else { continue };
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            scanned += 1;
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if matches_name(&name.to_lowercase(), &query, glob)
                && filters.matches(&path, kind, cancel)
            {
                let ext = path
                    .extension()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_lowercase();
                batch.push(json!({"name":name,"path":path,"dir":dir,
                    "isDirectory":kind.is_dir(),"isImage":!kind.is_dir() && is_image(&ext),
                    "isVideo":!kind.is_dir() && is_video(&ext),"ext":ext}));
                count += 1;
            }
            if kind.is_dir() && depth < depth_limit {
                if queue.len() >= MAX_PENDING_DIRECTORIES {
                    capped = true;
                } else {
                    queue.push_back((path, depth + 1));
                }
            }
            if !batch.is_empty()
                && (batch.len() >= 40 || last_flush.elapsed() >= Duration::from_millis(120))
            {
                emit("result", json!({"items":std::mem::take(&mut batch)}));
                last_flush = Instant::now();
            }
            if last_progress.elapsed() >= Duration::from_millis(120) {
                emit(
                    "progress",
                    json!({"scanned":scanned,"count":count,"current":dir}),
                );
                last_progress = Instant::now();
            }
            if count >= limit || scanned >= MAX_SCANNED || capped {
                capped = true;
                break 'walk;
            }
        }
    }
    if !batch.is_empty() {
        emit("result", json!({"items":batch}));
    }
    emit("progress", json!({"scanned":scanned,"count":count}));
    emit(
        "done",
        json!({"count":count,"scanned":scanned,"capped":capped,"cancelled":cancel.load(Ordering::Relaxed)}),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn run(root: &Path, query: &str, max_results: usize, depth: usize) -> (Vec<Value>, Value) {
        let mut items = vec![];
        let mut done = Value::Null;
        search(
            root,
            query,
            max_results,
            depth,
            &AtomicBool::new(false),
            |event, value| {
                if event == "result" {
                    items.extend(value["items"].as_array().unwrap().clone());
                }
                if event == "done" {
                    done = value;
                }
            },
        )
        .unwrap();
        (items, done)
    }

    #[test]
    fn glob_is_literal_unicode_and_case_insensitive() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("Árbol[1].JPG"), b"x").unwrap();
        fs::write(dir.path().join("Arbol2.png"), b"x").unwrap();
        assert_eq!(run(dir.path(), "árbol[?].*", 50, 0).0.len(), 1);
        assert_eq!(run(dir.path(), "BOL", 50, 0).0.len(), 2);
        assert_eq!(run(dir.path(), "*.jpg", 50, 0).0[0]["isImage"], true);
    }

    #[test]
    fn depth_hidden_files_and_result_limit() {
        let dir = tempdir().unwrap();
        fs::create_dir_all(dir.path().join("child/grandchild")).unwrap();
        fs::create_dir(dir.path().join(".secret")).unwrap();
        for p in [
            "a.txt",
            "child/b.txt",
            "child/grandchild/c.txt",
            ".secret/d.txt",
            ".hidden.txt",
        ] {
            fs::write(dir.path().join(p), b"x").unwrap();
        }
        assert_eq!(run(dir.path(), "*.txt", 50, 0).0.len(), 1);
        assert_eq!(run(dir.path(), "*.txt", 50, 1).0.len(), 2);
        assert_eq!(run(dir.path(), "*.txt", 50, 9).0.len(), 3);
        let (items, done) = run(dir.path(), "*.txt", 2, 9);
        assert_eq!(items.len(), 2);
        assert_eq!(done["capped"], true);
    }

    #[test]
    fn cancellation_during_streaming_stops_walk() {
        let dir = tempdir().unwrap();
        for i in 0..100 {
            fs::write(dir.path().join(format!("{i}.txt")), b"x").unwrap();
        }
        let cancel = AtomicBool::new(false);
        let mut done = Value::Null;
        search(dir.path(), "*", 1000, 8, &cancel, |event, value| {
            if event == "result" {
                cancel.store(true, Ordering::Relaxed);
            }
            if event == "done" {
                done = value;
            }
        })
        .unwrap();
        assert_eq!(done["count"], 40);
        assert_eq!(done["cancelled"], true);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_directories_are_not_traversed() {
        let dir = tempdir().unwrap();
        let outside = tempdir().unwrap();
        fs::write(outside.path().join("secret.txt"), b"x").unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("shortcut")).unwrap();
        std::os::unix::fs::symlink(dir.path(), dir.path().join("loop")).unwrap();
        assert!(run(dir.path(), "secret", 100, 16).0.is_empty());
        assert!(search(
            &dir.path().join("shortcut"),
            "*",
            100,
            16,
            &AtomicBool::new(false),
            |_, _| {}
        )
        .is_err());
    }
}
