use crate::{string_arg, ExplorerCore};
use chrono::Utc;
use serde_json::{json, Value};
use std::os::unix::fs::OpenOptionsExt;
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
};

pub(crate) fn call(
    core: &ExplorerCore,
    method: &str,
    args: &[Value],
) -> Option<Result<Value, String>> {
    if matches!(method, "loadCfg" | "saveCfg")
        && matches!(
            args.first().and_then(Value::as_str),
            Some("automation-rules" | "automation-runs" | "connections-system")
        )
    {
        return Some(Err("Utiliza el administrador de la herramienta".into()));
    }
    if matches!(method, "loadCfg" | "saveCfg")
        && args.first().and_then(Value::as_str) == Some("network-servers")
    {
        return Some(Err("Usa las preferencias de equipos de Red.".into()));
    }
    Some(match method {
        "loadCfg" => (|| {
            load(
                &core.config_dir,
                string_arg(args, 0)?,
                args.get(1).cloned().unwrap_or(Value::Null),
            )
        })(),
        "saveCfg" => (|| {
            let name = string_arg(args, 0)?;
            let value = args.get(1).ok_or("Faltan los datos de configuración")?;
            if name == "settings" {
                let _guard = core.settings_write.lock().unwrap();
                let result = save(&core.config_dir, name, value)?;
                core.resources.configure(value);
                Ok(result)
            } else {
                save(&core.config_dir, name, value)
            }
        })(),
        "sessionLoad" => load(&core.config_dir, "session", Value::Null),
        "sessionSave" | "sessionSaveSync" => args
            .first()
            .ok_or_else(|| "Faltan los datos de la sesión".into())
            .and_then(|v| save(&core.config_dir, "session", v)),
        "memoryLoad" => load(
            &core.config_dir,
            "memory",
            json!({"version":1,"favourites":[],"bookmarks":[],"pinnedFolders":[],"cachedFolders":[],"recentPaths":[]}),
        ),
        "memorySave" => (|| {
            let mut data = args
                .first()
                .and_then(Value::as_object)
                .cloned()
                .ok_or("La memoria debe ser un objeto")?;
            data.insert("version".into(), json!(1));
            data.insert(
                "lastSaved".into(),
                json!(Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)),
            );
            save(&core.config_dir, "memory", &Value::Object(data))
        })(),
        _ => return None,
    })
}

fn filename(name: &str) -> Result<String, String> {
    if name.is_empty()
        || name.len() > 80
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(
            "El nombre de configuración no es válido: usa letras, números, guiones bajos y guiones"
                .into(),
        );
    }
    Ok(format!("{name}.json"))
}

pub(crate) fn load(dir: &Path, name: &str, default: Value) -> Result<Value, String> {
    let path = dir.join(filename(name)?);
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(&path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(default),
        Err(e) => return Err(format!("No se pudo leer {}: {e}", path.display())),
    };
    let data: Value = serde_json::from_reader(file)
        .map_err(|e| format!("El JSON de {} no es válido: {e}", path.display()))?;
    if name == "networks" {
        let clean = network_preferences(&data);
        // Migrate legacy Electron preferences before returning them to the renderer.
        if clean != data {
            save(dir, name, &clean)?;
        }
        Ok(clean)
    } else {
        Ok(data)
    }
}

fn network_preferences(data: &Value) -> Value {
    let locations = data["locations"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|location| {
            let mut clean = serde_json::Map::new();
            for field in [
                "type",
                "name",
                "host",
                "share",
                "domain",
                "user",
                "mountPath",
            ] {
                if let Some(value) = location[field].as_str() {
                    clean.insert(field.into(), json!(value));
                }
            }
            if let Some(port) = location["port"]
                .as_u64()
                .filter(|p| (1..=65535).contains(p))
            {
                clean.insert("port".into(), json!(port));
            }
            Value::Object(clean)
        })
        .collect::<Vec<_>>();
    json!({"locations":locations})
}

pub(crate) fn save(dir: &Path, name: &str, data: &Value) -> Result<Value, String> {
    let path = dir.join(filename(name)?);
    if fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(
            "No se puede reemplazar un archivo de configuración que sea un enlace simbólico".into(),
        );
    }
    let mut file = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
    let clean;
    let data = if name == "networks" {
        clean = network_preferences(data);
        &clean
    } else {
        data
    };
    let bytes = serde_json::to_vec_pretty(data).map_err(|e| e.to_string())?;
    file.write_all(&bytes)
        .and_then(|_| file.as_file().sync_all())
        .map_err(|e| e.to_string())?;
    file.persist(&path)
        .map_err(|e| format!("No se pudo guardar {}: {e}", path.display()))?;
    fs::File::open(dir)
        .and_then(|f| f.sync_all())
        .map_err(|e| format!("No se pudo sincronizar la carpeta de configuración: {e}"))?;
    Ok(json!({"ok":1}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn network_passwords_never_persist_and_legacy_credentials_are_removed() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = json!({"token":"temporary-fixture", "locations":[{
            "type":"smb","host":"server","share":"files","user":"fixture",
            "pass":"fixture-only-password","password":"another-fixture",
            "credentials":{"password":"nested-fixture"},"mountPath":"/run/user/1000/gvfs/share"
        }]});
        save(dir.path(), "networks", &legacy).unwrap();
        let saved = fs::read_to_string(dir.path().join("networks.json")).unwrap();
        assert!(!saved.contains("password"));
        assert!(!saved.contains("temporary-fixture"));
        assert!(!saved.contains("nested-fixture"));
        fs::write(dir.path().join("networks.json"), legacy.to_string()).unwrap();
        let clean = load(dir.path(), "networks", Value::Null).unwrap();
        assert_eq!(clean["locations"][0]["host"], "server");
        assert_eq!(clean["locations"][0]["user"], "fixture");
        assert!(clean["locations"][0].get("pass").is_none());
        let migrated: Value =
            serde_json::from_slice(&fs::read(dir.path().join("networks.json")).unwrap()).unwrap();
        assert_eq!(migrated, clean);
    }
    #[test]
    fn validates_names_and_roundtrips_session() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["../escape", "/absolute", "nested/name", "", "..", "x.json"] {
            assert!(save(dir.path(), name, &json!(1)).is_err());
        }
        assert_eq!(
            load(dir.path(), "missing", json!({"fallback":1})).unwrap(),
            json!({"fallback":1})
        );
        let data = json!({"panes":[{"tabs":["/tmp/espacios y ñ"]}]});
        save(dir.path(), "session", &data).unwrap();
        assert_eq!(load(dir.path(), "session", Value::Null).unwrap(), data);
        save(dir.path(), "session", &json!({"tabs":[]})).unwrap();
        assert_eq!(
            load(dir.path(), "session", Value::Null).unwrap(),
            json!({"tabs":[]})
        );
    }
    #[test]
    fn does_not_follow_config_symlinks_or_hide_corruption() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside");
        fs::write(&outside, "secret").unwrap();
        std::os::unix::fs::symlink(&outside, dir.path().join("settings.json")).unwrap();
        assert!(load(dir.path(), "settings", Value::Null).is_err());
        assert!(save(dir.path(), "settings", &json!(1)).is_err());
        assert_eq!(fs::read_to_string(outside).unwrap(), "secret");
        fs::write(dir.path().join("session.json"), "bad json").unwrap();
        assert!(load(dir.path(), "session", Value::Null).is_err());
    }
}
