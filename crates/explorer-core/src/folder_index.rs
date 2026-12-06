//! User-created name indexes. An update commits only a complete, consistent
//! traversal. An old-format snapshot stays readable until its first refresh.
use crate::{search::open_directory, ExplorerCore};
use rusqlite::{
    params, Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, Metadata},
    os::{
        fd::AsRawFd,
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

const VERSION: i32 = 1;
const MAX_ENTRIES: usize = 200_000;
const MAX_DEPTH: usize = 128;

fn err(error: rusqlite::Error) -> String {
    error.to_string()
}

pub fn run(
    core: &ExplorerCore,
    mode: &str,
    root: &Path,
    query: &str,
    cancel: &AtomicBool,
) -> Result<Value, String> {
    run_with_progress(core, mode, root, query, cancel, |_, _| {})
}

pub fn run_with_progress(
    core: &ExplorerCore,
    mode: &str,
    root: &Path,
    query: &str,
    cancel: &AtomicBool,
    mut progress: impl FnMut(usize, usize),
) -> Result<Value, String> {
    if !root.is_absolute() {
        return Err("Selecciona una carpeta absoluta".into());
    }
    let key = format!("{:x}", Sha256::digest(root.as_os_str().as_bytes()));
    let dir = core.cache_dir.join("name-indexes");
    let path = dir.join(format!("{key}.sqlite"));
    if mode == "indexSearch" {
        return lookup(&path, query);
    }
    let _guard = core
        .index_writes
        .try_lock()
        .map_err(|_| "Ya se está actualizando un índice")?;
    if mode == "indexRemove" {
        for file in [path.with_extension("sqlite-journal"), path] {
            match fs::remove_file(file) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.to_string()),
            }
        }
        return Ok(json!({"ok":1}));
    }
    let exists = path.try_exists().map_err(|e| e.to_string())?;
    let automatic = mode == "indexRefresh";
    if automatic {
        if !exists
            || query != "changed"
                && !fs::metadata(&path)
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.elapsed().ok())
                    .is_some_and(|age| age.as_secs() >= 86400)
            || !core.resources.may_refresh_index(root)
        {
            return Ok(json!({"ok":1,"skipped":true}));
        }
    } else if mode != "indexBuild" {
        return Err("Acción de índice desconocida".into());
    }
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    if !exists
        && fs::read_dir(&dir)
            .map_err(|e| e.to_string())?
            .filter_map(Result::ok)
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "sqlite"))
            .count()
            >= 16
    {
        return Err("Ya hay 16 índices. Quita uno antes de crear otro.".into());
    }
    let mut next_check = Instant::now();
    let mut checkpoint = || {
        if cancel.load(Ordering::Relaxed) {
            return Err("Índice cancelado".into());
        }
        if automatic && Instant::now() >= next_check {
            next_check = Instant::now() + Duration::from_millis(150);
            if core.resources.defer_refresh() {
                return Err("Actualización del índice aplazada".into());
            }
        }
        Ok(())
    };
    let mut timer = Instant::now();
    let mut report = |visited, changes| {
        if timer.elapsed() >= Duration::from_millis(120) {
            progress(visited, changes);
            timer = Instant::now();
        }
    };

    // The rollback journal also recovers an interrupted incremental write. A
    // legacy database is read as before and replaced only after a complete pass.
    let current = if exists {
        Some(Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_WRITE).map_err(err)?)
    } else {
        None
    };
    let mut stats = if let Some(mut db) = current {
        let version: i32 = db
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .map_err(err)?;
        match version {
            VERSION => Some(update(&mut db, root, &mut checkpoint, &mut report)?),
            0 => None,
            _ => return Err("Versión de índice incompatible".into()),
        }
    } else {
        None
    };
    if stats.is_none() {
        let tmp = tempfile::NamedTempFile::new_in(&dir).map_err(|e| e.to_string())?;
        let mut db = Connection::open(tmp.path()).map_err(err)?;
        db.execute_batch(
            "PRAGMA page_size=4096;
             PRAGMA user_version=1;
             CREATE TABLE info(created INTEGER, total INTEGER);
             CREATE TABLE names(path TEXT PRIMARY KEY, parent TEXT NOT NULL,
                 folded TEXT NOT NULL COLLATE NOCASE, directory INTEGER NOT NULL) WITHOUT ROWID;
             CREATE INDEX by_parent ON names(parent, directory);
             CREATE INDEX by_name ON names(folded);
             CREATE TABLE folders(path TEXT PRIMARY KEY, stamp TEXT NOT NULL) WITHOUT ROWID;",
        )
        .map_err(err)?;
        stats = Some(update(&mut db, root, &mut checkpoint, &mut report)?);
        drop(db);
        checkpoint()?;
        tmp.persist(&path).map_err(|e| e.to_string())?;
    }
    let stats = stats.unwrap();
    progress(stats.visited_dirs, stats.added + stats.removed);
    Ok(
        json!({"ok":1,"total":stats.total,"added":stats.added,"removed":stats.removed,
        "scannedDirectories":stats.scanned_dirs,"visitedDirectories":stats.visited_dirs}),
    )
}

fn lookup(path: &Path, query: &str) -> Result<Value, String> {
    if query.len() > 4096 {
        return Err("El prefijo supera los 4096 bytes".into());
    }
    if !path.try_exists().map_err(|e| e.to_string())? {
        return Ok(json!({"indexed":false}));
    }
    // Read-only is sufficient except when SQLite needs to recover a hot
    // rollback journal after a crash.
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE).map_err(err)?;
    let tx = db.unchecked_transaction().map_err(err)?;
    let (created, total): (i64, i64) = tx
        .query_row("SELECT created, total FROM info", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .map_err(err)?;
    let prefix = query
        .to_lowercase()
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
        + "%";
    let mut stmt = tx
        .prepare(
            "SELECT path FROM names WHERE folded LIKE ?1 ESCAPE '\\' ORDER BY folded LIMIT 1001",
        )
        .map_err(err)?;
    let mut paths = stmt
        .query_map([prefix], |r| r.get::<_, String>(0))
        .map_err(err)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(err)?;
    let capped = paths.len() > 1000;
    paths.truncate(1000);
    Ok(json!({"indexed":true,"created":created,"total":total,"paths":paths,"capped":capped}))
}

#[derive(Default)]
struct Statistics {
    total: usize,
    added: usize,
    removed: usize,
    visited_dirs: usize,
    scanned_dirs: usize,
}

fn signature(meta: &Metadata) -> String {
    format!(
        "{}:{}:{}:{}:{}:{}",
        meta.dev(),
        meta.ino(),
        meta.mtime(),
        meta.mtime_nsec(),
        meta.ctime(),
        meta.ctime_nsec()
    )
}

fn update(
    db: &mut Connection,
    root: &Path,
    checkpoint: &mut impl FnMut() -> Result<(), String>,
    progress: &mut impl FnMut(usize, usize),
) -> Result<Statistics, String> {
    checkpoint()?;
    let fd = open_directory(root).map_err(|error| format!("{}: {error}", root.display()))?;
    db.execute_batch("PRAGMA max_page_count=8192; PRAGMA cache_spill=OFF;")
        .map_err(err)?;
    db.busy_timeout(Duration::from_secs(1)).map_err(err)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(err)?;
    let initial: i64 = tx
        .query_row("SELECT total FROM info", [], |row| row.get(0))
        .optional()
        .map_err(err)?
        .unwrap_or(0);
    let mut walker = Walker {
        tx: &tx,
        root,
        checkpoint,
        progress,
        ancestors: HashSet::new(),
        stats: Statistics {
            total: usize::try_from(initial).map_err(|_| "Recuento de índice inválido")?,
            ..Statistics::default()
        },
    };
    walker.visit(&fd, "")?;
    let stats = walker.stats;
    let opened = fd.metadata().map_err(|error| error.to_string())?;
    let current = fs::symlink_metadata(root).map_err(|error| error.to_string())?;
    if !current.is_dir() || (opened.dev(), opened.ino()) != (current.dev(), current.ino()) {
        return Err("La carpeta del índice cambió de ubicación durante la actualización".into());
    }
    tx.execute("DELETE FROM info", []).map_err(err)?;
    tx.execute(
        "INSERT INTO info VALUES(?1,?2)",
        params![chrono::Utc::now().timestamp_millis(), stats.total as i64],
    )
    .map_err(err)?;
    checkpoint()?;
    tx.commit().map_err(err)?;
    Ok(stats)
}

struct Walker<'a, 'db, C, P> {
    tx: &'a Transaction<'db>,
    root: &'a Path,
    checkpoint: &'a mut C,
    progress: &'a mut P,
    ancestors: HashSet<(u64, u64)>,
    stats: Statistics,
}

impl<C: FnMut() -> Result<(), String>, P: FnMut(usize, usize)> Walker<'_, '_, C, P> {
    fn visit(&mut self, fd: &File, relative: &str) -> Result<(), String> {
        (self.checkpoint)()?;
        let directory = self.root.join(relative);
        if self.ancestors.len() >= MAX_DEPTH {
            return Err("El índice admite hasta 128 niveles de carpetas".into());
        }
        let metadata = fd
            .metadata()
            .map_err(|error| format!("{}: {error}", directory.display()))?;
        let id = (metadata.dev(), metadata.ino());
        if !self.ancestors.insert(id) {
            return Err(format!("Directorio repetido en {}", directory.display()));
        }
        self.stats.visited_dirs += 1;
        (self.progress)(
            self.stats.visited_dirs,
            self.stats.added + self.stats.removed,
        );
        let stamp = signature(&metadata);
        let previous: Option<String> = self
            .tx
            .query_row(
                "SELECT stamp FROM folders WHERE path=?1",
                [relative],
                |row| row.get(0),
            )
            .optional()
            .map_err(err)?;
        let changed = previous.as_ref() != Some(&stamp);
        let children = if changed {
            self.stats.scanned_dirs += 1;
            self.sync_entries(fd, relative)?
        } else {
            let mut stmt = self
                .tx
                .prepare_cached("SELECT path FROM names WHERE parent=?1 AND directory=1")
                .map_err(err)?;
            let paths = stmt
                .query_map([relative], |row| row.get::<_, String>(0))
                .map_err(err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(err)?;
            paths
        };
        let prefix_len = if relative.is_empty() {
            0
        } else {
            relative.len() + 1
        };
        for child in children {
            (self.checkpoint)()?;
            let name = &child[prefix_len..];
            let flags = rustix::fs::OFlags::RDONLY
                | rustix::fs::OFlags::DIRECTORY
                | rustix::fs::OFlags::CLOEXEC
                | rustix::fs::OFlags::NOFOLLOW;
            let child_fd = rustix::fs::openat(fd, name, flags, rustix::fs::Mode::empty())
                .map_err(|error| format!("{}: {error}", self.root.join(&child).display()))?;
            self.visit(&File::from(child_fd), &child)?;
        }
        if signature(&fd.metadata().map_err(|e| e.to_string())?) != stamp {
            return Err(format!(
                "La carpeta cambió durante el recorrido: {}. Vuelve a actualizar.",
                directory.display()
            ));
        }
        if changed {
            self.tx.prepare_cached("INSERT INTO folders VALUES(?1,?2) ON CONFLICT(path) DO UPDATE SET stamp=excluded.stamp")
                .map_err(err)?.execute(params![relative, stamp]).map_err(err)?;
        }
        self.ancestors.remove(&id);
        Ok(())
    }

    fn sync_entries(&mut self, fd: &File, relative: &str) -> Result<Vec<String>, String> {
        let mut stmt = self
            .tx
            .prepare_cached("SELECT path,directory FROM names WHERE parent=?1")
            .map_err(err)?;
        let mut previous = stmt
            .query_map([relative], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?))
            })
            .map_err(err)?
            .collect::<Result<HashMap<_, _>, _>>()
            .map_err(err)?;
        let entries = fs::read_dir(format!("/proc/self/fd/{}", fd.as_raw_fd()))
            .map_err(|error| format!("{}: {error}", self.root.join(relative).display()))?;
        let mut directories = Vec::new();
        let mut added = Vec::new();
        for entry in entries {
            (self.checkpoint)()?;
            let entry = entry.map_err(|e| e.to_string())?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let path = if relative.is_empty() {
                name.to_owned()
            } else {
                format!("{relative}/{name}")
            };
            let directory = entry.file_type().map_err(|e| e.to_string())?.is_dir();
            if directory {
                directories.push(path.clone());
            }
            match previous.remove(&path) {
                Some(old) if old == directory => {}
                Some(old) => {
                    self.remove(&path, old)?;
                    added.push((path, name.to_lowercase(), directory));
                }
                None => added.push((path, name.to_lowercase(), directory)),
            }
            if added.len() > MAX_ENTRIES || directories.len() > MAX_ENTRIES {
                return Err("Más de 200 000 entradas. Selecciona una subcarpeta.".into());
            }
        }
        for (path, directory) in previous {
            (self.checkpoint)()?;
            self.remove(&path, directory)?;
        }
        if self.stats.total + added.len() > MAX_ENTRIES {
            return Err("Más de 200 000 entradas. Selecciona una subcarpeta.".into());
        }
        let mut insert = self
            .tx
            .prepare_cached("INSERT INTO names VALUES(?1,?2,?3,?4)")
            .map_err(err)?;
        for (path, folded, directory) in added {
            (self.checkpoint)()?;
            insert
                .execute(params![path, relative, folded, directory])
                .map_err(err)?;
            self.stats.total += 1;
            self.stats.added += 1;
        }
        Ok(directories)
    }

    fn remove(&mut self, path: &str, directory: bool) -> Result<(), String> {
        let mut removed = self
            .tx
            .prepare_cached("DELETE FROM names WHERE path=?1")
            .map_err(err)?
            .execute([path])
            .map_err(err)?;
        if directory {
            let first = format!("{path}/");
            let end = format!("{path}0");
            // The BINARY key and adjacent ASCII characters '/' and '0'
            // isolate exactly the descendants, including names containing wildcards.
            removed += self
                .tx
                .prepare_cached("DELETE FROM names WHERE path>=?1 AND path<?2")
                .map_err(err)?
                .execute(params![first, end])
                .map_err(err)?;
            self.tx
                .prepare_cached("DELETE FROM folders WHERE path=?1 OR (path>=?2 AND path<?3)")
                .map_err(err)?
                .execute(params![path, first, end])
                .map_err(err)?;
        }
        self.stats.removed += removed;
        self.stats.total = self
            .stats
            .total
            .checked_sub(removed)
            .ok_or("Recuento de índice inválido")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refresh_checks_only_changed_directories_and_removes_a_subtree() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("source");
        for subdir in ["quiet", "change/nested", "remove_%/nested", "replace"] {
            fs::create_dir_all(root.join(subdir)).unwrap();
        }
        for file in [
            "quiet/unchanged",
            "change/nested/before",
            "remove_%/nested/before",
            "replace/old",
        ] {
            fs::write(root.join(file), file).unwrap();
        }
        let core = ExplorerCore::with_dirs(
            root.clone(),
            tmp.path().join("config"),
            tmp.path().join("cache"),
        )
        .unwrap();
        let cancel = AtomicBool::new(false);
        let call = |mode, query| run(&core, mode, &root, query, &cancel).unwrap();
        let created = call("indexBuild", "");
        assert_eq!(created["total"], 10);
        assert_eq!(created["scannedDirectories"], 7);
        assert_eq!(call("indexBuild", "")["scannedDirectories"], 0);
        fs::rename(
            root.join("change/nested/before"),
            root.join("change/nested/after"),
        )
        .unwrap();
        fs::remove_dir_all(root.join("remove_%")).unwrap();
        fs::remove_dir_all(root.join("replace")).unwrap();
        fs::write(root.join("replace"), "ahora un archivo").unwrap();
        let updated = call("indexBuild", "");
        assert_eq!(updated["scannedDirectories"], 2);
        assert_eq!(updated["visitedDirectories"], 4);
        assert_eq!(updated["added"], 2);
        assert_eq!(updated["removed"], 6);
        assert_eq!(updated["total"], 6);
        assert_eq!(call("indexSearch", "before")["paths"], json!([]));
        assert_eq!(
            call("indexSearch", "after")["paths"],
            json!(["change/nested/after"])
        );
        assert_eq!(
            call("indexSearch", "unchanged")["paths"],
            json!(["quiet/unchanged"])
        );
        assert_eq!(call("indexSearch", "old")["paths"], json!([]));
    }

    #[test]
    fn legacy_indexes_remain_readable_through_cancel_and_migrate_on_refresh() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("source");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("nuevo"), "nuevo").unwrap();
        let core = ExplorerCore::with_dirs(
            root.clone(),
            tmp.path().join("config"),
            tmp.path().join("cache"),
        )
        .unwrap();
        let dir = core.cache_dir.join("name-indexes");
        fs::create_dir_all(&dir).unwrap();
        let key = format!("{:x}", Sha256::digest(root.as_os_str().as_bytes()));
        let path = dir.join(format!("{key}.sqlite"));
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "CREATE TABLE info(created INTEGER,total INTEGER);
             CREATE TABLE names(folded TEXT COLLATE NOCASE,path TEXT);
             INSERT INTO info VALUES(1,1);
             INSERT INTO names VALUES('anterior','anterior');",
        )
        .unwrap();
        drop(db);
        let cancel = AtomicBool::new(false);
        assert_eq!(
            run(&core, "indexSearch", &root, "ant", &cancel).unwrap()["paths"],
            json!(["anterior"])
        );
        cancel.store(true, Ordering::Relaxed);
        assert!(run(&core, "indexBuild", &root, "", &cancel).is_err());
        assert_eq!(lookup(&path, "ant").unwrap()["paths"], json!(["anterior"]));
        cancel.store(false, Ordering::Relaxed);
        run(&core, "indexBuild", &root, "", &cancel).unwrap();
        assert_eq!(lookup(&path, "").unwrap()["paths"], json!(["nuevo"]));
        fs::rename(root.join("nuevo"), root.join("tentativo")).unwrap();
        let mut db = Connection::open(&path).unwrap();
        let mut checked = 0;
        let result = update(
            &mut db,
            &root,
            &mut || {
                checked += 1;
                if checked >= 5 {
                    Err("Índice cancelado".into())
                } else {
                    Ok(())
                }
            },
            &mut |_, _| {},
        );
        assert!(result.is_err());
        assert_eq!(lookup(&path, "").unwrap()["paths"], json!(["nuevo"]));
        assert_eq!(
            run(&core, "indexBuild", &root, "", &cancel).unwrap()["added"],
            1
        );
        assert_eq!(lookup(&path, "").unwrap()["paths"], json!(["tentativo"]));
    }

    #[test]
    fn automatic_refresh_respects_consent_age_and_existing_indexes() {
        use std::time::{Duration, SystemTime};
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        fs::create_dir(&home).unwrap();
        let core = ExplorerCore::with_dirs(
            home.clone(),
            tmp.path().join("config"),
            tmp.path().join("cache"),
        )
        .unwrap();
        let cancel = AtomicBool::new(false);
        let invoke = |mode| run(&core, mode, &home, "", &cancel).unwrap();
        assert_eq!(invoke("indexRefresh")["skipped"], true);
        assert!(!core.cache_dir.join("name-indexes").exists());
        fs::write(home.join("uno"), "1").unwrap();
        assert_eq!(invoke("indexBuild")["total"], 1);
        fs::write(home.join("dos"), "2").unwrap();
        let opt_in = json!({"performance":"custom","performanceCustom":{"refreshIndexes":true}});
        core.resources.configure(&opt_in);
        assert_eq!(invoke("indexRefresh")["skipped"], true);
        let db = fs::read_dir(core.cache_dir.join("name-indexes"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        fs::File::open(&db)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(90000))
            .unwrap();
        core.resources.configure(&json!({}));
        assert_eq!(invoke("indexRefresh")["skipped"], true);
        assert_eq!(invoke("indexSearch")["total"], 1);
        core.resources.configure(&opt_in);
        if core.resources.may_refresh_index(&home) {
            assert_eq!(invoke("indexRefresh")["total"], 2);
            assert_eq!(invoke("indexSearch")["total"], 2);
        } else {
            assert_eq!(invoke("indexRefresh")["skipped"], true);
        }
    }

    #[test]
    fn name_index_is_literal_and_only_replaced_by_completed_scans() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("files");
        fs::create_dir(&root).unwrap();
        let core = ExplorerCore::with_dirs(
            root.clone(),
            temp.path().join("config"),
            temp.path().join("cache"),
        )
        .unwrap();
        fs::write(root.join("Árbol_1"), "primero").unwrap();
        let cancel = AtomicBool::new(false);
        run(&core, "indexBuild", &root, "", &cancel).unwrap();
        assert_eq!(
            run(&core, "indexSearch", &root, "ÁRBOL_", &cancel).unwrap()["paths"],
            json!(["Árbol_1"])
        );
        assert_eq!(
            run(&core, "indexSearch", &root, "%", &cancel).unwrap()["paths"],
            json!([])
        );
        cancel.store(true, Ordering::Relaxed);
        assert!(run(&core, "indexBuild", &root, "", &cancel).is_err());
        cancel.store(false, Ordering::Relaxed);
        assert_eq!(
            run(&core, "indexSearch", &root, "", &cancel).unwrap()["total"],
            1
        );
        run(&core, "indexRemove", &root, "", &cancel).unwrap();
        assert_eq!(
            run(&core, "indexSearch", &root, "", &cancel).unwrap()["indexed"],
            false
        );
    }
}
