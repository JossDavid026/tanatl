//! Cancellable filesystem search. Event names are suffixes; the desktop shell adds
//! the requesting window and search ID before forwarding them to a renderer.
use serde_json::{json, Value};
use std::{
    collections::{HashSet, VecDeque},
    fs,
    io::Read,
    path::{Component, Path, PathBuf},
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

#[derive(Clone, Copy, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
enum EntryType {
    #[default]
    Any,
    File,
    Directory,
    Image,
    Video,
    Document,
    Other,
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
    entry_type: EntryType,
    include_hidden: bool,
    regex: bool,
    extra_roots: Vec<PathBuf>,
    exclude_directories: Vec<PathBuf>,
    read_limit_mib: Option<u64>,
    file_limit_mib: Option<u64>,
}

fn normalized_absolute(path: &Path) -> bool {
    path.is_absolute() && !path.components().any(|p| p == Component::ParentDir)
}

impl Filters {
    pub fn roots(&self, root: &Path) -> Result<Vec<PathBuf>, String> {
        if self.extra_roots.len() > 7 {
            return Err("Puedes buscar en hasta ocho carpetas a la vez".into());
        }
        let mut roots = Vec::new();
        for path in std::iter::once(root).chain(self.extra_roots.iter().map(PathBuf::as_path)) {
            if !normalized_absolute(path) {
                return Err("Escribe rutas de carpetas absolutas sin «..»".into());
            }
            let normalized: PathBuf = path.components().collect();
            if !roots.contains(&normalized) {
                roots.push(normalized);
            }
        }
        Ok(roots)
    }

    fn excludes(&self, path: &Path) -> bool {
        self.exclude_directories.iter().any(|excluded| {
            if excluded.is_absolute() {
                path.starts_with(excluded)
            } else {
                path.components()
                    .any(|part| part.as_os_str() == excluded.as_os_str())
            }
        })
    }

    fn validate(&self) -> Result<(), String> {
        if self.content.len() > 4096 {
            return Err("El texto de búsqueda supera los 4096 bytes".into());
        }
        if matches!((self.min_bytes, self.max_bytes), (Some(min), Some(max)) if min > max)
            || matches!((self.after_ms, self.before_ms), (Some(after), Some(before)) if after >= before)
        {
            return Err("Revisa el orden de los límites de búsqueda".into());
        }
        if self.exclude_directories.len() > 64
            || self.exclude_directories.iter().any(|path| {
                !normalized_absolute(path)
                    && (path.components().count() != 1 || path.file_name().is_none())
            })
        {
            return Err(
                "Usa hasta 64 nombres de carpetas o rutas absolutas sin «..» para excluir".into(),
            );
        }
        if self
            .read_limit_mib
            .is_some_and(|value| !(1..=4096).contains(&value))
            || self
                .file_limit_mib
                .is_some_and(|value| !(1..=1024).contains(&value))
        {
            return Err("El límite debe estar entre 1 y 4096 MiB por búsqueda y entre 1 y 1024 MiB por archivo".into());
        }
        Ok(())
    }

    fn matches_type(&self, kind: fs::FileType, ext: &str) -> bool {
        let document = matches!(
            ext,
            "txt"
                | "pdf"
                | "doc"
                | "docx"
                | "xls"
                | "xlsx"
                | "csv"
                | "md"
                | "json"
                | "xml"
                | "yaml"
                | "yml"
                | "html"
                | "css"
        );
        match self.entry_type {
            EntryType::Any => true,
            EntryType::File => kind.is_file(),
            EntryType::Directory => kind.is_dir(),
            EntryType::Image => kind.is_file() && is_image(ext),
            EntryType::Video => kind.is_file() && is_video(ext),
            EntryType::Document => kind.is_file() && document,
            EntryType::Other => !kind.is_dir() && !is_image(ext) && !is_video(ext) && !document,
        }
    }

    fn matches_metadata(&self, path: &Path, metadata: &fs::Metadata) -> bool {
        if (self.min_bytes.is_some() || self.max_bytes.is_some()) && !metadata.is_file()
            || self.min_bytes.is_some_and(|min| metadata.len() < min)
            || self.max_bytes.is_some_and(|max| metadata.len() > max)
        {
            return false;
        }
        if self.after_ms.is_some() || self.before_ms.is_some() {
            let Ok(time) = metadata.modified() else {
                return false;
            };
            let ms = chrono::DateTime::<chrono::Utc>::from(time).timestamp_millis();
            if self.after_ms.is_some_and(|min| ms < min)
                || self.before_ms.is_some_and(|max| ms >= max)
            {
                return false;
            }
        }
        if self.tag.is_empty() {
            return true;
        }
        let mut buf = [0; 256];
        rustix::fs::lgetxattr(path, "user.tanatl.tag", &mut buf[..])
            .is_ok_and(|n| &buf[..n] == self.tag.as_bytes())
    }
}

struct ContentSearch<'a> {
    needle: &'a [u8],
    buffer: Vec<u8>,
    remaining: u64,
    file_limit: u64,
    limited: bool,
}

impl<'a> ContentSearch<'a> {
    fn new(filters: &'a Filters) -> Self {
        let needle = filters.content.as_bytes();
        Self {
            needle,
            buffer: if needle.is_empty() {
                Vec::new()
            } else {
                vec![0; 65536 + needle.len()]
            },
            remaining: filters.read_limit_mib.unwrap_or(128) * 1024 * 1024,
            file_limit: filters.file_limit_mib.unwrap_or(8) * 1024 * 1024,
            limited: false,
        }
    }

    fn matches(&mut self, path: &Path, metadata: &fs::Metadata, cancel: &AtomicBool) -> bool {
        if self.needle.is_empty() {
            return true;
        }
        if !metadata.is_file() || metadata.len() == 0 {
            return false;
        }
        let Ok(mut file) = crate::analysis::regular_file(path) else {
            return false;
        };
        let budget = self.file_limit.min(self.remaining);
        let mut available = budget;
        let mut carry = 0;
        while available != 0 && !cancel.load(Ordering::Relaxed) {
            let capacity = (available as usize).min(65536);
            let count = match file.read(&mut self.buffer[carry..carry + capacity]) {
                Ok(0) => return false,
                Ok(count) => count,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => return false,
            };
            available -= count as u64;
            self.remaining -= count as u64;
            let used = carry + count;
            if self.buffer[carry..used].contains(&0) {
                return false;
            }
            if memchr::memmem::find(&self.buffer[..used], self.needle).is_some() {
                return true;
            }
            carry = (self.needle.len() - 1).min(used);
            self.buffer.copy_within(used - carry..used, 0);
        }
        self.limited |= available == 0 && metadata.len() > budget;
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
    emit: impl FnMut(&str, Value),
) -> Result<(), String> {
    search_directories(
        &filters.roots(root)?,
        query,
        max_results,
        max_depth,
        filters,
        cancel,
        emit,
    )
}

pub fn search_directories(
    roots: &[PathBuf],
    query: &str,
    max_results: usize,
    max_depth: usize,
    filters: &Filters,
    cancel: &AtomicBool,
    mut emit: impl FnMut(&str, Value),
) -> Result<(), String> {
    filters.validate()?;
    let term = query.trim();
    if term.len() > 4096 {
        return Err("La consulta de búsqueda supera los 4096 bytes".into());
    }
    if term.is_empty() || cancel.load(Ordering::Relaxed) {
        emit(
            "done",
            json!({"count":0,"scanned":0,"capped":false,"cancelled":cancel.load(Ordering::Relaxed)}),
        );
        return Ok(());
    }
    let expression = filters
        .regex
        .then(|| {
            regex::RegexBuilder::new(term)
                .case_insensitive(true)
                .nest_limit(32)
                .size_limit(1 << 20)
                .dfa_size_limit(1 << 20)
                .build()
                .map_err(|error| {
                    format!("Expresión regular inválida o demasiado compleja: {error}")
                })
        })
        .transpose()?;
    let folded_query = term.to_lowercase();
    let glob = folded_query.contains(['*', '?']);
    let extension = filters.extension.trim_start_matches('.').to_lowercase();
    let mut content = ContentSearch::new(filters);
    let mut queue = VecDeque::new();
    let mut directories = Vec::new();
    for root in roots {
        if filters.excludes(root) {
            continue;
        }
        let fd = open_directory(root)
            .map_err(|error| format!("No se pudo buscar en {}: {error}", root.display()))?;
        queue.push_back((directories.len(), root.clone(), 0_usize));
        directories.push((root, fd));
    }
    let mut visited = HashSet::new();
    let limit = max_results.min(50_000);
    let depth_limit = max_depth.min(64);
    let (mut count, mut scanned, mut capped) = (0, 0, limit == 0);
    let mut batch = Vec::with_capacity(40);
    let mut last_flush = Instant::now();
    let mut last_progress = Instant::now();
    'walk: while !capped {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let Some((root_index, dir, depth)) = queue.pop_front() else {
            break;
        };
        if !visited.insert(dir.clone()) {
            continue;
        }
        let (root, fd) = &directories[root_index];
        let Ok(relative) = dir.strip_prefix(root) else {
            continue;
        };
        let Ok(directory) = open_subdirectory(fd, relative) else {
            continue;
        };
        use std::os::fd::AsRawFd;
        let Ok(entries) = fs::read_dir(format!("/proc/self/fd/{}", directory.as_raw_fd())) else {
            continue;
        };
        for entry in entries {
            if cancel.load(Ordering::Relaxed) {
                break 'walk;
            }
            if scanned >= MAX_SCANNED {
                capped = true;
                break 'walk;
            }
            let Ok(entry) = entry else { continue };
            scanned += 1;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if !filters.include_hidden && name.starts_with('.') {
                continue;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = dir.join(name);
            if kind.is_dir() && filters.excludes(&path) {
                continue;
            }
            if kind.is_dir() && depth < depth_limit {
                if queue.len() >= MAX_PENDING_DIRECTORIES {
                    capped = true;
                } else {
                    queue.push_back((root_index, path.clone(), depth + 1));
                }
            }
            let ext = path
                .extension()
                .unwrap_or_default()
                .to_string_lossy()
                .to_lowercase();
            let name_matches = expression.as_ref().map_or_else(
                || matches_name(&name.to_lowercase(), &folded_query, glob),
                |regex| regex.is_match(name),
            );
            if name_matches
                && (extension.is_empty() || ext == extension)
                && filters.matches_type(kind, &ext)
            {
                let anchored = entry.path();
                if let Ok(meta) = fs::symlink_metadata(&anchored) {
                    if filters.matches_metadata(&anchored, &meta)
                        && content.matches(&anchored, &meta, cancel)
                    {
                        let mut value = crate::files::entry(&path, &meta);
                        value["dir"] = json!(dir);
                        value["isImage"] = json!(!meta.is_dir() && is_image(&ext));
                        value["isVideo"] = json!(!meta.is_dir() && is_video(&ext));
                        batch.push(value);
                        count += 1;
                    }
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
            if content.remaining == 0 {
                content.limited = true;
                break 'walk;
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
        json!({"count":count,"scanned":scanned,"capped":capped,"readLimited":content.limited,"cancelled":cancel.load(Ordering::Relaxed)}),
    );
    Ok(())
}

pub(crate) fn open_directory(path: &Path) -> std::io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .read(true)
        .custom_flags((rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::NOFOLLOW).bits() as i32)
        .open(path)
}

pub(crate) fn open_subdirectory(root: &fs::File, relative: &Path) -> std::io::Result<fs::File> {
    use rustix::fs::{openat, openat2, Mode, OFlags, ResolveFlags};
    use rustix::io::Errno;

    if relative.as_os_str().is_empty() {
        return root.try_clone();
    }
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::DIRECTORY | OFlags::NOFOLLOW;
    match openat2(
        root,
        relative,
        flags,
        Mode::empty(),
        ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS,
    ) {
        Ok(fd) => return Ok(fd.into()),
        Err(Errno::NOSYS | Errno::INVAL | Errno::PERM) => {}
        Err(error) => return Err(error.into()),
    }
    let mut directory = root.try_clone()?;
    for component in relative {
        directory = openat(&directory, component, flags, Mode::empty())?.into();
    }
    Ok(directory)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn filtered(root: &Path, query: &str, options: Value) -> Result<(Vec<Value>, Value), String> {
        let filters = serde_json::from_value(options).unwrap();
        let mut items = Vec::new();
        let mut done = Value::Null;
        search_filtered(
            root,
            query,
            500,
            16,
            &filters,
            &AtomicBool::new(false),
            |event, value| match event {
                "result" => items.extend(value["items"].as_array().unwrap().clone()),
                "done" => done = value,
                _ => {}
            },
        )?;
        Ok((items, done))
    }

    #[test]
    fn advanced_combines_overlapping_roots_regex_and_folder_filters() {
        let first = tempdir().unwrap();
        let second = tempdir().unwrap();
        let nested = first.path().join("nested");
        fs::create_dir_all(nested.join("ignored")).unwrap();
        fs::write(nested.join("Informe10.txt"), "uno").unwrap();
        fs::write(nested.join("ignored/Informe11.txt"), "omitido").unwrap();
        fs::write(nested.join("Informe88.jpg"), "").unwrap();
        fs::write(second.path().join(".Informe20.txt"), "dos").unwrap();
        fs::write(second.path().join(".Informe21.txt"), "").unwrap();
        fs::create_dir(second.path().join("Informe5.txt")).unwrap();
        let (items, _) = filtered(
            first.path(),
            "^\\.?informe[0-9]+\\.txt$",
            json!({
                "regex":true, "includeHidden":true, "entryType":"document", "minBytes": 1,
                "extraRoots":[nested, second.path(), first.path()], "excludeDirectories":["ignored"]
            }),
        )
        .unwrap();
        let mut names: Vec<_> = items
            .iter()
            .map(|entry| entry["name"].as_str().unwrap())
            .collect();
        names.sort_unstable();
        assert_eq!(names, [".Informe20.txt", "Informe10.txt"]);
        assert!(filtered(first.path(), "(", json!({"regex":true}))
            .unwrap_err()
            .contains("Expresión regular"));
        assert!(filtered(first.path(), "*", json!({"extraRoots":["relative"]})).is_err());
    }

    #[test]
    fn content_budget_reports_omissions_and_matches_across_blocks() {
        let root = tempdir().unwrap();
        let mut crossing = vec![b'x'; 65535];
        crossing.extend_from_slice(b"Prueba");
        fs::write(root.path().join("cross.txt"), crossing).unwrap();
        let mut late = vec![b'x'; 1024 * 1024];
        late.extend_from_slice(b"Prueba");
        fs::write(root.path().join("late.txt"), late).unwrap();
        let (items, done) = filtered(
            root.path(),
            "*.txt",
            json!({
                "content":"Prueba","readLimitMib":4,"fileLimitMib":1,
            }),
        )
        .unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["name"], "cross.txt");
        assert_eq!(done["readLimited"], true);
        let (items, done) = filtered(
            root.path(),
            "*.txt",
            json!({
                "content":"Prueba","readLimitMib":4,"fileLimitMib":2,
            }),
        )
        .unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(done["readLimited"], false);
    }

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
