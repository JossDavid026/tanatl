//! User-created name indexes. A reader sees either the old snapshot or the
//! complete replacement. A cancelled scan never publishes a partial index.
use crate::ExplorerCore;
use rusqlite::{params, Connection, OpenFlags};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::ffi::OsStrExt,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

pub fn run(
    core: &ExplorerCore,
    mode: &str,
    root: &Path,
    query: &str,
    cancel: &AtomicBool,
) -> Result<Value, String> {
    if !root.is_absolute() {
        return Err("Selecciona una carpeta absoluta".into());
    }
    let key = format!("{:x}", Sha256::digest(root.as_os_str().as_bytes()));
    let dir = core.cache_dir.join("name-indexes");
    let path = dir.join(format!("{key}.sqlite"));
    let err = |e: rusqlite::Error| e.to_string();
    if mode == "indexSearch" {
        if !path.try_exists().map_err(|e| e.to_string())? {
            return Ok(json!({"indexed":false}));
        }
        let db =
            Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(err)?;
        let (created, total): (i64, i64) = db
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
        let mut stmt=db.prepare("SELECT path FROM names WHERE folded LIKE ?1 ESCAPE '\\' ORDER BY folded LIMIT 1001").map_err(err)?;
        let mut paths = stmt
            .query_map([prefix], |r| r.get::<_, String>(0))
            .map_err(err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(err)?;
        let capped = paths.len() > 1000;
        paths.truncate(1000);
        return Ok(
            json!({"indexed":true,"created":created,"total":total,"paths":paths,"capped":capped}),
        );
    }
    let _guard = core
        .index_writes
        .try_lock()
        .map_err(|_| "Ya se está actualizando un índice")?;
    if mode == "indexRemove" {
        if path.exists() {
            fs::remove_file(path).map_err(|e| e.to_string())?;
        }
        return Ok(json!({"ok":1}));
    }
    if mode == "indexRefresh" {
        // Refresh only a previously selected local index, at most once a day.
        if !path.is_file()
            || !fs::metadata(&path)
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
    if !path.exists()
        && fs::read_dir(&dir)
            .map_err(|e| e.to_string())?
            .filter_map(Result::ok)
            .filter(|e| e.path().extension().is_some_and(|ext| ext == "sqlite"))
            .count()
            >= 16
    {
        return Err("Ya hay 16 índices. Quita uno antes de crear otro.".into());
    }
    let mut next_check = std::time::Instant::now();
    let mut checkpoint = || {
        if cancel.load(Ordering::Relaxed) {
            return Err("Índice cancelado".into());
        }
        if mode == "indexRefresh" && std::time::Instant::now() >= next_check {
            next_check = std::time::Instant::now() + std::time::Duration::from_millis(150);
            if core.resources.defer_refresh() {
                return Err("Actualización del índice aplazada".into());
            }
        }
        Ok(())
    };
    let entries = crate::analysis::inventory(root, &mut checkpoint, None)?;
    let temporary = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
    {
        let mut db = Connection::open(temporary.path()).map_err(err)?;
        db.execute_batch("PRAGMA page_size=4096; PRAGMA max_page_count=8192; CREATE TABLE info(created INTEGER,total INTEGER); CREATE TABLE names(folded TEXT COLLATE NOCASE,path TEXT);").map_err(err)?;
        let tx = db.transaction().map_err(err)?;
        {
            let mut insert = tx.prepare("INSERT INTO names VALUES(?1,?2)").map_err(err)?;
            for p in entries.keys() {
                checkpoint()?;
                let name = p.file_name().unwrap().to_string_lossy().to_lowercase();
                insert
                    .execute(params![name, p.to_str().ok_or("Ruta UTF-8 inválida")?])
                    .map_err(err)?;
            }
        }
        tx.execute_batch("CREATE INDEX by_name ON names(folded)")
            .map_err(err)?;
        tx.execute(
            "INSERT INTO info VALUES(?1,?2)",
            params![chrono::Utc::now().timestamp_millis(), entries.len() as i64],
        )
        .map_err(err)?;
        tx.commit().map_err(err)?;
    }
    checkpoint()?;
    temporary.persist(path).map_err(|e| e.to_string())?;
    Ok(json!({"ok":1,"total":entries.len()}))
}

#[cfg(test)]
mod tests {
    use super::*;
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
