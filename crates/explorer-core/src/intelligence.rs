//! Explicit, local indexes. Each tool has its own consent and cache.
mod documents;
mod perceptual;
mod semantic;

use crate::{search, storage, ExplorerCore};
use perceptual::Fingerprint;
use rusqlite::{
    params, Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::{self, File, Metadata},
    io::Read,
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

const SCAN_LIMIT: usize = 20_000;
const STORAGE_LIMIT: usize = 64 << 20;
const PLAIN_BYTES: u64 = 4 << 20;
const IMAGE_BYTES: u64 = 24 << 20;
const VERSION: i32 = 1;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Image,
    Text,
    Semantic,
}
impl Kind {
    fn from_mode(value: &str) -> Result<Self, String> {
        match value {
            "imageSimilarity" => Ok(Self::Image),
            "contentIndex" => Ok(Self::Text),
            "semanticIndex" => Ok(Self::Semantic),
            _ => Err("Herramienta desconocida".into()),
        }
    }
    fn max_files(self) -> usize {
        match self {
            Self::Image => 3000,
            Self::Text => 1000,
            Self::Semantic => 128,
        }
    }
    fn limit(self) -> u64 {
        if self == Self::Image {
            IMAGE_BYTES
        } else {
            PLAIN_BYTES
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Options {
    operation: String,
    #[serde(default)]
    query: String,
    #[serde(default)]
    model: String,
    #[serde(default = "threshold")]
    threshold: u32,
    #[serde(default)]
    exclude: Vec<String>,
}
fn threshold() -> u32 {
    10
}

pub fn run(
    core: &ExplorerCore,
    mode: &str,
    root: &Path,
    opts: &Value,
    cancel: &AtomicBool,
    mut progress: impl FnMut(usize, usize),
) -> Result<Value, String> {
    let kind = Kind::from_mode(mode)?;
    let opts: Options = serde_json::from_value(opts.clone()).map_err(|e| e.to_string())?;
    let preferences = storage::load(&core.config_dir, "tool-registry", json!({}))?;
    if preferences[mode] != true {
        return Err("Activa esta herramienta local en Administrar herramientas".into());
    }
    if !root.is_absolute()
        || root == core.home_dir
        || root.parent().is_none_or(|p| p == Path::new("/"))
        || root.components().any(|part| match part {
            Component::RootDir => false,
            Component::Normal(name) => name.to_str().is_none_or(sensitive_name),
            _ => true,
        })
        || root.starts_with(&core.config_dir)
        || root.starts_with(&core.cache_dir)
        || [
            "/etc", "/dev", "/proc", "/sys", "/boot", "/root", "/usr", "/var/lib", "/run",
        ]
        .iter()
        .any(|p| root.starts_with(p))
    {
        return Err("Selecciona una carpeta de trabajo concreta y sin rutas protegidas".into());
    }
    if opts.exclude.len() > 32
        || opts
            .exclude
            .iter()
            .any(|name| name.is_empty() || name.len() > 255 || name.contains('/'))
        || opts.query.len() > 2048
        || opts.threshold > 24
    {
        return Err("Revisa las exclusiones, la consulta o el umbral".into());
    }
    let dir = core.cache_dir.join("intelligence");
    let path = dir.join(format!(
        "{mode}-{:x}.sqlite",
        Sha256::digest(root.as_os_str().as_encoded_bytes())
    ));
    let _guard = core
        .index_writes
        .try_lock()
        .map_err(|_| "Ya hay un índice en uso")?;
    checkpoint(cancel)?;
    if opts.operation == "remove" {
        for name in [
            path.with_extension("sqlite-journal"),
            path.with_extension("sqlite-wal"),
            path.with_extension("sqlite-shm"),
            path,
        ] {
            match fs::remove_file(name) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.to_string()),
            }
        }
        return Ok(json!({"ok":1}));
    }
    if !matches!(opts.operation.as_str(), "build" | "search") {
        return Err("Operación de índice desconocida".into());
    }
    if !path.exists() && opts.operation != "build" {
        return Err("Crea el índice para la carpeta seleccionada".into());
    }
    let root_file = crate::transfers::journal::folder(root).map_err(|e| e.to_string())?;
    let root_identity =
        crate::transfers::journal::Identity::fd(&root_file).map_err(|e| e.to_string())?;
    if !root_identity.recoverable() {
        return Err("El índice requiere una carpeta en un montaje local identificable".into());
    }
    let provider = if kind == Kind::Semantic {
        Some(semantic::Provider::installed(
            &opts.model,
            core.resources.budget().cpu.saturating_sub(1).clamp(1, 4),
            cancel,
        )?)
    } else {
        None
    };
    let db_exists = path.exists();
    if !db_exists {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .map_err(|e| e.to_string())?;
        if fs::read_dir(&dir)
            .map_err(|e| e.to_string())?
            .filter_map(Result::ok)
            .filter(|f| f.path().extension().is_some_and(|e| e == "sqlite"))
            .count()
            >= 18
        {
            return Err("Se alcanzó el límite de 18 índices. Elimina un índice existente".into());
        }
    }
    let pending = if db_exists {
        None
    } else {
        Some(tempfile::NamedTempFile::new_in(&dir).map_err(|e| e.to_string())?)
    };
    let mut db = Connection::open_with_flags(
        pending.as_ref().map_or(path.as_path(), |file| file.path()),
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(sql)?;
    if !db_exists {
        initialize(&db, kind)?;
    } else {
        let version: i32 = db
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(sql)?;
        if version != VERSION {
            return Err("Versión del índice incompatible. Elimínalo y vuelve a crearlo".into());
        }
    }
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA secure_delete=ON; PRAGMA foreign_keys=ON; PRAGMA temp_store=MEMORY;").map_err(sql)?;
    let profile = provider
        .as_ref()
        .map_or(String::new(), semantic::Provider::stamp);
    let current: String = db
        .query_row("SELECT profile FROM info", [], |row| row.get(0))
        .map_err(sql)?;
    let scoped = Scope {
        root,
        descriptor: root_file,
        identity: root_identity,
        cancel,
        excludes: &opts.exclude,
    };
    if opts.operation == "build" {
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql)?;
        if profile != current {
            tx.execute("DELETE FROM files", []).map_err(sql)?;
            tx.execute("UPDATE info SET profile=?", params![profile])
                .map_err(sql)?;
        }
        let mut index = Build {
            core,
            tx: &tx,
            scope: &scoped,
            kind,
            provider: provider.as_ref(),
            seen: 0,
            indexed: 0,
            updated: 0,
            omitted: 0,
            progress: &mut progress,
            last: Instant::now(),
            stored: 0,
            dimension: if kind == Kind::Semantic {
                tx.query_row("SELECT length(vector) FROM vectors LIMIT 1", [], |r| {
                    r.get::<_, i64>(0)
                })
                .optional()
                .map_err(sql)?
            } else {
                None
            },
        };
        index.scan()?;
        let results = json!({"ok":1,"scanned":index.seen,"total":index.indexed,"updated":index.updated,"omitted":index.omitted,"provider":profile});
        let table = match kind {
            Kind::Text => Some("fragments"),
            Kind::Semantic => Some("vectors"),
            Kind::Image => None,
        };
        if let Some(table) = table {
            tx.execute(
                &format!("DELETE FROM {table} WHERE path IN (SELECT path FROM files WHERE seen=0)"),
                [],
            )
            .map_err(sql)?;
        }
        tx.execute("DELETE FROM files WHERE seen=0", [])
            .map_err(sql)?;
        let pages: i64 = tx
            .pragma_query_value(None, "page_count", |r| r.get(0))
            .map_err(sql)?;
        let bytes: i64 = tx
            .pragma_query_value(None, "page_size", |r| r.get(0))
            .map_err(sql)?;
        if pages.saturating_mul(bytes) > STORAGE_LIMIT as i64 {
            return Err("El índice supera el límite de 64 MiB".into());
        }
        if let Some(provider) = provider.as_ref() {
            provider.unchanged(cancel)?;
        }
        scoped.check_root()?;
        tx.execute("UPDATE info SET indexed_at=unixepoch()", [])
            .map_err(sql)?;
        tx.commit().map_err(sql)?;
        drop(db);
        if let Some(file) = pending {
            file.as_file().sync_all().map_err(|e| e.to_string())?;
            file.persist_noclobber(path).map_err(|e| e.to_string())?;
        }
        return Ok(results);
    }
    if kind == Kind::Semantic && profile != current {
        return Err("El modelo cambió. Actualiza el índice con el modelo elegido".into());
    }
    match kind {
        Kind::Image => images(&db, &scoped, opts.threshold),
        Kind::Text => text_search(&db, &scoped, &opts.query),
        Kind::Semantic => semantic_search(&db, &scoped, &opts.query, provider.as_ref().unwrap()),
    }
}

fn sql(error: rusqlite::Error) -> String {
    format!("Índice SQLite · {error}")
}
fn checkpoint(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Acquire) {
        Err("Consulta o indexación cancelada".into())
    } else {
        Ok(())
    }
}

fn private(name: &str) -> bool {
    name.starts_with('.') || sensitive_name(name)
}
fn sensitive_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.contains("credential")
        || name.contains("secret")
        || name.contains("password")
        || name.starts_with("id_ed25519")
        || name.starts_with("id_rsa")
        || name.starts_with("id_ecdsa")
        || matches!(
            name.as_str(),
            "authorized_keys"
                | "known_hosts"
                | "node_modules"
                | "target"
                | ".ssh"
                | ".gnupg"
                | ".aws"
                | ".kube"
                | ".config"
                | ".git"
                | ".env"
                | ".local"
        )
}
fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

struct Scope<'a> {
    root: &'a Path,
    descriptor: File,
    identity: crate::transfers::journal::Identity,
    cancel: &'a AtomicBool,
    excludes: &'a [String],
}
impl Scope<'_> {
    fn check_root(&self) -> Result<(), String> {
        checkpoint(self.cancel)?;
        use crate::transfers::journal::{self, Identity};
        let current = Identity::fd(&journal::folder(self.root).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
        if !self.identity.directory_matches(&current) {
            return Err("Cambió la carpeta seleccionada o su montaje".into());
        }
        Ok(())
    }
    fn allows(&self, name: &std::ffi::OsStr) -> bool {
        name.to_str()
            .is_some_and(|name| !private(name) && !self.excludes.iter().any(|p| p == name))
    }
    fn open(&self, relative: &Path) -> std::io::Result<File> {
        use crate::transfers::journal::Identity;
        use rustix::fs::{openat, Mode, OFlags};
        if !relative
            .components()
            .all(|part| matches!(part, Component::Normal(name) if self.allows(name)))
        {
            return Err(std::io::Error::other("Ruta de índice protegida"));
        }
        let parent = search::open_subdirectory(
            &self.descriptor,
            relative.parent().unwrap_or(Path::new("")),
        )?;
        let name = relative
            .file_name()
            .ok_or_else(|| std::io::Error::other("Falta un nombre de archivo"))?;
        let file = File::from(openat(
            &parent,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )?);
        let identity = Identity::fd(&file)?;
        if !identity.regular_local() || !self.identity.same_mount(&identity) {
            return Err(std::io::Error::other(
                "Debe ser un archivo regular del montaje seleccionado",
            ));
        }
        Ok(file)
    }
    fn result(&self, path: &str, expected: &str) -> Option<PathBuf> {
        let file = self.open(Path::new(path)).ok()?;
        (signature(&file.metadata().ok()?) == expected).then(|| self.root.join(path))
    }
}
fn signature(m: &Metadata) -> String {
    format!(
        "{}:{}:{}:{}:{}:{}:{}",
        m.dev(),
        m.ino(),
        m.len(),
        m.mtime(),
        m.mtime_nsec(),
        m.ctime(),
        m.ctime_nsec()
    )
}

fn initialize(db: &Connection, kind: Kind) -> Result<(), String> {
    db.execute_batch("PRAGMA user_version=1; CREATE TABLE info(profile TEXT NOT NULL, indexed_at INTEGER);
        INSERT INTO info(profile) VALUES ('');
        CREATE TABLE files(path TEXT PRIMARY KEY, stamp TEXT NOT NULL, width INTEGER, height INTEGER, size INTEGER,
        dhash INTEGER, phash INTEGER, sha BLOB, seen INTEGER NOT NULL,
        indexed_at INTEGER NOT NULL DEFAULT (unixepoch()));").map_err(sql)?;
    if kind == Kind::Text {
        db.execute_batch("CREATE VIRTUAL TABLE fragments USING fts5(path UNINDEXED, text, tokenize='unicode61 remove_diacritics 2');")
            .map_err(|e|format!("Para indexar texto se requiere SQLite con FTS5 · {e}"))?;
    } else if kind == Kind::Semantic {
        db.execute_batch(
            "CREATE TABLE vectors(path TEXT REFERENCES files(path) ON DELETE CASCADE,
            sequence INTEGER, text TEXT, vector BLOB NOT NULL, PRIMARY KEY(path,sequence));",
        )
        .map_err(sql)?;
    }
    Ok(())
}

struct Build<'a> {
    core: &'a ExplorerCore,
    tx: &'a Transaction<'a>,
    scope: &'a Scope<'a>,
    kind: Kind,
    provider: Option<&'a semantic::Provider>,
    seen: usize,
    indexed: usize,
    updated: usize,
    omitted: usize,
    progress: &'a mut dyn FnMut(usize, usize),
    last: Instant,
    stored: usize,
    dimension: Option<i64>,
}
impl Build<'_> {
    fn scan(&mut self) -> Result<(), String> {
        use crate::transfers::journal::Identity;
        let mut stack = vec![PathBuf::new()];
        let mut visited = HashSet::new();
        self.tx
            .execute("UPDATE files SET seen=0", [])
            .map_err(sql)?;
        while let Some(path) = stack.pop() {
            checkpoint(self.scope.cancel)?;
            if path.components().count() > 32 {
                return Err("La carpeta supera la profundidad de 32 niveles".into());
            }
            let dir = search::open_subdirectory(&self.scope.descriptor, &path)
                .map_err(|e| e.to_string())?;
            let id = Identity::fd(&dir).map_err(|e| e.to_string())?;
            let meta = dir.metadata().map_err(|e| e.to_string())?;
            if !id.same_mount(&self.scope.identity) || !visited.insert((meta.dev(), meta.ino())) {
                self.omitted += 1;
                continue;
            }
            let entries = fs::read_dir(format!("/proc/self/fd/{}", dir.as_raw_fd()))
                .map_err(|e| e.to_string())?;
            for entry in entries {
                checkpoint(self.scope.cancel)?;
                self.seen += 1;
                if self.seen > SCAN_LIMIT {
                    return Err("La carpeta supera 20 000 entradas. Elige una subcarpeta".into());
                }
                if self.last.elapsed() >= Duration::from_millis(120) {
                    (self.progress)(self.seen, self.indexed);
                    self.last = Instant::now();
                }
                let entry = entry.map_err(|e| e.to_string())?;
                let name = entry.file_name();
                if !self.scope.allows(&name) {
                    continue;
                }
                let relative = path.join(name);
                let ty = entry.file_type().map_err(|e| e.to_string())?;
                if ty.is_dir() {
                    stack.push(relative);
                } else if ty.is_file() {
                    self.add(&relative)?;
                }
            }
        }
        (self.progress)(self.seen, self.indexed);
        Ok(())
    }

    fn add(&mut self, relative: &Path) -> Result<(), String> {
        let ext = extension(relative);
        let compatible = if self.kind == Kind::Image {
            matches!(
                ext.as_str(),
                "jpg" | "jpeg" | "png" | "gif" | "webp" | "tif" | "tiff" | "bmp" | "ico"
            )
        } else {
            documents::FAMILY.contains(&ext.as_str())
        };
        if !compatible {
            return Ok(());
        }
        let mut file = match self.scope.open(relative) {
            Ok(file) => file,
            Err(_) => {
                self.omitted += 1;
                return Ok(());
            }
        };
        let meta = file.metadata().map_err(|e| e.to_string())?;
        if meta.len() == 0 || meta.len() > self.kind.limit() {
            self.omitted += 1;
            return Ok(());
        }
        if self.indexed >= self.kind.max_files() {
            return Err(format!(
                "El índice admite hasta {} archivos para este modo",
                self.kind.max_files()
            ));
        }
        let identity = signature(&meta);
        let name = relative.to_str().ok_or("Ruta de índice inválida")?;
        let old: Option<String> = self
            .tx
            .query_row("SELECT stamp FROM files WHERE path=?", params![name], |r| {
                r.get(0)
            })
            .optional()
            .map_err(sql)?;
        if old.as_deref() == Some(&identity) {
            self.tx
                .execute("UPDATE files SET seen=1 WHERE path=?", params![name])
                .map_err(sql)?;
            self.indexed += 1;
            return Ok(());
        }
        let mut input = Vec::new();
        file.by_ref()
            .take(self.kind.limit() + 1)
            .read_to_end(&mut input)
            .map_err(|e| e.to_string())?;
        if input.len() as u64 != meta.len() {
            self.omitted += 1;
            return Ok(());
        }
        let sha = Sha256::digest(&input);
        if signature(&file.metadata().map_err(|e| e.to_string())?) != identity
            || self.scope.result(name, &identity).is_none()
        {
            self.omitted += 1;
            return Ok(());
        }
        if self.kind == Kind::Image {
            let image = match perceptual::fingerprint(input) {
                Ok(i) => i,
                Err(_) => {
                    self.omitted += 1;
                    return Ok(());
                }
            };
            self.tx
                .execute(
                    "INSERT OR REPLACE INTO files(path,stamp,width,height,size,dhash,phash,sha,seen) VALUES (?,?,?,?,?,?,?,?,1)",
                    params![
                        name,
                        identity,
                        image.width,
                        image.height,
                        meta.len() as i64,
                        image.difference as i64,
                        image.perceptual as i64,
                        sha.as_slice()
                    ],
                )
                .map_err(sql)?;
        } else {
            let text = match documents::extract(&ext, &input, self.scope.cancel) {
                Ok(text) if !text.trim().is_empty() && !documents::sensitive(&text) => text,
                _ => {
                    checkpoint(self.scope.cancel)?;
                    self.omitted += 1;
                    return Ok(());
                }
            };
            self.tx
                .execute(
                    "INSERT OR REPLACE INTO files(path,stamp,size,sha,seen) VALUES (?,?,?,?,1)",
                    params![name, identity, meta.len() as i64, sha.as_slice()],
                )
                .map_err(sql)?;
            self.store_fragments(name, &text)?;
        }
        checkpoint(self.scope.cancel)?;
        if self.scope.result(name, &identity).is_none() {
            return Err("Un archivo cambió durante el análisis. Repite la actualización".into());
        }
        self.indexed += 1;
        self.updated += 1;
        Ok(())
    }

    fn store_fragments(&mut self, name: &str, text: &str) -> Result<(), String> {
        if let Some(provider) = self.provider {
            if self.core.resources.defer_semantic_index() {
                return Err(
                    "El equipo está ocupado. Reintenta la indexación semántica al bajar la carga"
                        .into(),
                );
            }
            self.tx
                .execute("DELETE FROM vectors WHERE path=?", params![name])
                .map_err(sql)?;
            let parts = fragments(text, 1024, 8);
            for (batch, inputs) in parts.chunks(4).enumerate() {
                let vectors = provider.embed(inputs, self.scope.cancel)?;
                for (i, (fragment, vector)) in inputs.iter().zip(vectors).enumerate() {
                    let vector = semantic::encode(&vector);
                    if *self.dimension.get_or_insert(vector.len() as i64) != vector.len() as i64 {
                        return Err("El proveedor cambió la dimensión durante la indexación".into());
                    }
                    self.stored = self.stored.saturating_add(vector.len() + fragment.len());
                    self.tx
                        .execute(
                            "INSERT INTO vectors VALUES (?,?,?,?)",
                            params![name, (batch * 4 + i) as i64, fragment, vector],
                        )
                        .map_err(sql)?;
                }
            }
        } else {
            self.tx
                .execute("DELETE FROM fragments WHERE path=?", params![name])
                .map_err(sql)?;
            for fragment in fragments(text, 4096, 32) {
                self.stored = self.stored.saturating_add(fragment.len());
                self.tx
                    .execute(
                        "INSERT INTO fragments VALUES (?,?)",
                        params![name, fragment],
                    )
                    .map_err(sql)?;
            }
        }
        if self.stored > STORAGE_LIMIT / 2 {
            return Err("La extracción supera el límite de texto de esta indexación".into());
        }
        Ok(())
    }
}

fn fragments(text: &str, width: usize, max: usize) -> Vec<&str> {
    let mut fragments = Vec::new();
    let mut rest = text.trim();
    while !rest.is_empty() && fragments.len() < max {
        let length = rest.floor_char_boundary(rest.len().min(width));
        let cut = if length < rest.len() {
            rest[..length]
                .rfind(char::is_whitespace)
                .filter(|pos| *pos >= width / 2)
                .unwrap_or(length)
        } else {
            length
        };
        fragments.push(rest[..cut].trim_end());
        rest = rest[cut..].trim_start();
    }
    fragments
}

fn images(db: &Connection, scope: &Scope<'_>, limit: u32) -> Result<Value, String> {
    let mut stmt = db
        .prepare("SELECT path,stamp,width,height,size,dhash,phash FROM files ORDER BY path")
        .map_err(sql)?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(4)?,
                Fingerprint {
                    width: r.get(2)?,
                    height: r.get(3)?,
                    difference: r.get::<_, i64>(5)? as u64,
                    perceptual: r.get::<_, i64>(6)? as u64,
                },
            ))
        })
        .map_err(sql)?;
    let mut files = Vec::new();
    let mut values = Vec::new();
    for row in rows {
        checkpoint(scope.cancel)?;
        let (path, key, size, fp) = row.map_err(sql)?;
        if let Some(absolute) = scope.result(&path, &key) {
            values.push(fp);
            files.push(json!({"path":absolute,"size":size,"width":fp.width,"height":fp.height,"format":extension(Path::new(&path))}));
        }
    }
    let pairs = perceptual::matches(&values, limit, || checkpoint(scope.cancel))?;
    let mut groups = std::collections::BTreeMap::<usize, Vec<Value>>::new();
    for (distance, left, right) in pairs {
        groups
            .entry(left)
            .or_default()
            .push(json!({"file":files[right],"score":((128-distance)*100+64)/128}));
    }
    let results: Vec<_> = groups
        .into_iter()
        .map(|(left, matches)| json!({"reference":files[left],"matches":matches}))
        .collect();
    scope.check_root()?;
    Ok(json!({"ok":1,"groups":results,"total":files.len()}))
}

fn excerpt(fragment: &str) -> &str {
    &fragment[..fragment.floor_char_boundary(fragment.len().min(360))]
}

fn text_search(db: &Connection, scope: &Scope<'_>, query: &str) -> Result<Value, String> {
    let words: Vec<_> = query
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .take(24)
        .map(|word| format!("\"{word}\""))
        .collect();
    if words.is_empty() {
        return Err("Escribe palabras para buscar en el índice de texto".into());
    }
    let mut stmt = db
        .prepare(
            "SELECT f.path, f.stamp, snippet(fragments,1,'[',']',' … ',24)
        FROM fragments JOIN files f ON fragments.path=f.path
        WHERE fragments MATCH ? ORDER BY rank LIMIT 240",
        )
        .map_err(sql)?;
    let rows = stmt
        .query_map(params![words.join(" AND ")], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(sql)?;
    let mut matches = Vec::new();
    let mut found = HashSet::new();
    for row in rows {
        checkpoint(scope.cancel)?;
        let (path, stamp, text) = row.map_err(sql)?;
        if found.insert(path.clone()) {
            if let Some(path) = scope.result(&path, &stamp) {
                matches.push(json!({"path":path,"excerpt":excerpt(&text)}));
                if matches.len() == 40 {
                    break;
                }
            }
        }
    }
    scope.check_root()?;
    Ok(json!({"ok":1,"matches":matches}))
}

fn semantic_search(
    db: &Connection,
    scope: &Scope<'_>,
    query: &str,
    provider: &semantic::Provider,
) -> Result<Value, String> {
    if query.trim().is_empty() || query.len() > 1024 {
        return Err("Escribe una consulta semántica de hasta 1 024 bytes".into());
    }
    let mut vectors = provider.embed(&[query], scope.cancel)?;
    let vector = vectors.pop().ok_or("Falta el vector de la consulta")?;
    let mut stmt = db
        .prepare(
            "SELECT f.path, f.stamp, v.text, v.vector FROM vectors v JOIN files f ON f.path=v.path",
        )
        .map_err(sql)?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Vec<u8>>(3)?,
            ))
        })
        .map_err(sql)?;
    let mut best = std::collections::BTreeMap::<String, (String, String, f32)>::new();
    for row in rows {
        checkpoint(scope.cancel)?;
        let (path, stamp, text, saved) = row.map_err(sql)?;
        let score = semantic::similarity(&vector, &saved)
            .ok_or("El índice contiene una dimensión incompatible. Vuelve a crearlo")?;
        if score > 0.0 && best.get(&path).is_none_or(|prior| score > prior.2) {
            best.insert(path, (stamp, text, score));
        }
    }
    let mut ranked: Vec<_> = best.into_iter().collect();
    ranked.sort_by(|a, b| b.1 .2.total_cmp(&a.1 .2));
    let matches: Vec<_> = ranked
        .into_iter()
        .filter_map(|(path, (stamp, text, score))| {
            scope
                .result(&path, &stamp)
                .map(|path| json!({"path":path,"score":score,"excerpt":excerpt(&text)}))
        })
        .take(40)
        .collect();
    provider.unchanged(scope.cancel)?;
    scope.check_root()?;
    Ok(json!({"ok":1,"matches":matches,"provider":provider.stamp()}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(mode: &str) -> (tempfile::TempDir, ExplorerCore, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let docs = home.join("project");
        fs::create_dir_all(&docs).unwrap();
        let core =
            ExplorerCore::with_dirs(home, temp.path().join("config"), temp.path().join("cache"))
                .unwrap();
        storage::save(&core.config_dir, "tool-registry", &json!({mode:true})).unwrap();
        (temp, core, docs)
    }

    #[test]
    fn text_index_is_optional_incremental_and_hides_stale_private_results() {
        let (_tmp, core, docs) = fixture("contentIndex");
        let doc = docs.join("red.md");
        fs::write(&doc, "Reglas del cortafuegos privado.").unwrap();
        fs::write(docs.join(".env"), "cortafuegos").unwrap();
        fs::write(docs.join("credentials.txt"), "cortafuegos").unwrap();
        fs::write(
            docs.join("notes.html"),
            "<h1>proyecto</h1><script>cortafuegos</script>",
        )
        .unwrap();
        std::os::unix::fs::symlink(&doc, docs.join("indirecto.md")).unwrap();
        let cancel = AtomicBool::new(false);
        let call = |op: Value| run(&core, "contentIndex", &docs, &op, &cancel, |_, _| {});
        assert!(run(
            &core,
            "imageSimilarity",
            &docs,
            &json!({"operation":"build"}),
            &cancel,
            |_, _| {}
        )
        .is_err());
        let summary = call(json!({"operation":"build"})).unwrap();
        assert_eq!(summary["total"], 2);
        let query = json!({"operation":"search","query":"cortafuegos"});
        let found = call(query.clone()).unwrap();
        assert_eq!(found["matches"].as_array().unwrap().len(), 1);
        assert_eq!(found["matches"][0]["path"], json!(doc));
        assert_eq!(call(json!({"operation":"build"})).unwrap()["updated"], 0);
        fs::write(&doc, "Túneles privados y redes.").unwrap();
        assert_eq!(call(query).unwrap()["matches"], json!([]));
        assert_eq!(call(json!({"operation":"build"})).unwrap()["updated"], 1);
        assert_eq!(
            call(json!({"operation":"search","query":"tuneles"})).unwrap()["matches"][0]["path"],
            json!(doc)
        );
        call(json!({"operation":"remove"})).unwrap();
        assert!(call(json!({"operation":"search","query":"tuneles"})).is_err());
    }

    #[test]
    fn cancelled_updates_preserve_the_confirmed_index_and_corruption_can_be_removed() {
        let (_tmp, core, docs) = fixture("contentIndex");
        fs::write(docs.join("red.md"), "Redes y cortafuegos").unwrap();
        let cancel = AtomicBool::new(false);
        let build = json!({"operation":"build"});
        run(&core, "contentIndex", &docs, &build, &cancel, |_, _| {}).unwrap();
        fs::write(docs.join("ruta.md"), "Redes y rutas autorizadas").unwrap();
        let aborted = run(&core, "contentIndex", &docs, &build, &cancel, |_, _| {
            cancel.store(true, Ordering::Release)
        });
        assert!(aborted.is_err());
        cancel.store(false, Ordering::Release);
        let found = run(
            &core,
            "contentIndex",
            &docs,
            &json!({"operation":"search","query":"redes"}),
            &cancel,
            |_, _| {},
        )
        .unwrap();
        assert_eq!(found["matches"].as_array().unwrap().len(), 1);
        assert_eq!(
            run(&core, "contentIndex", &docs, &build, &cancel, |_, _| {}).unwrap()["updated"],
            1
        );
        let db = fs::read_dir(core.cache_dir.join("intelligence"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        fs::write(&db, b"corrupt").unwrap();
        assert!(run(&core, "contentIndex", &docs, &build, &cancel, |_, _| {}).is_err());
        run(
            &core,
            "contentIndex",
            &docs,
            &json!({"operation":"remove"}),
            &cancel,
            |_, _| {},
        )
        .unwrap();
        assert!(!db.exists());
    }

    #[test]
    #[ignore = "run only in the private Ollama-compatible fixture network namespace"]
    fn semantic_models_never_share_vectors_and_removal_erases_processed_data() {
        assert_eq!(
            std::env::var("TANATL_TEST_PRIVATE_EMBEDDINGS").as_deref(),
            Ok("1")
        );
        assert_eq!(
            fs::read_to_string("/proc/net/dev")
                .unwrap()
                .lines()
                .skip(2)
                .count(),
            1
        );
        let (_tmp, core, docs) = fixture("semanticIndex");
        fs::write(
            docs.join("infra.md"),
            "Guía para configurar redes privadas. Enrutamiento y cortafuegos.",
        )
        .unwrap();
        let cancel = AtomicBool::new(false);
        let call = |operation, model| {
            run(
                &core,
                "semanticIndex",
                &docs,
                &json!({"operation":operation,"model":model,"query":"redes privadas"}),
                &cancel,
                |_, _| {},
            )
        };
        let model = "embeddinggemma:latest";
        let alternate = "bge-m3:latest";
        let built = call("build", model).unwrap();
        assert_eq!(built["updated"], 1);
        assert_eq!(call("build", model).unwrap()["updated"], 0);
        assert_eq!(
            call("search", model).unwrap()["matches"][0]["path"],
            json!(docs.join("infra.md"))
        );
        assert!(call("search", alternate).is_err());
        let rebuilt = call("build", alternate).unwrap();
        assert_eq!(rebuilt["updated"], 1);
        assert_ne!(built["provider"], rebuilt["provider"]);
        assert!(call("search", model).is_err());
        assert!(
            call("search", alternate).unwrap()["matches"][0]["score"]
                .as_f64()
                .unwrap()
                > 0.5
        );
        call("remove", alternate).unwrap();
        assert!(call("search", alternate).is_err());
        assert_eq!(
            fs::read_dir(core.cache_dir.join("intelligence"))
                .unwrap()
                .count(),
            0
        );
    }

    #[test]
    fn image_index_returns_real_pairs_and_reuses_unchanged_hashes() {
        let (_tmp, core, docs) = fixture("imageSimilarity");
        let image =
            image::GrayImage::from_fn(128, 100, |x, y| image::Luma([if x < y { 30 } else { 240 }]));
        image.save(docs.join("uno.png")).unwrap();
        image::imageops::resize(&image, 64, 50, image::imageops::FilterType::Triangle)
            .save(docs.join("dos.png"))
            .unwrap();
        let cancel = AtomicBool::new(false);
        let call =
            |opts: Value| run(&core, "imageSimilarity", &docs, &opts, &cancel, |_, _| {}).unwrap();
        assert_eq!(call(json!({"operation":"build"}))["updated"], 2);
        assert_eq!(call(json!({"operation":"build"}))["updated"], 0);
        let result = call(json!({"operation":"search","threshold":18}));
        assert_eq!(
            result["groups"][0]["reference"]["path"],
            json!(docs.join("dos.png"))
        );
        assert_eq!(
            result["groups"][0]["matches"][0]["file"]["path"],
            json!(docs.join("uno.png"))
        );
        fs::remove_file(docs.join("uno.png")).unwrap();
        assert_eq!(
            call(json!({"operation":"search","threshold":18}))["groups"],
            json!([])
        );
    }
}
