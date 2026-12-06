use crate::{local_command, ExplorerCore};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{net::IpAddr, path::Path, process::Command, sync::atomic::AtomicBool, time::Duration};

fn private(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, ..] = ip.octets();
            a == 100 && (64..128).contains(&b)
        }
        IpAddr::V6(ip) => ip.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
    }
}
fn status(bytes: &[u8]) -> Result<Value, String> {
    let result: Value = serde_json::from_slice(bytes)
        .map_err(|_| "La versión instalada no devolvió un estado JSON válido")?;
    let state = result["BackendState"]
        .as_str()
        .ok_or("La salida de Tailscale carece de estado")?;
    let mut peers = Vec::new();
    if let Some(records) = result["Peer"].as_object() {
        for p in records.values() {
            let Some(id) = p["ID"]
                .as_str()
                .filter(|id| !id.is_empty() && id.len() <= 128)
            else {
                continue;
            };
            let ips: Vec<_> = p["TailscaleIPs"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str()?.parse::<IpAddr>().ok())
                .filter(private)
                .map(|v| v.to_string())
                .collect();
            if ips.is_empty() {
                continue;
            }
            let name = p["DNSName"]
                .as_str()
                .filter(|s| !s.is_empty())
                .or(p["HostName"].as_str())
                .unwrap_or(id)
                .trim_end_matches('.');
            let seen = p["LastSeen"].as_str().filter(|s| {
                !s.starts_with("0001-") && chrono::DateTime::parse_from_rfc3339(s).is_ok()
            });
            peers.push(json!({"id":id,"name":name,"ips":ips,"online":p["Online"].as_bool(),"lastSeen":seen}));
        }
    } else if state == "Running" && !result["Peer"].is_null() {
        return Err("Lista de dispositivos incompatible".into());
    }
    peers.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    Ok(json!({"ok":1,"state":state,"peers":peers}))
}
fn command(exe: &Path, args: &[&str], cancel: &AtomicBool) -> Result<Vec<u8>, String> {
    let result = local_command::run(
        Command::new(exe).args(args),
        Duration::from_secs(8),
        4 << 20,
        cancel,
    )
    .map_err(|e| format!("Tailscale no está disponible o se interrumpió la consulta · {e}"))?;
    if !result.status.success() {
        return Err("Tailscale no pudo atender la consulta. Comprueba la versión instalada, la sesión y el servicio local".into());
    }
    Ok(result.stdout)
}
fn flags(
    exe: &Path,
    command_name: &str,
    wanted: &[&str],
    cancel: &AtomicBool,
) -> Result<(), String> {
    // Older CLI versions write help to stderr even when exiting successfully.
    let result = local_command::run(
        Command::new(exe).args([command_name, "--help"]),
        Duration::from_secs(5),
        128 << 10,
        cancel,
    )
    .map_err(|e| format!("El ejecutable de Tailscale no está disponible · {e}"))?;
    let raw = [result.stdout, result.stderr].concat();
    let text = String::from_utf8_lossy(&raw);
    if !result.status.success()
        || !wanted.iter().all(|flag| {
            text.split_whitespace()
                .any(|s| s.trim_start_matches('-').split(['=', ',']).next() == Some(flag))
        })
    {
        return Err("Esta versión de Tailscale no ofrece las opciones necesarias".into());
    }
    Ok(())
}
fn tailnet(exe: &Path, opts: &Value, cancel: &AtomicBool) -> Result<Value, String> {
    flags(exe, "status", &["json"], cancel)?;
    let snapshot = status(&command(exe, &["status", "--json"], cancel)?)?;
    if opts["action"] == "list" {
        return Ok(snapshot);
    }
    if opts["action"] != "ping" || snapshot["state"] != "Running" {
        return Err("La Tailnet no está disponible".into());
    }
    let ip = opts["ip"]
        .as_str()
        .ok_or("Falta la dirección del dispositivo seleccionado")?;
    let known = snapshot["peers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p["id"] == opts["id"] && p["ips"].as_array().unwrap().iter().any(|v| v == ip));
    if !known {
        return Err("El dispositivo o su dirección ya no figuran en la Tailnet".into());
    }
    flags(exe, "ping", &["c", "timeout"], cancel)?;
    command(exe, &["ping", "--c=1", "--timeout=4s", ip], cancel)?;
    Ok(json!({"ok":1,"reachable":true,"ip":ip}))
}
pub fn task(_core: &ExplorerCore, opts: &Value, cancel: &AtomicBool) -> Result<Value, String> {
    tailnet(Path::new("tailscale"), opts, cancel)
}

pub(crate) fn tags(v: &Value) -> Result<Vec<String>, String> {
    let mut tags = Vec::new();
    for item in v
        .as_array()
        .filter(|a| a.len() <= 12)
        .ok_or("Hasta doce etiquetas por conexión")?
    {
        let t = item
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 64 && !s.chars().any(char::is_control))
            .ok_or("Etiqueta inválida")?;
        if !tags.iter().any(|i| i == t) {
            tags.push(t.to_owned());
        }
    }
    Ok(tags)
}
pub(crate) fn node_id(v: &Value) -> Result<Option<String>, String> {
    if v.is_null() {
        return Ok(None);
    }
    v.as_str()
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 128
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
        .map(|s| Some(s.to_owned()))
        .ok_or_else(|| "Dispositivo de Tailscale inválido".into())
}

#[derive(serde::Serialize, serde::Deserialize, Clone)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Profile {
    name: String,
    protocol: String,
    host: String,
    port: u16,
    user: String,
    remote_path: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    favorite: bool,
    #[serde(default)]
    tailnet: Option<String>,
    #[serde(default)]
    reconnect: bool,
    #[serde(default)]
    limit_kib: u32,
}
impl Profile {
    fn uri(&self) -> Result<url::Url, String> {
        let host = crate::network::validate_host(&self.host)?;
        if !matches!(self.protocol.as_str(), "nfs" | "davs" | "sftp")
            || self.name.trim().is_empty()
            || self.name.len() > 128
            || self.name.chars().any(char::is_control)
            || self.user.contains([':', '@', '/'])
            || self.user.chars().any(char::is_control)
            || self.user.len() > 128
            || (self.protocol == "nfs" && !self.user.is_empty())
            || self.port == 0
            || !self.remote_path.starts_with('/')
            || self.remote_path.len() > 4096
            || self.remote_path.chars().any(char::is_control)
            || self.remote_path.split('/').any(|n| matches!(n, ".." | "."))
            || self.limit_kib > 1048576
        {
            return Err("Revisa el nombre, el protocolo, el puerto y la ruta remota".into());
        }
        tags(&json!(self.tags))?;
        node_id(&json!(self.tailnet))?;
        let host = if host.contains(':') {
            format!("[{host}]")
        } else {
            host.to_lowercase()
        };
        let mut uri =
            url::Url::parse(&format!("{}://{host}", self.protocol)).map_err(|e| e.to_string())?;
        uri.set_port(Some(self.port))
            .map_err(|_| "Puerto inválido")?;
        uri.set_username(&self.user)
            .map_err(|_| "Usuario inválido")?;
        uri.set_path(&self.remote_path);
        Ok(uri)
    }
}
const STORE: &str = "connections-system";
pub(crate) fn profile_call(
    core: &ExplorerCore,
    method: &str,
    args: &Value,
) -> Result<Value, String> {
    profile_task(core, method, args, None)
}
pub fn profile_task(
    core: &ExplorerCore,
    method: &str,
    args: &Value,
    stop: Option<std::sync::Arc<AtomicBool>>,
) -> Result<Value, String> {
    let _lock = core.tool_preferences.lock().unwrap();
    let mut book =
        crate::storage::load(&core.config_dir, STORE, json!({"version":1,"profiles":[]}))?;
    if book["version"] != 1 {
        return Err("Versión de perfiles no admitida".into());
    }
    let rows = book["profiles"]
        .as_array_mut()
        .ok_or("Catálogo de conexiones dañado")?;
    if method == "connectionList" {
        let mut profiles = Vec::new();
        for row in rows.iter() {
            let profile: Profile = serde_json::from_value(row["profile"].clone())
                .map_err(|_| "Hay un perfil incompatible en el catálogo de conexiones")?;
            let id = format!("{:x}", Sha256::digest(profile.uri()?.as_str()));
            if row["id"] != id {
                return Err("Cambió la identidad guardada de un perfil".into());
            }
            profiles.push(json!({"id":id,"profile":profile,"mountPath":row["mountPath"].as_str()}));
        }
        return Ok(json!({"ok":1,"profiles":profiles}));
    }
    if !core.transfers.available() {
        return Err("Otra instancia administra las conexiones".into());
    }
    if method == "connectionSave" {
        let profile: Profile = serde_json::from_value(args.clone()).map_err(|e| e.to_string())?;
        let uri = profile.uri()?;
        let id = format!("{:x}", Sha256::digest(uri.as_str()));
        let previous = rows.iter().position(|r| r["id"] == id);
        let mut row = json!({"id":id,"profile":profile});
        if let Some(i) = previous {
            row["mountPath"] = rows[i]["mountPath"].clone();
            rows[i] = row;
        } else {
            if rows.len() >= 128 {
                return Err("Se alcanzó el límite de perfiles".into());
            }
            rows.push(row);
        }
        crate::storage::save(&core.config_dir, STORE, &book)?;
        return Ok(json!({"ok":1,"id":id}));
    }
    let id = args["id"]
        .as_str()
        .ok_or("Falta el identificador del perfil")?;
    let i = rows
        .iter()
        .position(|r| r["id"] == id)
        .ok_or("El perfil ya no existe")?;
    if method == "connectionRemove" {
        rows.remove(i);
        return crate::storage::save(&core.config_dir, STORE, &book);
    }
    let spec = rows[i]["profile"].clone();
    let profile: Profile = serde_json::from_value(spec.clone()).map_err(|e| e.to_string())?;
    let uri = profile.uri()?;
    drop(_lock);
    let cancelled = || {
        stop.as_ref()
            .is_some_and(|v| v.load(std::sync::atomic::Ordering::Acquire))
    };
    let mut attempt = 0;
    let mounted = loop {
        if cancelled() {
            return Err("Conexión cancelada".into());
        }
        let current = crate::storage::load(&core.config_dir, STORE, Value::Null)?;
        if !current["profiles"]
            .as_array()
            .is_some_and(|rs| rs.iter().any(|r| r["id"] == id && r["profile"] == spec))
        {
            return Err("Cambió el perfil durante la conexión".into());
        }
        let result =
            crate::desktop_tools::mount_system(uri.as_str(), &profile.protocol, stop.clone())?;
        if result["ok"] != 0 {
            break result;
        }
        if !profile.reconnect || result["code"] != "offline" || attempt >= 3 {
            return Err(result["error"]
                .as_str()
                .unwrap_or("No se pudo conectar")
                .into());
        }
        let delay = Duration::from_secs(2 << attempt);
        let since = std::time::Instant::now();
        while since.elapsed() < delay {
            if cancelled() {
                return Err("Reconexión cancelada".into());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        attempt += 1;
    };
    let _lock = core.tool_preferences.lock().unwrap();
    let mut book = crate::storage::load(&core.config_dir, STORE, Value::Null)?;
    if let Some(entry) = book["profiles"].as_array_mut().and_then(|rows| {
        rows.iter_mut()
            .find(|r| r["id"] == id && r["profile"] == spec)
    }) {
        entry["mountPath"] = mounted["path"].clone();
        crate::storage::save(&core.config_dir, STORE, &book)?;
    }
    Ok(mounted)
}

/// A stale path may only slow a transfer. It never grants access to a mount.
pub(crate) fn rate(
    config: &Path,
    paths: impl Iterator<Item = std::path::PathBuf>,
) -> Result<u64, String> {
    let book = crate::storage::load(config, STORE, Value::Null)?;
    let Some(rows) = book["profiles"].as_array() else {
        return Ok(0);
    };
    let paths: Vec<_> = paths.collect();
    Ok(rows
        .iter()
        .filter(|r| {
            r["mountPath"]
                .as_str()
                .is_some_and(|p| paths.iter().any(|path| path.starts_with(p)))
        })
        .filter_map(|r| {
            r["profile"]["limitKib"]
                .as_u64()
                .filter(|n| *n > 0 && *n <= 1048576)
        })
        .min()
        .unwrap_or(0))
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};
    #[test]
    fn system_profiles_round_trip_without_credentials_and_limits_use_component_boundaries() {
        let tmp = tempfile::tempdir().unwrap();
        let core = ExplorerCore::with_dirs(
            tmp.path().join("home"),
            tmp.path().join("cfg"),
            tmp.path().join("cache"),
        )
        .unwrap();
        let mut profile = json!({"protocol":"davs","name":"Documentos","host":"nas.example","port":443,"user":"david","remotePath":"/datos","favorite":true,"tags":["Casa"],"reconnect":true,"limitKib":256});
        let id = profile_call(&core, "connectionSave", &profile).unwrap()["id"].clone();
        profile["password"] = json!("private fixture");
        assert!(profile_call(&core, "connectionSave", &profile).is_err());
        profile.as_object_mut().unwrap().remove("password");
        profile["protocol"] = json!("http");
        assert!(profile_call(&core, "connectionSave", &profile).is_err());
        assert!(core.call("saveCfg", json!([STORE, {}])).is_err());
        let mut book = crate::storage::load(&core.config_dir, STORE, Value::Null).unwrap();
        assert!(!book.to_string().contains("private fixture"));
        book["profiles"][0]["mountPath"] = json!(tmp.path().join("drive"));
        crate::storage::save(&core.config_dir, STORE, &book).unwrap();
        assert_eq!(
            rate(
                &core.config_dir,
                [tmp.path().join("drive/sub/file")].into_iter()
            )
            .unwrap(),
            256
        );
        assert_eq!(
            rate(
                &core.config_dir,
                [tmp.path().join("drive2/file")].into_iter()
            )
            .unwrap(),
            0
        );
        profile_call(&core, "connectionRemove", &json!({"id":id})).unwrap();
        assert!(
            profile_call(&core, "connectionList", &Value::Null).unwrap()["profiles"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }
    #[test]
    fn tailnet_filters_secrets_addresses_and_peers_before_ping() {
        let tmp = tempfile::tempdir().unwrap();
        let exe = tmp.path().join("tailscale");
        let cancel = AtomicBool::new(false);
        assert!(tailnet(&exe, &json!({"action":"list"}), &cancel).is_err());
        let input = json!({"BackendState":"Running","Self":{"Private":"omit"},"Peer":{"key":{"ID":"node1","DNSName":"equipo.example.","Online":false,"LastSeen":"2026-12-05T10:00:00Z","TailscaleIPs":["100.100.10.1","fd7a:115c:a1e0::1","8.8.8.8"],"PublicKey":"sensitive fixture"}}});
        fs::write(&exe,format!("#!/bin/sh\\ncase \"$1 $2\" in\\n'status --help') echo --json;;\\n'ping --help') echo --c --timeout;;\\n'status --json') echo '{}' ;;\\n'ping --c=1') test \"$4\" = '100.100.10.1';;\\n*) exit 4;; esac\\n",input).replace("\\n","\n")).unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o700)).unwrap();
        let s = tailnet(&exe, &json!({"action":"list"}), &cancel).unwrap();
        assert_eq!(s["peers"][0]["online"], false);
        assert_eq!(s["peers"][0]["ips"].as_array().unwrap().len(), 2);
        assert!(!s.to_string().contains("sensitive"));
        assert!(tailnet(
            &exe,
            &json!({"action":"ping","id":"node1","ip":"8.8.8.8"}),
            &cancel
        )
        .is_err());
        assert_eq!(
            tailnet(
                &exe,
                &json!({"action":"ping","id":"node1","ip":"100.100.10.1"}),
                &cancel
            )
            .unwrap()["reachable"],
            true
        );
    }
}
