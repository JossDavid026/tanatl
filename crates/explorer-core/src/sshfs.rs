//! Linux SSHFS mounts with explicit host-key confirmation and in-memory credentials.
mod process;
mod trust;

use crate::ExplorerCore;
use process::{Running, TIMEOUT};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    net::{IpAddr, TcpStream, ToSocketAddrs},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex,
    },
    thread,
    time::{Duration, Instant},
};

static ACTIVE_REQUESTS: AtomicUsize = AtomicUsize::new(0);
static MOUNT_LOCK: Mutex<()> = Mutex::new(());
const MAX_MOUNTS: usize = 16;

pub(crate) fn call(
    core: &ExplorerCore,
    method: &str,
    args: &[Value],
) -> Option<Result<Value, String>> {
    if !matches!(
        method,
        "netMount" | "netEnumShares" | "netProbe" | "netTrustHost"
    ) || args
        .first()
        .and_then(|value| value.get("type"))
        .and_then(Value::as_str)
        != Some("sshfs")
    {
        return None;
    }
    let result = (|| -> Result<Value, Value> {
        let loc = Location::parse(&args[0], matches!(method, "netMount" | "netEnumShares"))?;
        let _request = Request::acquire()?;
        if method == "netProbe" {
            return Ok(probe(&loc));
        }
        let directory = core.config_dir.join("sshfs");
        if directory
            .to_string_lossy()
            .contains([',', '%', '$', '"', '\\'])
            || directory.to_string_lossy().chars().any(char::is_control)
        {
            return Err(failure("config"));
        }
        private_dir(&directory).map_err(|_| failure("config"))?;
        if method == "netTrustHost" {
            return Ok(trust::confirm(&directory, &loc, &args[0]));
        }
        let key = trust::check(&directory, &loc)?;
        if method == "netEnumShares" {
            enumerate(core, &directory, &loc, &key)
        } else {
            mount(core, &directory, &loc, &key)
        }
    })();
    Some(Ok(result.unwrap_or_else(|error| error)))
}

struct Request;
impl Request {
    fn acquire() -> Result<Self, Value> {
        if ACTIVE_REQUESTS
            .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                (count < 3).then_some(count + 1)
            })
            .is_err()
        {
            return Err(failure("busy"));
        }
        Ok(Self)
    }
}
impl Drop for Request {
    fn drop(&mut self) {
        ACTIVE_REQUESTS.fetch_sub(1, Ordering::AcqRel);
    }
}

struct Location {
    host: String,
    port: u16,
    user: String,
    password: String,
    remote: String,
    identity: String,
}
impl Location {
    fn parse(value: &Value, require_user: bool) -> Result<Self, Value> {
        let text = |name: &str| -> Result<String, Value> {
            match value.get(name) {
                None | Some(Value::Null) => Ok(String::new()),
                Some(Value::String(text))
                    if text.len() <= 4096 && !text.chars().any(char::is_control) =>
                {
                    Ok(text.clone())
                }
                _ => Err(failure("badinput")),
            }
        };
        let host = text("host")?;
        let host = host
            .trim()
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_ascii_lowercase();
        if host.parse::<IpAddr>().is_err()
            && (host.is_empty()
                || host.len() > 253
                || !host
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b".-_".contains(&byte))
                || host.split('.').any(|label| {
                    label.is_empty()
                        || label.len() > 63
                        || label.starts_with('-')
                        || label.ends_with('-')
                }))
        {
            return Err(failure("badinput"));
        }
        let user = text("user")?;
        if (require_user && user.is_empty())
            || user.len() > 256
            || !user
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
            || user.starts_with('-')
        {
            return Err(failure("badinput"));
        }
        let port = match value.get("port") {
            None | Some(Value::Null) => 22,
            Some(port) => port
                .as_u64()
                .filter(|port| *port > 0 && *port <= 65535)
                .ok_or_else(|| failure("badinput"))? as u16,
        };
        let remote: String = match text("share")?.as_str() {
            "" => ".".into(),
            path => path.into(),
        };
        if remote.len() > 1024
            || remote.contains(['\\', ':'])
            || remote.split('/').any(|part| part == "..")
            || (remote.starts_with('-'))
        {
            return Err(failure("badinput"));
        }
        Ok(Self {
            host,
            port,
            user,
            password: text("pass")?,
            remote,
            identity: text("identity")?,
        })
    }
    fn id(&self) -> String {
        format!(
            "{:x}",
            Sha256::digest(format!(
                "{}\0{}\0{}\0{}",
                self.host, self.port, self.user, self.remote
            ))
        )[..32]
            .into()
    }
    fn source(&self) -> String {
        format!(
            "{}@[{}]:{}",
            self.user,
            self.host,
            if self.remote == "." { "" } else { &self.remote }
        )
    }
}

pub(super) fn failure(code: &str) -> Value {
    let message = match code {
        "badinput" => "Revisa el servidor, puerto, usuario y carpeta SSH.",
        "auth" => "No se aceptó la autenticación SSH. Revisa el usuario y contraseña o la llave disponible en tu agente SSH.",
        "hostkeychanged" => "La llave SSH del servidor cambió. La conexión fue bloqueada; verifica el cambio con el administrador antes de continuar.",
        "trustexpired" => "La confirmación de la huella SSH caducó. Pulsa Ver carpetas para comprobarla de nuevo.",
        "config" => "No se pudo abrir el almacenamiento privado de SSHFS de forma segura.",
        "proto" => "SSHFS no está disponible. Instala sshfs, OpenSSH y fusermount3 para conectar.",
        "fuse" => "No se pudo crear el montaje SSHFS. Comprueba que FUSE está disponible para tu usuario.",
        "noshare" => "Esa carpeta SSH ya no está disponible. Pulsa Ver carpetas para actualizar la lista.",
        "busy" => "Hay varias conexiones SSH en curso. Espera un momento y vuelve a intentar.",
        "limit" => "La respuesta SSH excedió el límite permitido. Elige una carpeta con menos entradas.",
        "timeout" => "El servidor SSH tardó demasiado en responder. Revisa la conexión y vuelve a intentar.",
        _ => "No fue posible contactar al servidor SSH. Revisa el servidor y el puerto.",
    };
    json!({"ok":0,"code":code,"error":message})
}

fn probe(loc: &Location) -> Value {
    // DNS is isolated too: a stalled system resolver must not retain an API worker.
    let host = loc.host.clone();
    let port = loc.port;
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    thread::spawn(move || {
        let result = (host.as_str(), port)
            .to_socket_addrs()
            .ok()
            .map(|addresses| addresses.take(8).collect::<Vec<_>>())
            .unwrap_or_default();
        let _ = sender.send(result);
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    if let Ok(addresses) = receiver.recv_timeout(Duration::from_secs(3)) {
        for address in addresses {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            if TcpStream::connect_timeout(&address, remaining.min(Duration::from_secs(1))).is_ok() {
                return json!({"ok":1,"host":loc.host,"port":loc.port});
            }
        }
    }
    failure("offline")
}

pub(super) fn private_dir(path: &Path) -> Result<(), String> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let mut builder = fs::DirBuilder::new();
            builder.mode(0o700);
            builder.create(path).map_err(|_| "config")?;
            fs::symlink_metadata(path).map_err(|_| "config")?
        }
        Err(_) => return Err("config".into()),
    };
    if !meta.is_dir()
        || meta.uid() != rustix::process::getuid().as_raw()
        || meta.mode() & 0o077 != 0
    {
        return Err("config".into());
    }
    Ok(())
}
pub(super) fn private_file(path: &Path) -> Result<File, String> {
    let file = OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(path)
        .map_err(|_| "config")?;
    let meta = file.metadata().map_err(|_| "config")?;
    if !meta.is_file()
        || meta.uid() != rustix::process::getuid().as_raw()
        || meta.mode() & 0o077 != 0
        || meta.nlink() != 1
    {
        return Err("config".into());
    }
    Ok(file)
}

fn mounts_root(core: &ExplorerCore) -> Result<PathBuf, Value> {
    // Live mounts must never live beneath a cache that a cleaner may traverse.
    let private = core.config_dir.join("sshfs");
    private_dir(&private).map_err(|_| failure("config"))?;
    let root = private.join("mounts");
    private_dir(&root).map_err(|_| failure("config"))?;
    Ok(root)
}
fn mount(
    core: &ExplorerCore,
    directory: &Path,
    loc: &Location,
    key: &trust::HostKey,
) -> Result<Value, Value> {
    let _lock = MOUNT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = mounts_root(core)?;
    let id = loc.id();
    let path = root.join(&id);
    let source = format!("fluent-sshfs-{id}");
    if mounted(&path, &source) {
        if Running::spawn(
            Command::new("stat").args(["--format=%F", "--"]).arg(&path),
            None,
        )
        .and_then(|process| process.finish(Duration::from_secs(3)))
        .is_ok()
        {
            return Ok(mount_result(loc, &path));
        }
        if !unmount(&path) {
            return Err(failure("fuse"));
        }
    }
    if any_mount_at(&path) {
        return Err(failure("fuse"));
    }
    if managed_mount_count(&root) >= MAX_MOUNTS {
        return Err(failure("limit"));
    }
    private_dir(&path).map_err(|_| failure("config"))?;
    let running = start(core, directory, loc, key, &path, &source)?;
    let metadata = json!({"path":path,"mountPath":path,"type":"sshfs","host":loc.host,"port":loc.port,"user":loc.user,"share":loc.remote,"name":format!("{} — {}", loc.host, loc.remote)});
    let metadata_file = root.join(format!("{id}.json"));
    let persist = (|| -> Result<(), String> {
        let mut file = private_file(&metadata_file)?;
        file.set_len(0).map_err(|_| "config")?;
        file.write_all(metadata.to_string().as_bytes())
            .map_err(|_| "config")?;
        file.sync_all().map_err(|_| "config")?;
        Ok(())
    })();
    if persist.is_err() {
        let mut running = running;
        let _ = unmount(&path);
        running.stop();
        return Err(failure("config"));
    }
    running.detach();
    Ok(mount_result(loc, &path))
}
fn mount_result(loc: &Location, path: &Path) -> Value {
    let mut uri = url::Url::parse("sshfs://localhost").unwrap();
    let _ = uri.set_host(Some(&loc.host));
    let _ = uri.set_port(Some(loc.port));
    let _ = uri.set_username(&loc.user);
    uri.set_path(&loc.remote);
    json!({"ok":1,"type":"sshfs","mountPath":path,"uri":uri.to_string()})
}

struct BrowseDirectory(PathBuf);
impl BrowseDirectory {
    fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for BrowseDirectory {
    fn drop(&mut self) {
        // A failed unmount must never turn recursive temporary-directory cleanup
        // into deletion of the remote home. rmdir only removes an empty local dir
        // and fails with EBUSY while anything remains mounted here.
        let _ = fs::remove_dir(&self.0);
    }
}

fn enumerate(
    core: &ExplorerCore,
    directory: &Path,
    loc: &Location,
    key: &trust::HostKey,
) -> Result<Value, Value> {
    let root = mounts_root(core)?;
    let temporary = tempfile::Builder::new()
        .prefix("browse-")
        .tempdir_in(&root)
        .map_err(|_| failure("config"))?;
    fs::set_permissions(temporary.path(), fs::Permissions::from_mode(0o700))
        .map_err(|_| failure("config"))?;
    let temporary = BrowseDirectory(temporary.keep());
    let home = Location {
        host: loc.host.clone(),
        user: loc.user.clone(),
        port: loc.port,
        password: loc.password.clone(),
        remote: ".".into(),
        identity: loc.identity.clone(),
    };
    let mut running = start(
        core,
        directory,
        &home,
        key,
        temporary.path(),
        "fluent-sshfs-browse",
    )?;
    let result = Running::spawn(
        Command::new("find").arg(temporary.path()).args([
            "-mindepth",
            "1",
            "-maxdepth",
            "1",
            "-type",
            "d",
            "-printf",
            "%f\\0",
        ]),
        None,
    )
    .and_then(|process| process.finish(TIMEOUT));
    let unmounted = unmount(temporary.path());
    running.stop();
    if !unmounted {
        return Err(failure("fuse"));
    }
    let bytes = result.map_err(|code| failure(&code))?;
    let mut names = bytes
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
        .filter_map(|name| std::str::from_utf8(name).ok())
        .filter(|name| {
            !name.chars().any(char::is_control)
                && !name.contains(['/', '\\', ':'])
                && *name != "."
                && *name != ".."
                && !name.starts_with('-')
        })
        .map(str::to_string)
        .collect::<Vec<_>>();
    names.sort();
    names.dedup();
    names.truncate(256);
    let mut shares = vec![".".to_string(), "/".to_string()];
    shares.extend(names);
    Ok(json!({"ok":1,"shares":shares}))
}

fn start(
    core: &ExplorerCore,
    directory: &Path,
    loc: &Location,
    key: &trust::HostKey,
    path: &Path,
    source: &str,
) -> Result<Running, Value> {
    let mut command = Command::new("sshfs");
    command.args(["-f", "-F", "/dev/null", "-p", &loc.port.to_string()]);
    for option in [
        "StrictHostKeyChecking=yes".to_string(),
        format!(
            "UserKnownHostsFile=\"{}\"",
            trust::known_file(directory).display()
        ),
        "GlobalKnownHostsFile=/dev/null".into(),
        "UpdateHostKeys=no".into(),
        "VerifyHostKeyDNS=no".into(),
        "ConnectTimeout=7".into(),
        "ConnectionAttempts=1".into(),
        "ServerAliveInterval=5".into(),
        "ServerAliveCountMax=2".into(),
        "NumberOfPasswordPrompts=1".into(),
        "PermitLocalCommand=no".into(),
        "idmap=user".into(),
        "nosuid".into(),
        "nodev".into(),
        format!("fsname={source}"),
        format!(
            "HostKeyAlgorithms={}",
            if key.kind == "ssh-rsa" {
                "rsa-sha2-512"
            } else {
                &key.kind
            }
        ),
    ] {
        command.arg("-o").arg(option);
    }
    if loc.password.is_empty() {
        if let Some(agent) = crate::network_keys::agent_socket() {
            command.env("SSH_AUTH_SOCK", agent);
        }
        if core
            .home_dir
            .to_string_lossy()
            .contains([',', '%', '$', '"', '\\'])
            || core
                .home_dir
                .to_string_lossy()
                .chars()
                .any(char::is_control)
        {
            return Err(failure("config"));
        }
        let defaults = [
            "id_ed25519",
            "id_ecdsa",
            "id_rsa",
            "id_ed25519_sk",
            "id_ecdsa_sk",
        ];
        let explicit = [loc.identity.as_str()];
        let names = if loc.identity.is_empty() {
            defaults.as_slice()
        } else {
            crate::network_keys::identity_file(core, &loc.identity)
                .map_err(|_| failure("config"))?;
            command.args(["-o", "IdentitiesOnly=yes"]);
            explicit.as_slice()
        };
        for name in names {
            command.arg("-o").arg(format!(
                "IdentityFile=\"{}\"",
                core.home_dir.join(".ssh").join(name).display()
            ));
        }
        command.args([
            "-o",
            "BatchMode=yes",
            "-o",
            "PreferredAuthentications=publickey",
        ]);
    } else {
        command.args([
            "-o",
            "password_stdin",
            "-o",
            "PubkeyAuthentication=no",
            "-o",
            "PreferredAuthentications=password",
        ]);
    }
    command.arg(loc.source()).arg(path);
    let mut running = Running::spawn(
        &mut command,
        (!loc.password.is_empty()).then_some(loc.password.as_str()),
    )
    .map_err(|code| failure(&code))?;
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if mounted(path, source) {
            let ready = Running::spawn(
                Command::new("stat").args(["--format=%F", "--"]).arg(path),
                None,
            )
            .and_then(|probe| probe.finish(deadline.saturating_duration_since(Instant::now())));
            if ready.is_ok() && matches!(running.poll(), Ok(None)) {
                return Ok(running);
            }
            thread::sleep(Duration::from_millis(30));
            let code = process::classify(&running.bytes());
            let _ = unmount(path);
            running.stop();
            return Err(failure(&code));
        }
        if running.overflowed() {
            running.stop();
            let _ = unmount(path);
            return Err(failure("limit"));
        }
        match running.poll() {
            Ok(Some(_)) => {
                thread::sleep(Duration::from_millis(20));
                let code = process::classify(&running.bytes());
                running.stop();
                let _ = unmount(path);
                return Err(failure(&code));
            }
            Err(_) => {
                running.stop();
                let _ = unmount(path);
                return Err(failure("offline"));
            }
            _ if Instant::now() >= deadline => {
                let _ = unmount(path);
                running.stop();
                return Err(failure("timeout"));
            }
            _ => thread::sleep(Duration::from_millis(25)),
        }
    }
}

fn unmount(path: &Path) -> bool {
    Running::spawn(
        Command::new("fusermount3").args(["-u", "--"]).arg(path),
        None,
    )
    .and_then(|process| process.finish(Duration::from_secs(3)))
    .is_ok()
}
fn mount_entries() -> Vec<(PathBuf, String)> {
    parse_mount_entries(&fs::read_to_string("/proc/self/mountinfo").unwrap_or_default())
}

fn parse_mount_entries(contents: &str) -> Vec<(PathBuf, String)> {
    contents
        .lines()
        .filter_map(|line| {
            let (left, right) = line.split_once(" - ")?;
            let fields = left.split_whitespace().collect::<Vec<_>>();
            let remote = right.split_whitespace().collect::<Vec<_>>();
            if fields.len() < 5 || remote.len() < 2 || remote[0] != "fuse.sshfs" {
                return None;
            }
            Some((
                PathBuf::from(unescape_mount(fields[4])),
                unescape_mount(remote[1]),
            ))
        })
        .collect()
}
fn unescape_mount(text: &str) -> String {
    text.replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
}
fn any_mount_at(path: &Path) -> bool {
    fs::read_to_string("/proc/self/mountinfo")
        .unwrap_or_default()
        .lines()
        .any(|line| {
            line.split_whitespace()
                .nth(4)
                .map(unescape_mount)
                .is_some_and(|mount| Path::new(&mount) == path)
        })
}
fn mounted(path: &Path, source: &str) -> bool {
    mount_entries()
        .iter()
        .any(|(mount, device)| mount == path && device == source)
}
fn managed_mount_count(root: &Path) -> usize {
    mount_entries()
        .iter()
        .filter(|(mount, device)| {
            mount.parent() == Some(root) && device.starts_with("fluent-sshfs-")
        })
        .count()
}

pub(crate) fn list_mounted(core: &ExplorerCore) -> Vec<Value> {
    let root = core.config_dir.join("sshfs").join("mounts");
    if !existing_private_dir(&core.config_dir.join("sshfs")) || !existing_private_dir(&root) {
        return Vec::new();
    }
    mount_entries()
        .into_iter()
        .filter_map(|(path, source)| owned_mount_entry(&root, &path, &source))
        .collect()
}

fn existing_private_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| {
        meta.is_dir()
            && meta.uid() == rustix::process::getuid().as_raw()
            && meta.mode() & 0o077 == 0
    })
}

fn owned_mount_entry(root: &Path, path: &Path, source: &str) -> Option<Value> {
    let id = source.strip_prefix("fluent-sshfs-")?;
    if path.parent() != Some(root)
        || path.file_name()?.to_str()? != id
        || id.len() != 32
        || !id.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return None;
    }
    // Status is read-only: don't create missing metadata or follow links, FIFOs,
    // or devices. O_NONBLOCK prevents a replaced FIFO from trapping the worker.
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(root.join(format!("{id}.json")))
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file()
        || meta.uid() != rustix::process::getuid().as_raw()
        || meta.mode() & 0o077 != 0
        || meta.nlink() != 1
        || meta.len() > 8192
    {
        return None;
    }
    let mut contents = String::new();
    (&mut file).take(8193).read_to_string(&mut contents).ok()?;
    if contents.len() > 8192 {
        return None;
    }
    let value: Value = serde_json::from_str(&contents).ok()?;
    let loc = Location::parse(&value, true).ok()?;
    if loc.id() != id || value["path"].as_str() != path.to_str() {
        return None;
    }
    Some(
        json!({"path":path,"mountPath":path,"type":"sshfs","host":loc.host,"port":loc.port,"user":loc.user,"share":loc.remote,"name":format!("{} — {}", loc.host, loc.remote),"status":"mounted","canUnmount":true}),
    )
}

fn explicit_unmount_command(path: &Path) -> Command {
    let mut command = Command::new("fusermount3");
    command.args(["-u", "--"]).arg(path);
    command
}

pub(crate) fn unmount_path(core: &ExplorerCore, path: &str) -> Value {
    let Ok(_lock) = MOUNT_LOCK.try_lock() else {
        return json!({"ok":0,"code":"busy","error":"Hay una conexión SSH en curso. Espera a que termine antes de desconectar."});
    };
    if !list_mounted(core)
        .iter()
        .any(|mount| mount["path"].as_str() == Some(path))
    {
        return json!({"ok":0,"code":"notmounted","error":"Esta carpeta no es un montaje SSHFS propio conectado. Actualiza el estado; los montajes externos se administran con su herramienta original."});
    }
    let path_ref = Path::new(path);
    let result = Running::spawn(&mut explicit_unmount_command(path_ref), None)
        .and_then(|process| process.finish(Duration::from_secs(5)));
    match result {
        Ok(_) if !any_mount_at(path_ref) => json!({"ok":1,"path":path,"unmounted":true}),
        Err(code) if code == "timeout" => {
            json!({"ok":0,"code":"timeout","error":"La desconexión SSHFS tardó demasiado. Actualiza el estado antes de volver a intentar."})
        }
        Err(code) if code == "proto" => failure("proto"),
        _ => {
            json!({"ok":0,"code":"busy","error":"No se pudo desconectar SSHFS. Cierra los archivos o terminales que lo utilicen, espera a que terminen las transferencias y vuelve a intentar. El montaje no se desconecta a la fuerza."})
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mounted_snapshot_does_not_create_storage_and_unmount_rejects_local_paths() {
        let temporary = tempfile::tempdir().unwrap();
        let core = ExplorerCore::with_dirs(
            temporary.path().join("home"),
            temporary.path().join("config"),
            temporary.path().join("cache"),
        )
        .unwrap();
        assert!(list_mounted(&core).is_empty());
        assert!(!core.config_dir.join("sshfs").exists());
        for path in ["/", "/tmp", core.config_dir.to_str().unwrap()] {
            assert_eq!(unmount_path(&core, path)["code"], "notmounted");
        }
        assert!(!core.config_dir.join("sshfs").exists());
    }
    #[test]
    fn owned_mount_identity_requires_private_exact_matching_metadata() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("mounts");
        private_dir(&root).unwrap();
        let loc = Location::parse(
            &json!({"host":"example.org","user":"david","share":"photos"}),
            true,
        )
        .unwrap();
        let id = loc.id();
        let path = root.join(&id);
        let source = format!("fluent-sshfs-{id}");
        let metadata = root.join(format!("{id}.json"));
        assert!(owned_mount_entry(&root, &path, &source).is_none());
        assert!(!metadata.exists());
        let value =
            json!({"path":path,"type":"sshfs","host":loc.host,"user":loc.user,"share":loc.remote});
        private_file(&metadata)
            .unwrap()
            .write_all(value.to_string().as_bytes())
            .unwrap();
        let mount = owned_mount_entry(&root, &path, &source).unwrap();
        assert_eq!(mount["canUnmount"], true);
        assert_eq!(mount["status"], "mounted");
        assert!(owned_mount_entry(&root, &path.join("subfolder"), &source).is_none());
        assert!(owned_mount_entry(&root, &path, "external-sshfs").is_none());
        assert!(
            owned_mount_entry(&root, &path, &format!("fluent-sshfs-{}", "a".repeat(32))).is_none()
        );
        fs::set_permissions(&metadata, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(owned_mount_entry(&root, &path, &source).is_none());
        fs::remove_file(&metadata).unwrap();
        std::os::unix::fs::symlink(temporary.path().join("missing"), &metadata).unwrap();
        assert!(owned_mount_entry(&root, &path, &source).is_none());
    }
    #[test]
    fn mount_parser_and_explicit_unmount_never_use_forced_or_lazy_options() {
        let entries = parse_mount_entries("10 2 0:4 / /tmp/mount\\040one rw - fuse.sshfs fluent-sshfs-test rw\n11 2 0:5 / /tmp/other rw - ext4 /dev/sda rw\n");
        assert_eq!(
            entries,
            vec![(PathBuf::from("/tmp/mount one"), "fluent-sshfs-test".into())]
        );
        let command = explicit_unmount_command(Path::new("/tmp/mount one"));
        assert_eq!(command.get_program(), "fusermount3");
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            vec!["-u", "--", "/tmp/mount one"]
        );
    }
    #[test]
    fn locations_reject_injection_and_traversal_without_echoing_credentials() {
        for patch in [
            json!({"host":"-oProxyCommand=x"}),
            json!({"user":"name@host"}),
            json!({"port":0}),
            json!({"share":"../outside"}),
            json!({"host":"host/path"}),
            json!({"pass":"secret\nline"}),
        ] {
            let mut value = json!({"host":"example.org","user":"david"});
            for (field, value_patch) in patch.as_object().unwrap() {
                value[field] = value_patch.clone();
            }
            assert!(Location::parse(&value, true).is_err());
        }
        assert!(Location::parse(
            &json!({"host":"[::1]","user":"david","share":"folder with spaces"}),
            true
        )
        .is_ok());
        assert!(Location::parse(&json!({"host":"example.org"}), false).is_ok());
        assert!(Location::parse(&json!({"host":"example.org"}), true).is_err());
    }
    #[test]
    fn private_storage_rejects_symlinks_and_shared_permissions() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("target");
        let link = temp.path().join("link");
        private_dir(&target).unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(private_dir(&link).is_err());
        let file = target.join("known_hosts");
        let _ = private_file(&file).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(private_file(&file).is_err());
    }
    #[test]
    fn identity_is_stable_per_remote_path_and_excludes_password() {
        let mut value =
            json!({"host":"EXAMPLE.org","user":"david","share":"folder with spaces","pass":"one"});
        let first = Location::parse(&value, true).unwrap();
        value["pass"] = json!("two");
        assert_eq!(first.id(), Location::parse(&value, true).unwrap().id());
        value["share"] = json!("/");
        assert_ne!(first.id(), Location::parse(&value, true).unwrap().id());
    }
}

#[cfg(test)]
mod integration_tests {
    use super::*;
    #[test]
    #[ignore = "requires the isolated loopback SSH fixture and explicit FLUENT_SSHFS_TEST_* variables"]
    fn isolated_sshfs_trust_auth_enumeration_and_roundtrip() {
        let host = std::env::var("FLUENT_SSHFS_TEST_HOST").expect("fixture host required");
        assert!(
            host.parse::<IpAddr>().unwrap().is_loopback(),
            "fixture must be loopback"
        );
        let port: u16 = std::env::var("FLUENT_SSHFS_TEST_PORT")
            .unwrap()
            .parse()
            .unwrap();
        let user = std::env::var("FLUENT_SSHFS_TEST_USER").unwrap();
        let password = std::env::var("FLUENT_SSHFS_TEST_PASS").unwrap();
        let temp = tempfile::tempdir().unwrap();
        let core = ExplorerCore::with_dirs(
            temp.path().join("home"),
            temp.path().join("config with spaces"),
            temp.path().join("cache with spaces"),
        )
        .unwrap();
        let mut location =
            json!({"type":"sshfs","host":host,"port":port,"user":user,"pass":password});
        let call = |method: &str, value: &Value| core.call(method, json!([value])).unwrap();
        let probe = call("netProbe", &json!({"type":"sshfs","host":host,"port":port}));
        assert_eq!(probe["ok"], 1, "{probe}");
        let unknown = call("netEnumShares", &location);
        assert_eq!(unknown["code"], "hostkey", "{unknown}");
        assert!(unknown["fingerprint"]
            .as_str()
            .unwrap()
            .starts_with("SHA256:"));
        assert_eq!(
            fs::read(core.config_dir.join("sshfs/known_hosts")).unwrap(),
            b""
        );
        let trust =
            json!({"type":"sshfs","host":host,"port":port,"trustToken":unknown["trustToken"]});
        let accepted = call("netTrustHost", &trust);
        assert_eq!(accepted["ok"], 1, "{accepted}");
        assert_eq!(call("netTrustHost", &trust)["code"], "trustexpired");
        let listed = call("netEnumShares", &location);
        assert_eq!(listed["ok"], 1, "{listed}");
        assert!(
            listed["shares"]
                .as_array()
                .unwrap()
                .contains(&json!("folder with spaces")),
            "{listed}"
        );
        location["pass"] = json!("wrong-fixture-password");
        let denied = call("netEnumShares", &location);
        assert_eq!(denied["code"], "auth", "{denied}");
        assert!(!denied.to_string().contains("wrong-fixture-password"));
        location["pass"] = json!(password);
        location["share"] = json!(".");
        let mounted = call("netMount", &location);
        assert_eq!(mounted["ok"], 1, "{mounted}");
        let path = PathBuf::from(mounted["mountPath"].as_str().unwrap());
        let listed_mounts = core.call("netListMounted", json!([])).unwrap();
        assert!(
            listed_mounts
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["path"] == mounted["mountPath"]
                    && entry["type"] == "sshfs"
                    && entry["host"] == host),
            "{listed_mounts}"
        );
        let result = (|| -> Result<(), String> {
            assert!(fs::read_to_string(path.join("fixture.txt")).is_ok());
            fs::write(path.join("backend-roundtrip.txt"), b"SSHFS roundtrip")
                .map_err(|error| error.to_string())?;
            assert_eq!(
                fs::read(path.join("backend-roundtrip.txt")).unwrap(),
                b"SSHFS roundtrip"
            );
            fs::remove_file(path.join("backend-roundtrip.txt")).unwrap();
            crate::transfers::recovery_tests::interrupted_sshfs_move_requires_review(&path);
            let reused = call("netMount", &location);
            assert_eq!(reused["mountPath"], mounted["mountPath"]);
            Ok(())
        })();
        assert!(unmount(&path));
        result.unwrap();
        for share in ["folder with spaces", "/"] {
            location["share"] = json!(share);
            let mounted = call("netMount", &location);
            assert_eq!(mounted["ok"], 1, "{mounted}");
            assert!(unmount(Path::new(mounted["mountPath"].as_str().unwrap())));
        }
        let known_path = core.config_dir.join("sshfs/known_hosts");
        let saved = fs::read(&known_path).unwrap();
        let changed = fs::read(
            std::env::var("FLUENT_SSHFS_TEST_CHANGED_HOSTS")
                .expect("valid alternate fixture known_hosts required"),
        )
        .unwrap();
        fs::write(&known_path, &changed).unwrap();
        let blocked = call("netEnumShares", &location);
        assert_eq!(blocked["code"], "hostkeychanged", "{blocked}");
        assert!(blocked.get("trustToken").is_none());
        assert_eq!(fs::read(&known_path).unwrap(), changed);
        fs::write(&known_path, saved).unwrap();
        let client_key = PathBuf::from(
            std::env::var("FLUENT_SSHFS_TEST_CLIENT_KEY")
                .expect("synthetic fixture client key required"),
        );
        assert!(
            client_key.starts_with(std::env::temp_dir())
                && client_key.file_name().unwrap() == "client_ed25519",
            "use only the temporary fixture key"
        );
        let ssh_directory = core.home_dir.join(".ssh");
        fs::create_dir_all(&ssh_directory).unwrap();
        let identity = ssh_directory.join("id_ed25519");
        fs::copy(&client_key, &identity).unwrap();
        fs::set_permissions(&identity, fs::Permissions::from_mode(0o600)).unwrap();
        location["pass"] = json!("");
        location["share"] = json!(".");
        let keyed = call("netEnumShares", &location);
        assert_eq!(keyed["ok"], 1, "{keyed}");
        fs::remove_file(&identity).unwrap();
        if let Ok(socket) = std::env::var("FLUENT_SSHFS_TEST_AGENT_SOCK") {
            assert_eq!(
                std::env::var("SSH_AUTH_SOCK").unwrap(),
                socket,
                "use only the explicitly supplied ephemeral fixture agent"
            );
            let agent = call("netEnumShares", &location);
            assert_eq!(agent["ok"], 1, "{agent}");
        }
        assert_eq!(managed_mount_count(&mounts_root(&core).unwrap()), 0);
    }
}
