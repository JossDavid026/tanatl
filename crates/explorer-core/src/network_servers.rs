//! A saved endpoint represents one server. SMB shares are entered on demand;
//! SSHFS mounts the remote filesystem root once.
use crate::{network, sshfs, storage, ExplorerCore};
use gio::{glib, prelude::*};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Mutex,
    time::Duration,
};

const CONFIG: &str = "network-servers";
const APP: &str = "com.dvguzman.tanatl";
#[derive(Default)]
pub(crate) struct State {
    passwords: Mutex<HashMap<String, String>>,
}
#[derive(Clone, Serialize, Deserialize)]
struct Server {
    id: String,
    name: String,
    #[serde(rename = "type")]
    kind: String,
    host: String,
    port: u16,
    user: String,
    domain: String,
    identity: String,
    wallet: bool,
    policy: String,
    #[serde(default)]
    favorite: bool,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    tailnet: Option<String>,

    #[serde(default)]
    recent: Vec<String>,
    #[serde(default)]
    pins: Vec<FolderPin>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FolderPin {
    share: String,
    parts: Vec<String>,
}
impl FolderPin {
    fn validate(&self, server: &Server) -> Result<(), String> {
        let component = |s: &str| {
            !s.is_empty() && s.len() <= 255 && !matches!(s, "." | "..") && !s.contains(['/', '\0'])
        };
        let valid_share = if server.kind == "sshfs" {
            self.share == "/"
        } else {
            component(&self.share)
                && !self.share.contains('\\')
                && !self.share.chars().any(char::is_control)
        };
        if !valid_share
            || self.parts.len() > 256
            || !self.parts.iter().all(|p| component(p))
            || self.parts.iter().map(|p| p.len() + 1).sum::<usize>() > 4096
        {
            return Err("Ruta de carpeta de red inválida.".into());
        }
        Ok(())
    }
    fn parse(server: &Server, value: &Value) -> Result<Self, String> {
        let pin: Self =
            serde_json::from_value(value.clone()).map_err(|_| "Carpeta de red inválida.")?;
        pin.validate(server)?;
        Ok(pin)
    }
    fn resolve(&self, mount: &Path) -> Result<PathBuf, String> {
        let root = fs::canonicalize(mount).map_err(|_| "El montaje ya no está disponible.")?;
        let path = self
            .parts
            .iter()
            .fold(root.clone(), |path, part| path.join(part));
        let path = fs::canonicalize(path)
            .map_err(|_| "La carpeta de red ya no existe o no está disponible.")?;
        if !path.starts_with(&root) || !path.is_dir() {
            return Err("La carpeta debe estar dentro del recurso de red.".into());
        }
        Ok(path)
    }
}
fn text<'a>(v: &'a Value, key: &str) -> Result<&'a str, String> {
    let value = v[key].as_str().unwrap_or("");
    if value.len() > 255 || value.chars().any(char::is_control) {
        return Err("Campo de conexión no válido.".into());
    }
    Ok(value)
}
fn profile(v: &Value) -> Result<Server, String> {
    let kind = text(v, "type")?;
    if !matches!(kind, "smb" | "sshfs") {
        return Err("Protocolo no compatible.".into());
    }
    let host = network::validate_host(text(v, "host")?)?.to_lowercase();
    let user = text(v, "user")?;
    let domain = if kind == "sshfs" {
        ""
    } else {
        text(v, "domain")?
    };
    let port = v["port"]
        .as_u64()
        .unwrap_or(if kind == "sshfs" { 22 } else { 445 });
    if !(1..=65535).contains(&port) {
        return Err("Puerto no válido.".into());
    }
    let name = text(v, "name")?;
    let identity = text(v, "identity")?;
    if !identity.is_empty() && (kind != "sshfs" || v["wallet"] == true) {
        return Err("Las llaves corresponden al acceso SSHFS por clave pública.".into());
    }
    let id = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&(kind, &host, port, user, domain)).unwrap())
    );
    Ok(Server {
        id,
        name: if name.trim().is_empty() {
            host.clone()
        } else {
            name.trim().into()
        },
        kind: kind.into(),
        host,
        port: port as u16,
        user: user.into(),
        domain: domain.into(),
        identity: identity.into(),
        wallet: v["wallet"] == true,
        policy: policy(v["policy"].as_str().unwrap_or("open"))?,
        favorite: false,
        tags: vec![],
        tailnet: None,
        recent: vec![],
        pins: vec![],
    })
}
fn policy(p: &str) -> Result<String, String> {
    if matches!(p, "manual" | "open" | "login") {
        Ok(p.into())
    } else {
        Err("Modo de conexión no válido.".into())
    }
}
fn read(core: &ExplorerCore) -> Result<Vec<Server>, String> {
    let data = storage::load(&core.config_dir, CONFIG, json!([]))?;
    let list = data.as_array().ok_or("Lista de equipos no válida.")?;
    if list.len() > 128 {
        return Err("Demasiados equipos en la configuración.".into());
    }
    list.iter()
        .map(|v| {
            let s: Server =
                serde_json::from_value(v.clone()).map_err(|_| "Equipo guardado no válido.")?;
            if s.id != profile(v)?.id {
                return Err("La identidad del equipo guardado cambió. Revisa el acceso.".into());
            }
            if s.pins.len() > 128 || s.pins.iter().any(|p| p.validate(&s).is_err()) {
                return Err("La lista de carpetas ancladas es inválida.".into());
            }
            Ok(s)
        })
        .collect()
}
fn update(
    core: &ExplorerCore,
    edit: impl FnOnce(&mut Vec<Server>) -> Result<(), String>,
) -> Result<(), String> {
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(core.config_dir.join("network-servers.lock"))
        .map_err(|e| e.to_string())?;
    lock.lock().map_err(|e| e.to_string())?;
    let mut servers = read(core)?;
    edit(&mut servers)?;
    storage::save(&core.config_dir, CONFIG, &json!(servers))?;
    configure_login(core, servers.iter().any(|s| s.policy == "login"))?;
    Ok(())
}
fn configure_login(core: &ExplorerCore, enabled: bool) -> Result<(), String> {
    let dir = core
        .config_dir
        .parent()
        .ok_or("Carpeta de configuración inválida")?
        .join("autostart");
    let path = dir.join("com.dvguzman.tanatl-network.desktop");
    if enabled {
        const DESKTOP: &[u8] = b"[Desktop Entry]\nType=Application\nName=Tanatl - Red\nTryExec=tanatl\nExec=tanatl --mount-network-at-login\nNoDisplay=true\nTerminal=false\n";
        if fs::read(&path).is_ok_and(|data| data == DESKTOP) {
            return Ok(());
        }
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
        tmp.write_all(DESKTOP).map_err(|e| e.to_string())?;
        tmp.persist(path).map_err(|e| e.to_string())?;
    } else if let Err(e) = fs::remove_file(path) {
        if e.kind() != std::io::ErrorKind::NotFound {
            return Err(e.to_string());
        }
    }
    Ok(())
}
fn wallet(action: &str, s: &Server, password: Option<&str>) -> Result<String, String> {
    let mut cmd = Command::new("secret-tool");
    cmd.arg(action);
    if action == "store" {
        cmd.arg(format!("--label=Tanatl · {}", s.name));
    }
    cmd.args(["application", APP, "server", &s.id])
        .stdin(if password.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd
        .spawn()
        .map_err(|_| "Instala libsecret para usar el llavero del escritorio.")?;
    if let Some(p) = password {
        if let Some(mut input) = child.stdin.take() {
            input
                .write_all(p.as_bytes())
                .map_err(|_| "No se pudo enviar el acceso al llavero.")?;
        }
    }
    let out = child
        .wait_with_output()
        .map_err(|_| "El llavero no respondió.")?;
    if !out.status.success() {
        return Err("Desbloquea el llavero o vuelve a introducir las credenciales.".into());
    }
    String::from_utf8(out.stdout)
        .map(|s| s.trim_end_matches('\n').to_owned())
        .map_err(|_| "Credencial no válida.".into())
}
// SearchItems reports locked matches separately, without requesting a desktop prompt.
fn wallet_ready(s: &Server) -> bool {
    let Ok(bus) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) else {
        return false;
    };
    let attrs = HashMap::from([("application", APP), ("server", s.id.as_str())]);
    bus.call_sync(
        Some("org.freedesktop.secrets"),
        "/org/freedesktop/secrets",
        "org.freedesktop.Secret.Service",
        "SearchItems",
        Some(&(attrs,).to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        3000,
        gio::Cancellable::NONE,
    )
    .ok()
    .is_some_and(|r| r.child_value(0).n_children() > 0)
}
fn open(
    core: &ExplorerCore,
    s: &Server,
    share: Option<&str>,
    quiet: bool,
) -> Result<Value, String> {
    let mut loc = json!(s);
    let cached = core.servers.passwords.lock().unwrap().get(&s.id).cloned();
    if let Some(p) = cached {
        loc["pass"] = json!(p);
    } else if s.wallet {
        if quiet && !wallet_ready(s) {
            return Ok(json!({"ok":0,"code":"wallet","error":"El llavero está bloqueado."}));
        }
        match wallet("lookup", s, None) {
            Ok(p) => loc["pass"] = json!(p),
            Err(e) => return Ok(json!({"ok":0,"code":"wallet","error":e})),
        }
    } else if s.kind == "smb" && !s.user.is_empty() {
        return Ok(json!({"ok":0,"code":"auth","error":"Introduce la contraseña de este equipo."}));
    }
    if s.kind == "sshfs" {
        loc["share"] = json!("/");
        return sshfs::call(core, "netMount", &[loc]).unwrap();
    }
    if let Some(name) = share {
        loc["share"] = json!(name);
    }
    network::call(
        if share.is_some() {
            "netMount"
        } else {
            "netEnumShares"
        },
        &[loc],
    )
    .unwrap()
}
fn get(core: &ExplorerCore, id: &str) -> Result<Server, String> {
    read(core)?
        .into_iter()
        .find(|s| s.id == id)
        .ok_or("Este equipo ya no está guardado.".into())
}
pub(crate) fn call(
    core: &ExplorerCore,
    method: &str,
    args: &[Value],
) -> Option<Result<Value, String>> {
    if !matches!(
        method,
        "netServers"
            | "netServerSave"
            | "netServerDetails"
            | "netServerOpen"
            | "netPinSet"
            | "netFolderOpen"
            | "netServerPolicy"
            | "netServerForget"
            | "netServerRemove"
    ) {
        return None;
    }
    Some((|| {
        if method == "netServers" {
            return Ok(json!({"ok":1,"servers":read(core)?}));
        }
        if method == "netServerSave" {
            let v = args.first().ok_or("Falta el servidor.")?;
            let mut s = profile(v)?;
            let peer = crate::connections::node_id(&v["tailnet"])?;
            s.tailnet = peer.clone();
            let pass = v["pass"].as_str().unwrap_or("");
            if pass.len() > 4096 || pass.chars().any(char::is_control) {
                return Err("Contraseña inválida.".into());
            }
            if !s.identity.is_empty() {
                crate::network_keys::identity_file(core, &s.identity)?;
            }
            if s.policy == "login"
                && !s.wallet
                && (s.kind == "smb" && !s.user.is_empty() || !pass.is_empty())
            {
                return Err("Guarda la contraseña en el llavero o usa una llave SSH para iniciar automáticamente.".into());
            }
            let old = read(core)?.into_iter().find(|p| p.id == s.id);
            if s.wallet && !pass.is_empty() {
                wallet("store", &s, Some(pass))?;
            }
            if s.wallet && pass.is_empty() && !old.as_ref().is_some_and(|p| p.wallet) {
                return Err("Introduce la contraseña que quieres recordar.".into());
            }
            if !s.wallet && old.as_ref().is_some_and(|p| p.wallet) {
                wallet("clear", &s, None)?;
            }
            update(core, |all| {
                if let Some(existing) = all.iter_mut().find(|p| p.id == s.id) {
                    s.favorite = existing.favorite;
                    s.tags = existing.tags.clone();
                    s.tailnet = peer.clone().or_else(|| existing.tailnet.clone());
                    s.recent = existing.recent.clone();
                    s.pins = existing.pins.clone();
                    *existing = s.clone()
                } else {
                    if all.len() >= 128 {
                        return Err("Se alcanzó el límite de equipos guardados.".into());
                    }
                    all.push(s.clone())
                }
                Ok(())
            })?;
            let mut cache = core.servers.passwords.lock().unwrap();
            if s.wallet || !pass.is_empty() || !s.identity.is_empty() {
                cache.remove(&s.id);
            }
            if !s.wallet && !pass.is_empty() {
                cache.insert(s.id.clone(), pass.to_owned());
            }
            return Ok(json!({"ok":1,"server":s}));
        }
        let id = crate::string_arg(args, 0)?;
        let s = get(core, id)?;
        if method == "netServerDetails" {
            let options = args.get(1).ok_or("Faltan las preferencias del equipo")?;
            let tags = crate::connections::tags(&options["tags"])?;
            let favorite = options["favorite"]
                .as_bool()
                .ok_or("Preferencia de favorito inválida")?;
            let node = crate::connections::node_id(&options["tailnet"])?;
            update(core, |all| {
                let server = all
                    .iter_mut()
                    .find(|s| s.id == id)
                    .ok_or("El equipo ya no está guardado")?;
                server.tags = tags;
                server.favorite = favorite;
                server.tailnet = node;
                Ok(())
            })?;
            return Ok(json!({"ok":1}));
        }
        if matches!(method, "netPinSet" | "netFolderOpen") {
            let pin = FolderPin::parse(&s, args.get(1).ok_or("Falta la carpeta.")?)?;
            if method == "netPinSet" {
                let add = args
                    .get(2)
                    .and_then(Value::as_bool)
                    .ok_or("Indica si quieres anclar la carpeta.")?;
                update(core, |all| {
                    let profile = all
                        .iter_mut()
                        .find(|p| p.id == id)
                        .ok_or("El equipo ya no está guardado.")?;
                    if !add {
                        profile.pins.retain(|p| p != &pin);
                    } else if !profile.pins.contains(&pin) {
                        if profile.pins.len() >= 128 {
                            return Err("El equipo ya tiene 128 carpetas ancladas.".into());
                        }
                        profile.pins.push(pin);
                    }
                    Ok(())
                })?;
                return Ok(json!({"ok":1}));
            }
            let mut result = open(core, &s, Some(&pin.share), false)?;
            if result["ok"] == 1 {
                let _guard = core
                    .network_lifecycle
                    .lock()
                    .map_err(|_| "No se pudo verificar el montaje.")?;
                let root = result["mountPath"]
                    .as_str()
                    .ok_or("El equipo no devolvió un montaje.")?;
                require_mount(core, Path::new(root))?;
                result["path"] = json!(pin.resolve(Path::new(root))?);
            }
            return Ok(result);
        }
        if method == "netServerOpen" {
            let share = args.get(1).and_then(Value::as_str);
            let result = open(core, &s, share, false)?;
            if let Some(share) = share.filter(|_| result["ok"] == 1 && s.kind == "smb") {
                if !s.recent.iter().any(|n| n == share) {
                    update(core, |all| {
                        if let Some(p) = all.iter_mut().find(|p| p.id == id) {
                            if !p.recent.iter().any(|n| n == share) {
                                if p.recent.len() >= 64 {
                                    p.recent.remove(0);
                                }
                                p.recent.push(share.into())
                            }
                        }
                        Ok(())
                    })?
                }
            }
            return Ok(result);
        }
        if method == "netServerForget" || method == "netServerRemove" {
            if s.wallet {
                wallet("clear", &s, None)?;
            }
            core.servers.passwords.lock().unwrap().remove(id);
        }
        update(core, |all| {
            if method == "netServerRemove" {
                all.retain(|p| p.id != id);
            } else if let Some(p) = all.iter_mut().find(|p| p.id == id) {
                if method == "netServerPolicy" {
                    let next = policy(crate::string_arg(args, 1)?)?;
                    let password_only = p.kind == "smb" && !p.user.is_empty()
                        || core.servers.passwords.lock().unwrap().contains_key(id);
                    if next == "login" && password_only && !p.wallet {
                        return Err("Recuerda la contraseña en el llavero antes de activar el montaje automático.".into());
                    }
                    p.policy = next;
                } else {
                    p.wallet = false;
                    p.policy = "manual".into()
                }
            }
            Ok(())
        })?;
        Ok(json!({"ok":1}))
    })())
}

// A disconnected SSHFS mount can leave an ordinary local directory behind.
pub(crate) fn require_mount(core: &ExplorerCore, root: &Path) -> Result<(), String> {
    let mounts = if root.starts_with(core.config_dir.join("sshfs/mounts")) {
        sshfs::list_mounted(core)
    } else {
        network::mounted_snapshot().map_err(|_| "No se pudo verificar el montaje de red.")?
    };
    if mounts
        .iter()
        .any(|m| m["path"].as_str().map(Path::new) == Some(root))
    {
        Ok(())
    } else {
        Err("El destino está desconectado. Vuelve a conectar la carpeta de red.".into())
    }
}

pub(crate) fn login(core: &ExplorerCore) -> Result<(), String> {
    let mut pending: Vec<String> = read(core)?
        .into_iter()
        .filter(|p| p.policy == "login")
        .map(|p| p.id)
        .collect();
    if pending.is_empty() {
        return Ok(());
    }
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(core.config_dir.join("network-login.lock"))
        .map_err(|e| e.to_string())?;
    match lock.try_lock() {
        Ok(()) => (),
        Err(std::fs::TryLockError::WouldBlock) => return Ok(()),
        Err(e) => return Err(e.to_string()),
    }
    let events = glib::MainLoop::new(None, false);
    let monitor = gio::NetworkMonitor::default();
    let wake = events.clone();
    let network_signal = monitor.connect_network_changed(move |_, available| {
        if available {
            wake.quit()
        }
    });
    let config = gio::File::for_path(core.config_dir.join("network-servers.json"))
        .monitor_file(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE)
        .ok();
    if let Some(file) = &config {
        let wake = events.clone();
        file.connect_changed(move |_, _, _, _| wake.quit());
    }
    let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).ok();
    let wallet_signal = bus.as_ref().map(|bus| {
        let wake = events.clone();
        bus.signal_subscribe(
            Some("org.freedesktop.secrets"),
            Some("org.freedesktop.DBus.Properties"),
            Some("PropertiesChanged"),
            None,
            Some("org.freedesktop.Secret.Collection"),
            gio::DBusSignalFlags::NONE,
            move |_, _, _, _, _, _| wake.quit(),
        )
    });
    let mut delays = [5, 20, 60, 120].into_iter();
    loop {
        pending.retain(|id| {
            let Ok(s) = get(core, id) else { return false };
            if s.policy != "login" {
                return false;
            }
            let Ok(result) = open(core, &s, None, true) else {
                return false;
            };
            if result["ok"] != 1 {
                return matches!(
                    result["code"].as_str(),
                    Some("offline" | "timeout" | "wallet")
                );
            }
            if s.kind == "smb" {
                for share in &s.recent {
                    if result["shares"]
                        .as_array()
                        .is_some_and(|v| v.iter().any(|n| n == share))
                    {
                        if let Ok(r) = open(core, &s, Some(share), true) {
                            if r["ok"] != 1 {
                                return r["code"] == "offline";
                            }
                        }
                    }
                }
            }
            false
        });
        if pending.is_empty() {
            break;
        }
        // Retry transient startup races, then wait for desktop network, wallet or
        // profile changes. Authentication and host identity failures are terminal.
        let timer = delays.next().map(|seconds| {
            let wake = events.clone();
            let timer = glib::timeout_source_new(
                Duration::from_secs(seconds),
                None,
                glib::Priority::DEFAULT,
                move || {
                    wake.quit();
                    glib::ControlFlow::Break
                },
            );
            timer.attach(None);
            timer
        });
        events.run();
        if let Some(timer) = timer {
            timer.destroy();
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    monitor.disconnect(network_signal);
    if let (Some(bus), Some(signal)) = (bus, wallet_signal) {
        bus.signal_unsubscribe(signal);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_pins_survive_reopening_and_profile_edits() {
        let temp = tempfile::tempdir().unwrap();
        let app = || {
            ExplorerCore::with_dirs(
                temp.path().join("home"),
                temp.path().join("cfg"),
                temp.path().join("cache"),
            )
            .unwrap()
        };
        let a = app();
        let server = json!({"type":"smb","host":"nas.local","user":"u"});
        let id = a.call("netServerSave", json!([server])).unwrap()["server"]["id"].clone();
        let pin = json!({"share":"Fotos","parts":["Familia","Año 2026"]});
        for _ in 0..2 {
            a.call("netPinSet", json!([id, pin, true])).unwrap();
        }
        a.call("netServerSave", json!([server])).unwrap();
        drop(a);
        let b = app();
        assert_eq!(
            b.call("netServers", json!([])).unwrap()["servers"][0]["pins"],
            json!([pin])
        );
        for bad in [
            json!({"share":"../Fotos","parts":[]}),
            json!({"share":"Fotos","parts":[".."]}),
            json!({"share":"Fotos","parts":["/tmp"]}),
        ] {
            assert!(b.call("netPinSet", json!([id, bad, true])).is_err());
        }
        b.call("netPinSet", json!([id, pin, false])).unwrap();
        assert_eq!(
            b.call("netServers", json!([])).unwrap()["servers"][0]["pins"],
            json!([])
        );
    }

    #[test]
    fn resolved_folder_stays_inside_the_mounted_share() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("share");
        fs::create_dir(&root).unwrap();
        std::os::unix::fs::symlink(temp.path(), root.join("outside")).unwrap();
        let pin = FolderPin {
            share: "Fotos".into(),
            parts: vec!["outside".into()],
        };
        assert!(pin.resolve(&root).is_err());
    }

    #[test]
    fn endpoint_credentials_are_scoped_to_protocol_port_user_and_domain() {
        let original = json!({"type":"smb", "host":"nas.local", "user":"owner"});
        let base = profile(&original).unwrap();
        for (field, value) in [
            ("type", json!("sshfs")),
            ("port", json!(1445)),
            ("user", json!("guest")),
            ("domain", json!("work")),
        ] {
            let mut other = original.clone();
            other[field] = value;
            assert_ne!(base.id, profile(&other).unwrap().id);
        }
        let mut same = original;
        same["host"] = json!("NAS.LOCAL");
        same["name"] = json!("Mi NAS");
        assert_eq!(base.id, profile(&same).unwrap().id);
    }

    #[test]
    fn saved_server_exposes_only_metadata_and_rejects_credential_redirection() {
        let temp = tempfile::tempdir().unwrap();
        let core = ExplorerCore::with_dirs(
            temp.path().join("home"),
            temp.path().join("config"),
            temp.path().join("cache"),
        )
        .unwrap();
        let saved = core.call("netServerSave",json!([{"type":"smb","host":"nas.local","user":"user","pass":"test-only","token":"test-only","policy":"open"}])).unwrap();
        assert!(!saved.to_string().contains("test-only"));
        let id = &saved["server"]["id"];
        assert!(core.call("netServerPolicy", json!([id, "login"])).is_err());
        assert!(core
            .call("saveCfg", json!([CONFIG,[{"pass":"test-only"}]]))
            .is_err());
        let mut data = storage::load(&core.config_dir, CONFIG, Value::Null).unwrap();
        assert!(!data.to_string().contains("test-only"));
        data[0]["host"] = json!("other.local");
        storage::save(&core.config_dir, CONFIG, &data).unwrap();
        assert!(core.call("netServerOpen", json!([id])).is_err());
    }

    #[test]
    fn autostart_follows_the_last_opted_in_server() {
        let temp = tempfile::tempdir().unwrap();
        let core = ExplorerCore::with_dirs(
            temp.path().join("home"),
            temp.path().join("config"),
            temp.path().join("cache"),
        )
        .unwrap();
        let desktop = temp
            .path()
            .join("autostart/com.dvguzman.tanatl-network.desktop");
        let mut ids = Vec::new();
        for host in ["one.local", "two.local"] {
            let result = core
                .call(
                    "netServerSave",
                    json!([{"type":"smb","host":host,"policy":"login"}]),
                )
                .unwrap();
            ids.push(result["server"]["id"].clone());
        }
        core.call("netServerPolicy", json!([ids[0], "open"]))
            .unwrap();
        assert!(desktop.is_file());
        core.call("netServerRemove", json!([ids[1]])).unwrap();
        assert!(!desktop.exists());
    }
}
