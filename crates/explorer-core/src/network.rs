//! Explicit, bounded SMB operations. Credentials live only in memory and anonymous pipes.
use gio::{glib, prelude::*};
use serde_json::{json, Value};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Read, Write},
    net::IpAddr,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    rc::Rc,
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const NETWORK_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_OUTPUT: usize = 256 * 1024;
static MOUNT_CHECKS: AtomicUsize = AtomicUsize::new(0);
static SNAPSHOT_CHECKS: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn call(method: &str, args: &[Value]) -> Option<Result<Value, String>> {
    let result = match method {
        "netMount" => location(args, true).map(|loc| mount(&loc)),
        "netProbe" => location(args, false).map(|loc| smb_request(&loc, false)),
        "netEnumShares" => location(args, false).map(|loc| smb_request(&loc, true)),
        "netTest" => crate::string_arg(args, 0)
            .and_then(validate_host)
            .map(|host| test_host(&host, 445)),
        "netScan" => Ok(scan()),
        "netListMounted" => Ok(json!(list_mounted())),
        _ => return None,
    };
    Some(Ok(result.unwrap_or_else(|_| failure("badinput", "Revisa el servidor, recurso y credenciales: no se permiten rutas, controles ni contraseñas en el nombre de usuario."))))
}

struct Location {
    host: String,
    share: String,
    user: String,
    password: String,
    domain: String,
    port: u16,
}

fn location(args: &[Value], require_share: bool) -> Result<Location, String> {
    let value = args
        .first()
        .and_then(Value::as_object)
        .ok_or("Falta la ubicación de red")?;
    if value.get("type").and_then(Value::as_str).unwrap_or("smb") != "smb" {
        return Err("Este backend sólo admite conexiones SMB".into());
    }
    let field = |name: &str| -> Result<String, String> {
        match value.get(name) {
            None | Some(Value::Null) => Ok(String::new()),
            Some(Value::String(text))
                if text.len() <= 4096 && !text.chars().any(char::is_control) =>
            {
                Ok(text.clone())
            }
            _ => Err(format!("Campo de red no válido: {name}")),
        }
    };
    let host = validate_host(&field("host")?)?;
    let share = field("share")?;
    if (require_share && share.is_empty())
        || share.len() > 255
        || share.contains(['/', '\\'])
        || matches!(share.as_str(), "." | "..")
    {
        return Err("El recurso compartido no es válido".into());
    }
    let user = field("user")?;
    if user.contains(['%', '/', '\\']) || user.len() > 256 {
        return Err("El usuario de red no es válido".into());
    }
    let domain = field("domain")?;
    if domain.contains(['%', '/', '\\']) || domain.len() > 256 {
        return Err("El dominio de red no es válido".into());
    }
    let port = match value.get("port") {
        None | Some(Value::Null) => 445,
        Some(value) => value
            .as_u64()
            .filter(|v| *v > 0 && *v <= u16::MAX as u64)
            .ok_or("El puerto de red no es válido")? as u16,
    };
    Ok(Location {
        host,
        share,
        user,
        password: field("pass")?,
        domain,
        port,
    })
}

pub(crate) fn validate_host(value: &str) -> Result<String, String> {
    if value.chars().any(char::is_control) {
        return Err("El nombre del servidor no es válido".into());
    }
    let host = value.trim();
    let host = if host.starts_with('[') && host.ends_with(']') {
        &host[1..host.len() - 1]
    } else {
        host
    };
    if host.parse::<IpAddr>().is_ok() {
        return Ok(host.into());
    }
    if host.is_empty()
        || host.len() > 253
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b'_')
        || host.split('.').any(|part| {
            part.is_empty() || part.len() > 63 || part.starts_with('-') || part.ends_with('-')
        })
    {
        return Err("El nombre del servidor no es válido".into());
    }
    Ok(host.into())
}

fn failure(code: &str, message: &str) -> Value {
    json!({"ok":0,"code":code,"error":message})
}

fn missing_share_error() -> Value {
    failure("noshare", "Esa carpeta compartida ya no está disponible. Pulsa Ver carpetas para actualizar la lista y elegir otra.")
}

fn backend_error() -> Value {
    failure("proto", "No hay un backend SMB compatible. Comprueba que GVfs SMB está instalado y activo en la sesión.")
}

fn permission_error() -> Value {
    failure(
        "denied",
        "Acceso denegado. Revisa las credenciales y los permisos del recurso.",
    )
}

fn offline_error() -> Value {
    failure("offline", "No fue posible contactar al servidor dentro del tiempo permitido. Revisa el host y el puerto SMB.")
}

fn mount_error(error: &glib::Error) -> Value {
    // GIO messages are localized; their stable error codes must take precedence.
    match error.kind::<gio::IOErrorEnum>() {
        Some(gio::IOErrorEnum::NotFound) => missing_share_error(),
        Some(gio::IOErrorEnum::NotSupported) => backend_error(),
        Some(gio::IOErrorEnum::PermissionDenied) => permission_error(),
        Some(
            gio::IOErrorEnum::TimedOut
            | gio::IOErrorEnum::HostNotFound
            | gio::IOErrorEnum::HostUnreachable
            | gio::IOErrorEnum::NetworkUnreachable
            | gio::IOErrorEnum::ConnectionRefused
            | gio::IOErrorEnum::NotConnected
            | gio::IOErrorEnum::BrokenPipe
            | gio::IOErrorEnum::Cancelled,
        ) => offline_error(),
        Some(gio::IOErrorEnum::FailedHandled) => failure(
            "auth",
            "No se aceptaron las credenciales. Revisa usuario, dominio y contraseña.",
        ),
        _ => classified_error(error.message()),
    }
}

fn classified_error(text: &str) -> Value {
    let message = text.to_uppercase();
    let contains = |patterns: &[&str]| patterns.iter().any(|part| message.contains(part));
    let (code, explanation) = if contains(&[
        "LOGON_FAILURE",
        "WRONG_PASSWORD",
        "AUTHENTICATION",
        "PASSWORD REQUIRED",
        "INVALID_PASSWORD",
    ]) {
        (
            "auth",
            "Usuario o contraseña incorrectos. Introduce las credenciales y vuelve a conectar.",
        )
    } else if contains(&[
        "ACCOUNT_DISABLED",
        "ACCOUNT_LOCKED",
        "ACCOUNT_RESTRICTION",
        "LOGON_HOURS",
    ]) {
        (
            "account",
            "La cuenta está bloqueada, desactivada o restringida en este servidor.",
        )
    } else if contains(&["PASSWORD_EXPIRED", "PASSWORD_MUST_CHANGE"]) {
        (
            "pwexpired",
            "La contraseña caducó; cámbiala en el servidor antes de conectar.",
        )
    } else if contains(&[
        "BAD_NETWORK_NAME",
        "OBJECT_NAME_NOT_FOUND",
        "NO SUCH FILE",
        "DOES NOT EXIST",
    ]) {
        return missing_share_error();
    } else if contains(&["PERMISSION DENIED", "ACCESS_DENIED", "ACCESS DENIED"]) {
        return permission_error();
    } else if contains(&["NOT SUPPORTED", "PROTOCOL", "NEGOTIATE", "DIALECT"]) {
        return backend_error();
    } else if contains(&[
        "CANCELLED",
        "TIMED OUT",
        "IO_TIMEOUT",
        "UNREACHABLE",
        "REFUSED",
        "COULD NOT RESOLVE",
        "UNABLE TO CONNECT",
        "HOST_DOWN",
        "CONNECTION_DISCONNECTED",
        "NETWORK_UNREACHABLE",
        "NO ROUTE",
        "FAILED TO CONNECT",
        "FAILED TO RETRIEVE SHARE LIST",
    ]) {
        return offline_error();
    } else {
        ("unknown", "No se pudo conectar al recurso SMB. Revisa el servidor, el recurso y las credenciales.")
    };
    // Do not propagate daemon/process output: it can contain remote data or credentials.
    failure(code, explanation)
}

/// Each invocation owns a thread-default context; nothing runs on GTK's GUI loop.
pub(crate) fn gio_wait<T: 'static>(
    timeout: Duration,
    start: impl FnOnce(&gio::Cancellable, Box<dyn FnOnce(Result<T, glib::Error>)>),
) -> Result<T, glib::Error> {
    gio_wait_controlled(timeout, None, start)
}
pub(crate) fn gio_wait_controlled<T: 'static>(
    timeout: Duration,
    stop: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    start: impl FnOnce(&gio::Cancellable, Box<dyn FnOnce(Result<T, glib::Error>)>),
) -> Result<T, glib::Error> {
    let context = glib::MainContext::new();
    context
        .with_thread_default(|| {
            let main_loop = glib::MainLoop::new(Some(&context), false);
            let result = Rc::new(RefCell::new(None));
            let cancellable = gio::Cancellable::new();
            let timer_cancel = cancellable.clone();
            let timer = glib::source::timeout_source_new(
                timeout,
                None,
                glib::Priority::DEFAULT,
                move || {
                    timer_cancel.cancel();
                    glib::ControlFlow::Break
                },
            );
            timer.attach(Some(&context));
            let cancellation = stop.map(|flag| {
                let token = cancellable.clone();
                let source = glib::source::timeout_source_new(
                    Duration::from_millis(100),
                    None,
                    glib::Priority::DEFAULT,
                    move || {
                        if flag.load(std::sync::atomic::Ordering::Acquire) {
                            token.cancel();
                            glib::ControlFlow::Break
                        } else {
                            glib::ControlFlow::Continue
                        }
                    },
                );
                source.attach(Some(&context));
                source
            });
            let finish_loop = main_loop.clone();
            let finish_result = result.clone();
            start(
                &cancellable,
                Box::new(move |value| {
                    *finish_result.borrow_mut() = Some(value);
                    finish_loop.quit();
                }),
            );
            if result.borrow().is_none() {
                main_loop.run();
            }
            timer.destroy();
            if let Some(source) = cancellation {
                source.destroy();
            }
            let answer = result.borrow_mut().take().expect("GIO completion callback");
            answer
        })
        .expect("new private GIO context")
}

fn test_host(host: &str, port: u16) -> Value {
    let client = gio::SocketClient::new();
    client.set_timeout(3);
    let address = if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    match gio_wait(Duration::from_secs(4), |cancel, done| {
        client.connect_to_host_async(&address, port, Some(cancel), done);
    }) {
        Ok(connection) => {
            let _ = connection.close(gio::Cancellable::NONE);
            json!({"ok":1,"reachable":true,"port":port,"message":"El puerto TCP respondió."})
        }
        Err(_) => failure(
            "offline",
            "No se pudo contactar al puerto SMB del servidor dentro del tiempo permitido.",
        ),
    }
}

fn smb_uri(loc: &Location) -> String {
    let mut uri = url::Url::parse("smb://localhost/").expect("constant URL");
    let host = if loc.host.contains(':') {
        format!("[{}]", loc.host)
    } else {
        loc.host.clone()
    };
    uri.set_host(Some(&host)).expect("validated host");
    if loc.port != 445 {
        uri.set_port(Some(loc.port)).expect("SMB supports port");
    }
    // Username is an identity hint; the password is supplied only by GMountOperation.
    if !loc.user.is_empty() {
        uri.set_username(&loc.user).expect("SMB supports username");
    }
    uri.path_segments_mut()
        .expect("SMB path")
        .clear()
        .push(&loc.share);
    uri.into()
}

fn mount(loc: &Location) -> Value {
    if let Some(existing) = find_mount(loc) {
        return json!({"ok":1,"mountPath":existing,"via":"gvfs-existing"});
    }
    let operation = gio::MountOperation::new();
    operation.set_password_save(gio::PasswordSave::Never);
    let user = loc.user.clone();
    let domain = loc.domain.clone();
    let password = loc.password.clone();
    let attempted = Cell::new(false);
    operation.connect_ask_password(move |operation, _, _, _, flags| {
        if attempted.replace(true) {
            operation.reply(gio::MountOperationResult::Aborted);
            return;
        }
        operation.set_password_save(gio::PasswordSave::Never);
        operation.set_anonymous(
            user.is_empty() && flags.contains(gio::AskPasswordFlags::ANONYMOUS_SUPPORTED),
        );
        operation.set_username(Some(&user));
        operation.set_domain(Some(&domain));
        operation.set_password(Some(&password));
        operation.reply(gio::MountOperationResult::Handled);
    });
    // No external dialog or repeated password prompt is opened by the worker.
    operation.connect_local("ask-question", false, |values| {
        if let Ok(operation) = values[0].get::<gio::MountOperation>() {
            operation.reply(gio::MountOperationResult::Aborted);
        }
        None
    });
    let file = gio::File::for_uri(&smb_uri(loc));
    let mounted = gio_wait(NETWORK_TIMEOUT, |cancel, done| {
        file.mount_enclosing_volume(
            gio::MountMountFlags::NONE,
            Some(&operation),
            Some(cancel),
            done,
        );
    });
    operation.set_password(None);
    match mounted {
        Err(error) if !error.matches(gio::IOErrorEnum::AlreadyMounted) => mount_error(&error),
        _ => {
            // GVfs may complete before its FUSE directory is published. Bound that wait as well.
            // After an immediate disconnect/reconnect, the FUSE bridge may still
            // have the previous negative directory entry cached.
            let until = Instant::now() + Duration::from_secs(5);
            while Instant::now() < until {
                if let Some(path) = find_mount(loc) {
                    return json!({"ok":1,"mountPath":path,"via":"gvfs"});
                }
                thread::sleep(Duration::from_millis(50));
            }
            failure("nofuse", "GVfs conectó, pero no expuso una carpeta local. Instala/activa gvfs-fuse para navegar desde Tanatl.")
        }
    }
}

struct ProcessOutput {
    success: bool,
    output: String,
    timed_out: bool,
}

fn capture(mut stream: impl Read) -> String {
    let mut output = Vec::new();
    let mut buffer = [0u8; 8192];
    while let Ok(count) = stream.read(&mut buffer) {
        if count == 0 {
            break;
        }
        let keep = count.min(MAX_OUTPUT.saturating_sub(output.len()));
        output.extend_from_slice(&buffer[..keep]);
    }
    String::from_utf8_lossy(&output).into_owned()
}

fn run_process(
    command: &mut Command,
    password: Option<&str>,
    timeout: Duration,
) -> Result<ProcessOutput, std::io::Error> {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut process = command.spawn()?;
    let stdout = process.stdout.take().expect("piped stdout");
    let stderr = process.stderr.take().expect("piped stderr");
    let stdout_reader = thread::spawn(move || capture(stdout));
    let stderr_reader = thread::spawn(move || capture(stderr));
    if let Some(mut input) = process.stdin.take() {
        if let Some(password) = password {
            let _ = writeln!(input, "{password}");
        }
    }
    let deadline = Instant::now() + timeout;
    let (success, timed_out) = loop {
        match process.try_wait() {
            Ok(Some(status)) => break (status.success(), false),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = process.kill();
                let _ = process.wait();
                break (false, true);
            }
        }
    };
    Ok(ProcessOutput {
        success,
        timed_out,
        output: stdout_reader.join().unwrap_or_default()
            + &stderr_reader.join().unwrap_or_default(),
    })
}

fn smb_request(loc: &Location, enumerate: bool) -> Value {
    if !enumerate && loc.share.is_empty() {
        return test_host(&loc.host, loc.port);
    }
    let mut command = Command::new("smbclient");
    command.args([
        "--option=client min protocol=SMB2",
        "--option=client max protocol=SMB3",
        "--use-kerberos=off",
        "-d",
        "0",
        "-t",
        "8",
        "-p",
        &loc.port.to_string(),
    ]);
    if enumerate {
        command.args(["-L", &format!("//{}", loc.host), "-g"]);
    } else {
        command
            .arg(format!("//{}/{}", loc.host, loc.share))
            .args(["-c", "quit"]);
    }
    command.args([
        "-U",
        if loc.user.is_empty() {
            "guest"
        } else {
            &loc.user
        },
    ]);
    if !loc.domain.is_empty() {
        command.args(["-W", &loc.domain]);
    }
    // Samba reads FD 0 before starting the command; no password is put in argv or the environment.
    command
        .env_remove("PASSWD")
        .env_remove("PASSWD_FILE")
        .env("PASSWD_FD", "0")
        .env("LC_ALL", "C");
    if loc.user.is_empty() {
        command.arg("-N");
    }
    match run_process(&mut command, Some(&loc.password), NETWORK_TIMEOUT) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => failure(
            "nosmbclient",
            "Instala smbclient para comprobar credenciales y listar recursos SMB.",
        ),
        Err(_) => failure("unknown", "No se pudo iniciar smbclient."),
        Ok(output) if output.timed_out => {
            failure("offline", "El servidor no respondió dentro de 15 segundos.")
        }
        Ok(output) if !output.success => classified_error(&output.output),
        Ok(output) if enumerate => json!({"ok":1,"shares":parse_shares(&output.output)}),
        Ok(_) => json!({"ok":1}),
    }
}

fn parse_shares(output: &str) -> Vec<String> {
    output
        .lines()
        .filter_map(|line| {
            let mut fields = line.split('|');
            if fields.next()? != "Disk" {
                return None;
            }
            let share = fields.next()?;
            (!share.is_empty() && !share.ends_with('$') && !share.chars().any(char::is_control))
                .then(|| share.to_string())
        })
        .take(256)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn discovery_command() -> Command {
    let mut command = Command::new("avahi-browse");
    command
        .args([
            "--terminate",
            "--resolve",
            "--parsable",
            // Without this, Avahi replaces _smb._tcp with a translated display name.
            "--no-db-lookup",
            "_smb._tcp",
        ])
        .env("LC_ALL", "C");
    command
}

fn scan() -> Value {
    match run_process(&mut discovery_command(), None, Duration::from_secs(5)) {
        Err(_) => failure("nodiscovery", "El descubrimiento mDNS requiere avahi-browse y el servicio Avahi. También puedes escribir el host directamente."),
        Ok(output) if !output.success && !output.timed_out => failure("nodiscovery", "Avahi no está disponible en esta sesión. Escribe el host directamente o activa el servicio mDNS."),
        Ok(output) if output.timed_out && parse_discovery(&output.output).is_empty() => failure("discoverytimeout", "El descubrimiento mDNS agotó 5 segundos sin respuestas. Puedes escribir el host directamente."),
        Ok(output) => json!(parse_discovery(&output.output)),
    }
}

fn parse_discovery(output: &str) -> Vec<Value> {
    // IpAddr ordering puts IPv4 first while retaining every distinct address/port.
    let mut discovered = BTreeSet::new();
    for line in output.lines().take(1024) {
        let parts: Vec<_> = line.split(';').collect();
        if parts.len() < 9 || parts[0] != "=" || parts[4] != "_smb._tcp" {
            continue;
        }
        let hostname = parts[6].strip_suffix('.').unwrap_or(parts[6]);
        let Ok(hostname) = validate_host(hostname) else {
            continue;
        };
        let Ok(address) = parts[7].parse::<IpAddr>() else {
            continue;
        };
        // Link-local IPv6 requires an interface scope, which Location cannot accept.
        if matches!(address, IpAddr::V6(address) if address.is_unicast_link_local()) {
            continue;
        }
        let Ok(port) = parts[8].parse::<u16>() else {
            continue;
        };
        if port == 0 {
            continue;
        }
        discovered.insert((hostname.to_ascii_lowercase(), address, port));
        if discovered.len() == 64 {
            break;
        }
    }
    discovered
        .into_iter()
        .map(|(hostname, address, port)| {
            json!({"hostname":hostname,"address":address.to_string(),"port":port})
        })
        .collect()
}

fn gvfs_base() -> PathBuf {
    glib::user_runtime_dir().join("gvfs")
}

fn gvfs_entry(name: &str, path: &Path) -> Option<Value> {
    let (kind, parameters) = name.split_once(':')?;
    if !matches!(
        kind,
        "smb-share" | "nfs" | "sftp" | "dav" | "davs" | "afp-volume"
    ) {
        return None;
    }
    let mut fields = BTreeMap::new();
    for parameter in parameters.split(',') {
        if let Some((key, value)) = parameter.split_once('=') {
            fields.insert(key, decode_percent(value));
        }
    }
    let host = fields
        .get("server")
        .or_else(|| fields.get("host"))
        .cloned()
        .unwrap_or_default();
    let tls = kind == "davs" || (kind == "dav" && fields.get("ssl").is_some_and(|s| s == "true"));
    let default_port = match kind {
        "sftp" => 22,
        "nfs" => 2049,
        "davs" => 443,
        "dav" if tls => 443,
        "dav" => 80,
        "afp-volume" => 548,
        _ => 445,
    };
    let share = fields.get("share").cloned().unwrap_or_default();
    let user = fields.get("user").cloned().unwrap_or_default();
    Some(
        json!({"name":name,"path":path,"mountPath":path,"type":if kind=="smb-share" {"smb"} else if tls {"davs"} else {kind},"host":host,"share":share,"user":user,"port":fields.get("port").and_then(|v|v.parse::<u16>().ok()).unwrap_or(default_port),"status":"mounted","canUnmount":kind=="smb-share"}),
    )
}

fn decode_percent(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut position = 0;
    while position < bytes.len() {
        if bytes[position] == b'%' && position + 2 < bytes.len() {
            if let (Some(high), Some(low)) = (
                (bytes[position + 1] as char).to_digit(16),
                (bytes[position + 2] as char).to_digit(16),
            ) {
                decoded.push((high * 16 + low) as u8);
                position += 3;
                continue;
            }
        }
        decoded.push(bytes[position]);
        position += 1;
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

fn find_mount(loc: &Location) -> Option<PathBuf> {
    fs::read_dir(gvfs_base())
        .ok()?
        .filter_map(Result::ok)
        .find_map(|entry| {
            let path = entry.path();
            let parsed = gvfs_entry(&entry.file_name().to_string_lossy(), &path)?;
            if parsed["type"] != "smb"
                || !parsed["host"].as_str()?.eq_ignore_ascii_case(&loc.host)
                || !parsed["share"].as_str()?.eq_ignore_ascii_case(&loc.share)
                || parsed["port"].as_u64()? != loc.port as u64
            {
                return None;
            }
            let mounted_user = parsed["user"].as_str()?;
            if !mounted_user.eq_ignore_ascii_case(&loc.user) {
                return None;
            }
            // A stale FUSE server must not leave this worker blocked in stat().
            usable_mount_path(&path).then_some(path)
        })
}

/// Linux cannot cancel an in-flight FUSE stat syscall. Bound both the wait and
/// outstanding checks so an unavailable server cannot accumulate blocked threads.
fn usable_mount_path(path: &Path) -> bool {
    if MOUNT_CHECKS.fetch_add(1, Ordering::AcqRel) >= 2 {
        MOUNT_CHECKS.fetch_sub(1, Ordering::AcqRel);
        return false;
    }
    let path = path.to_owned();
    let (sender, receiver) = mpsc::sync_channel(1);
    let worker = thread::Builder::new()
        .name("network-mount-check".into())
        .spawn(move || {
            let usable = path.is_dir();
            MOUNT_CHECKS.fetch_sub(1, Ordering::AcqRel);
            let _ = sender.send(usable);
        });
    if worker.is_err() {
        MOUNT_CHECKS.fetch_sub(1, Ordering::AcqRel);
        return false;
    }
    receiver
        .recv_timeout(Duration::from_millis(500))
        .unwrap_or(false)
}

fn unescape_mount(value: &str) -> String {
    value
        .replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
}

fn kernel_mounts(contents: &str) -> Vec<Value> {
    contents
        .lines()
        .filter_map(|line| {
            let (left, right) = line.split_once(" - ")?;
            let fields: Vec<_> = left.split_whitespace().collect();
            let filesystem: Vec<_> = right.split_whitespace().collect();
            if fields.len() < 5
                || filesystem.len() < 2
                || !matches!(
                    filesystem[0],
                    "cifs" | "smb3" | "nfs" | "nfs4" | "fuse.sshfs"
                )
            {
                return None;
            }
            let path = unescape_mount(fields[4]);
            let source = unescape_mount(filesystem[1]);
            let kind = if matches!(filesystem[0], "cifs" | "smb3") {
                "smb"
            } else {
                filesystem[0]
            };
            // Kernel mount options can contain passwords; only expose the mount source and path.
            Some(json!({"name":source,"path":path,"mountPath":path,"type":kind,"host":"","share":"","user":"","status":"mounted","canUnmount":false}))
        })
        .collect()
}

fn read_mounted() -> Vec<Value> {
    let mut mounts: Vec<_> = fs::read_dir(gvfs_base())
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|entry| gvfs_entry(&entry.file_name().to_string_lossy(), &entry.path()))
        .collect();
    if let Ok(contents) = fs::read_to_string("/proc/self/mountinfo") {
        mounts.extend(kernel_mounts(&contents));
    }
    mounts.sort_by(|left, right| left["path"].as_str().cmp(&right["path"].as_str()));
    mounts.dedup_by(|left, right| left["path"] == right["path"]);
    mounts
}

/// A snapshot never stats a remote directory or starts authentication. A broken
/// GVfs directory can still stall readdir; cap both the callers' wait and workers.
pub(crate) fn mounted_snapshot() -> Result<Vec<Value>, Value> {
    if SNAPSHOT_CHECKS
        .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
            (count < 2).then_some(count + 1)
        })
        .is_err()
    {
        return Err(snapshot_error());
    }
    let (sender, receiver) = mpsc::sync_channel(1);
    let worker = thread::Builder::new()
        .name("network-mounted-snapshot".into())
        .spawn(move || {
            let mounts = read_mounted();
            SNAPSHOT_CHECKS.fetch_sub(1, Ordering::AcqRel);
            let _ = sender.send(mounts);
        });
    if worker.is_err() {
        SNAPSHOT_CHECKS.fetch_sub(1, Ordering::AcqRel);
        return Err(snapshot_error());
    }
    receiver
        .recv_timeout(Duration::from_millis(700))
        .map_err(|_| snapshot_error())
}

fn snapshot_error() -> Value {
    failure(
        "statusunavailable",
        "No se pudo actualizar el estado de red. Espera un momento y vuelve a intentar.",
    )
}

pub(crate) fn list_mounted() -> Vec<Value> {
    mounted_snapshot().unwrap_or_default()
}

fn smb_unmount_candidate(path: &str, mounts: &[Value], base: &Path) -> Option<Value> {
    // Never canonicalize through a remote filesystem, accept a subdirectory, or
    // let path normalization change which mount the user explicitly selected.
    let requested = Path::new(path);
    if requested.parent() != Some(base)
        || path.chars().any(char::is_control)
        || requested.components().any(|part| {
            matches!(
                part,
                std::path::Component::ParentDir | std::path::Component::CurDir
            )
        })
    {
        return None;
    }
    mounts
        .iter()
        .find(|mount| {
            mount["path"].as_str() == Some(path)
                && mount["type"] == "smb"
                && mount["canUnmount"] == true
        })
        .cloned()
}

/// Unmount only an exact SMB root currently exposed by this user's GVfs. Kernel
/// and external mounts need their owning system tool, never arbitrary umount.
pub(crate) fn unmount_path(path: &str) -> Value {
    let mounts = match mounted_snapshot() {
        Ok(mounts) => mounts,
        Err(error) => return error,
    };
    if smb_unmount_candidate(path, &mounts, &gvfs_base()).is_none() {
        return failure("notmounted", "Esta carpeta no es un recurso SMB conectado que Fluent pueda desconectar. Actualiza el estado; los montajes del sistema se administran con su herramienta original.");
    }
    let result = gio_wait(NETWORK_TIMEOUT, |cancel, done| {
        let monitor = gio::VolumeMonitor::get();
        let mount = monitor.mounts().into_iter().find(|mount| {
            let root = mount.root();
            root.uri_scheme().as_deref() == Some("smb")
                && root.path().as_deref() == Some(Path::new(path))
        });
        match mount {
            Some(mount) => mount.unmount_with_operation(
                gio::MountUnmountFlags::NONE,
                gio::MountOperation::NONE,
                Some(cancel),
                done,
            ),
            None => done(Err(glib::Error::new(
                gio::IOErrorEnum::NotMounted,
                "Sin montaje",
            ))),
        }
    });
    match result {
        Ok(()) => json!({"ok":1,"path":path,"unmounted":true}),
        Err(error) => unmount_error(&error),
    }
}

fn unmount_error(error: &glib::Error) -> Value {
    match error.kind::<gio::IOErrorEnum>() {
        Some(gio::IOErrorEnum::Busy) => failure("busy", "El recurso está en uso. Cierra los archivos o terminales que lo utilicen, espera a que terminen las transferencias y vuelve a desconectar."),
        Some(gio::IOErrorEnum::PermissionDenied) => failure("denied", "No tienes permiso para desconectar este recurso. Usa la herramienta que lo conectó."),
        Some(gio::IOErrorEnum::NotMounted | gio::IOErrorEnum::NotFound) => failure("notmounted", "El recurso ya no está conectado. Actualiza el estado de red."),
        Some(gio::IOErrorEnum::TimedOut | gio::IOErrorEnum::Cancelled) => failure("timeout", "La desconexión tardó demasiado. Actualiza el estado antes de volver a intentar."),
        _ => failure("unmount", "No se pudo desconectar el recurso. Cierra los archivos o terminales que lo utilicen y vuelve a intentar; el montaje se conserva."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validates_hosts_credentials_and_share_segments() {
        for host in [
            "-option",
            "smb://host",
            "host/share",
            "host;touch",
            "user@host",
            "host:445",
            "host\n",
            ".",
            "host..local",
        ] {
            assert!(validate_host(host).is_err(), "{host:?}");
        }
        for host in [
            "127.0.0.1",
            "::1",
            "[::1]",
            "office-server.local",
            "NAS_NAME",
        ] {
            assert!(validate_host(host).is_ok());
        }
        assert!(location(&[json!({"host":"localhost","share":"a/b"})], true).is_err());
        assert!(location(
            &[json!({"host":"localhost","share":"x","user":"name%secret"})],
            true
        )
        .is_err());
        assert!(location(
            &[json!({"host":"localhost","share":"x","pass":"x\ny"})],
            true
        )
        .is_err());
    }
    #[test]
    fn smb_urls_encode_share_identity_and_never_passwords() {
        let loc = location(&[json!({"host":"::1","share":"fotos #2026","user":"jose@example.com","pass":"secret","port":1445})], true).unwrap();
        let uri = smb_uri(&loc);
        assert_eq!(uri, "smb://jose%40example.com@[::1]:1445/fotos%20%232026");
        assert!(!uri.contains("secret"));
    }
    #[test]
    fn parses_only_disk_shares_and_deduplicates() {
        assert_eq!(parse_shares("Disk|Fotos|photos\nIPC|IPC$|ipc\nDisk|ADMIN$|admin\nDisk|Fotos|duplicate\nDisk|Música y fotos|ok"), vec!["Fotos", "Música y fotos"]);
    }
    #[test]
    fn parses_only_bounded_resolved_smb_advertisements() {
        let output = "=;eth0;IPv4;NAS;_smb._tcp;local;nas.local.;192.0.2.10;445;\n=;eth0;IPv4;NAS;_smb._tcp;local;nas.local.;192.0.2.10;445;\n=;eth0;IPv4;web;_http._tcp;local;web.local;192.0.2.11;80;";
        assert_eq!(
            parse_discovery(output),
            vec![json!({"hostname":"nas.local","address":"192.0.2.10","port":445})]
        );
    }
    #[test]
    fn discovery_normalizes_endpoints_and_preserves_distinct_addresses_and_ports() {
        let output = concat!(
            "=;eth0;IPv6;NAS;_smb._tcp;local;NAS.local.;fda1:0000::0010;445;\n",
            "=;wlan0;IPv4;NAS;_smb._tcp;local;nas.local;192.0.2.10;445;\n",
            "=;eth0;IPv4;NAS;_smb._tcp;local;NAS.local.;192.0.2.10;445;\n",
            "=;wlan0;IPv6;NAS;_smb._tcp;local;nas.local.;192.0.2.10;445;\n",
            "=;eth0;IPv4;NAS;_smb._tcp;local;nas.local;192.0.2.10;1445;\n",
            "=;wlan0;IPv4;NAS;_smb._tcp;local;nas.local;192.0.2.11;445;\n",
        );
        assert_eq!(
            parse_discovery(output),
            vec![
                json!({"hostname":"nas.local","address":"192.0.2.10","port":445}),
                json!({"hostname":"nas.local","address":"192.0.2.10","port":1445}),
                json!({"hostname":"nas.local","address":"192.0.2.11","port":445}),
                json!({"hostname":"nas.local","address":"fda1::10","port":445}),
            ]
        );
    }
    #[test]
    fn discovery_rejects_invalid_hosts_addresses_and_ports() {
        let output = concat!(
            "=;eth0;IPv4;NAS;_smb._tcp;local;nas.local..;192.0.2.10;445;\n",
            "=;eth0;IPv4;NAS;_smb._tcp;local;nas/evil;192.0.2.10;445;\n",
            "=;eth0;IPv4;NAS;_smb._tcp;local;nas.local;not-an-ip;445;\n",
            "=;eth0;IPv4;NAS;_smb._tcp;local;nas.local;192.0.2.10;0;\n",
            "=;eth0;IPv4;NAS;_smb._tcp;local;nas.local;192.0.2.10;65536;\n",
            "=;eth0;IPv6;NAS;_smb._tcp;local;nas.local;fe80::10;445;\n",
        );
        assert!(parse_discovery(output).is_empty());
    }
    #[test]
    #[ignore = "requires an explicitly selected SMB server announced on the local network"]
    fn discovers_expected_local_smb_server() {
        let expected = std::env::var("FLUENT_DISCOVERY_EXPECT_HOST")
            .expect("set FLUENT_DISCOVERY_EXPECT_HOST to the expected hostname or IP address");
        let result = scan();
        let servers = result.as_array().expect("discovery must succeed");
        assert!(
            servers
                .iter()
                .any(|server| { server["hostname"] == expected || server["address"] == expected }),
            "expected SMB server was not discovered: {result}"
        );
    }
    #[test]
    fn parses_exact_gvfs_identity_and_ignores_unrelated_entries() {
        let entry = gvfs_entry(
            "smb-share:server=NAS,share=family%20photos,user=david,port=1445",
            Path::new("/tmp/gvfs"),
        )
        .unwrap();
        assert_eq!(entry["share"], "family photos");
        assert_eq!(entry["host"], "NAS");
        assert_eq!(entry["port"], 1445);
        assert!(gvfs_entry("unrelated", Path::new("/tmp")).is_none());
        assert_eq!(decode_percent("música%20%zz"), "música %zz");
    }
    #[test]
    fn kernel_mount_listing_unescapes_paths_and_drops_password_options() {
        let mounts = kernel_mounts("20 1 0:2 / /mnt/family\\040photos rw - cifs //nas/photos rw,password=never-return-this\n21 1 8:1 / / rw - ext4 /dev/sda1 rw\n");
        assert_eq!(mounts.len(), 1);
        assert_eq!(mounts[0]["path"], "/mnt/family photos");
        assert!(!serde_json::to_string(&mounts)
            .unwrap()
            .contains("never-return"));
        assert_eq!(mounts[0]["canUnmount"], false);
        assert_eq!(mounts[0]["status"], "mounted");
    }
    #[test]
    fn unmount_selection_requires_exact_gvfs_smb_root() {
        let base = Path::new("/run/user/1000/gvfs");
        let path = "/run/user/1000/gvfs/smb-share:server=nas,share=photos";
        let mount = gvfs_entry("smb-share:server=nas,share=photos", Path::new(path)).unwrap();
        assert!(smb_unmount_candidate(path, std::slice::from_ref(&mount), base).is_some());
        for invalid in [
            "/",
            "/home/david",
            "/run/user/1000/gvfs",
            "/run/user/1000/gvfs/smb-share:server=nas,share=photos/subfolder",
            "/run/user/1000/gvfs/smb-share:server=nas,share=photos/../other",
            "/run/user/1000/gvfs/smb-share:server=nas,share=photos/",
        ] {
            assert!(
                smb_unmount_candidate(invalid, std::slice::from_ref(&mount), base).is_none(),
                "{invalid}"
            );
        }
        let mut system_mount = mount.clone();
        system_mount["canUnmount"] = json!(false);
        assert!(smb_unmount_candidate(path, &[system_mount], base).is_none());
        let mut sftp_mount = mount;
        sftp_mount["type"] = json!("sftp");
        assert!(smb_unmount_candidate(path, &[sftp_mount], base).is_none());
        assert!(smb_unmount_candidate(path, &[], base).is_none());
    }
    #[test]
    fn unmount_errors_are_spanish_actionable_and_do_not_echo_remote_details() {
        for (kind, expected) in [
            (gio::IOErrorEnum::Busy, "busy"),
            (gio::IOErrorEnum::PermissionDenied, "denied"),
            (gio::IOErrorEnum::NotMounted, "notmounted"),
            (gio::IOErrorEnum::TimedOut, "timeout"),
            (gio::IOErrorEnum::Failed, "unmount"),
        ] {
            let result = unmount_error(&glib::Error::new(kind, "contraseña-sintética"));
            assert_eq!(result["ok"], 0);
            assert_eq!(result["code"], expected);
            assert!(!result.to_string().contains("sintética"));
            assert!(!result["error"].as_str().unwrap().is_empty());
        }
    }
    #[test]
    fn errors_are_actionable_and_never_echo_process_output() {
        for (message, expected) in [
            ("NT_STATUS_LOGON_FAILURE secret", "auth"),
            ("NT_STATUS_BAD_NETWORK_NAME", "noshare"),
            ("NT_STATUS_ACCESS_DENIED", "denied"),
            ("NT_STATUS_PASSWORD_EXPIRED", "pwexpired"),
            ("Connection refused", "offline"),
        ] {
            let result = classified_error(message);
            assert_eq!(result["code"], expected);
            assert!(!result.to_string().contains("secret"));
        }
    }
    #[test]
    fn mount_errors_use_gio_codes_in_spanish_and_never_echo_remote_messages() {
        for (kind, message, expected) in [
            (
                gio::IOErrorEnum::NotFound,
                "No existe el archivo o el directorio",
                "noshare",
            ),
            (
                gio::IOErrorEnum::PermissionDenied,
                "Permiso denegado",
                "denied",
            ),
            (
                gio::IOErrorEnum::NotSupported,
                "La ubicación indicada no está soportada",
                "proto",
            ),
            (
                gio::IOErrorEnum::TimedOut,
                "Tiempo de espera agotado",
                "offline",
            ),
            (
                gio::IOErrorEnum::HostNotFound,
                "Servidor desconocido",
                "offline",
            ),
            (
                gio::IOErrorEnum::HostUnreachable,
                "Servidor inaccesible",
                "offline",
            ),
            (
                gio::IOErrorEnum::NetworkUnreachable,
                "Red inaccesible",
                "offline",
            ),
            (
                gio::IOErrorEnum::ConnectionRefused,
                "Conexión rehusada",
                "offline",
            ),
            (gio::IOErrorEnum::NotConnected, "Sin conexión", "offline"),
            (gio::IOErrorEnum::BrokenPipe, "Tubería rota", "offline"),
            (
                gio::IOErrorEnum::Cancelled,
                "Operación cancelada",
                "offline",
            ),
            (
                gio::IOErrorEnum::FailedHandled,
                "Operación abortada",
                "auth",
            ),
            (
                gio::IOErrorEnum::Failed,
                "Error remoto desconocido",
                "unknown",
            ),
            (gio::IOErrorEnum::Failed, "NT_STATUS_LOGON_FAILURE", "auth"),
        ] {
            let error = glib::Error::new(kind, &format!("{message} secreto-sintetico"));
            let result = mount_error(&error);
            assert_eq!(result["code"], expected, "{kind:?}");
            assert!(!result.to_string().contains("secreto-sintetico"));
        }
        let missing = mount_error(&glib::Error::new(
            gio::IOErrorEnum::NotFound,
            "NT_STATUS_LOGON_FAILURE",
        ));
        assert_eq!(missing["code"], "noshare", "GIO codes take precedence");
        assert!(missing["error"].as_str().unwrap().contains("Ver carpetas"));
    }
    #[test]
    fn subprocess_deadline_kills_and_reaps_child() {
        let start = Instant::now();
        let output = run_process(
            Command::new("sleep").arg("10"),
            None,
            Duration::from_millis(50),
        )
        .unwrap();
        assert!(output.timed_out);
        assert!(start.elapsed() < Duration::from_secs(2));
    }
    #[test]
    #[ignore = "requires an isolated Samba fixture on loopback; never target user shares"]
    fn isolated_samba_authentication_mount_and_file_roundtrip() {
        let port: u16 = std::env::var("FLUENT_SMB_FIXTURE_PORT")
            .expect("fixture port")
            .parse()
            .unwrap();
        let mut value = json!({"type":"smb","host":"127.0.0.1","port":port,"share":"FluentFixture","user":"root","domain":"WORKGROUP","pass":"FluentFixtureOnly-2026"});
        let valid = location(&[value.clone()], true).unwrap();
        // Auth failure must exercise a fresh session, rather than a valid existing mount.
        let mut unmount = Command::new("gio");
        unmount.args(["mount", "-u", &smb_uri(&valid)]);
        let _ = run_process(&mut unmount, None, NETWORK_TIMEOUT);
        assert_eq!(smb_request(&valid, false)["ok"], 1);
        assert_eq!(
            smb_request(&valid, true)["shares"],
            json!(["FluentFixture"])
        );
        value["pass"] = json!("intentionally-wrong-fixture-password");
        let invalid = location(&[value.clone()], true).unwrap();
        assert_eq!(smb_request(&invalid, false)["code"], "auth");
        value["share"] = json!("DefinitelyMissingFixtureShare");
        value["pass"] = json!("FluentFixtureOnly-2026");
        assert_eq!(
            smb_request(&location(&[value], true).unwrap(), false)["code"],
            "noshare"
        );
        let invalid_mount = mount(&invalid);
        assert_eq!(invalid_mount["ok"], 0, "invalid credentials must not mount");
        assert_eq!(invalid_mount["code"], "auth", "{invalid_mount}");
        let mounted = mount(&valid);
        assert_eq!(mounted["ok"], 1, "{mounted}");
        let path = PathBuf::from(mounted["mountPath"].as_str().unwrap());
        assert_eq!(
            fs::read_to_string(path.join("fixture.txt")).unwrap(),
            "Only synthetic Fluent Explorer network QA.\n"
        );
        let roundtrip = path.join("fluent-network-roundtrip.txt");
        fs::write(&roundtrip, "isolated SMB roundtrip").unwrap();
        assert_eq!(
            fs::read_to_string(&roundtrip).unwrap(),
            "isolated SMB roundtrip"
        );
        let local = tempfile::tempdir().unwrap();
        let core = crate::ExplorerCore::with_dirs(
            local.path().join("home"),
            local.path().join("config"),
            local.path().join("cache"),
        )
        .unwrap();
        let trash = core.call("trash", json!([roundtrip])).unwrap();
        assert_eq!(trash["code"], "trash-unavailable", "{trash}");
        assert!(roundtrip.is_file());
        assert!(core.call("trash", json!([path])).is_err());
        assert!(core.call("permanentDelete", json!([roundtrip])).is_err());
        assert!(roundtrip.is_file());
        assert_eq!(
            core.call("permanentDelete", json!([roundtrip, {"confirm":true}]))
                .unwrap()["ok"],
            1
        );
        assert!(!roundtrip.exists());
        let source = local.path().join("fluent-core-copy-fixture");
        fs::create_dir_all(source.join("nested")).unwrap();
        fs::write(source.join("nested/data.txt"), "SMB core copy fixture").unwrap();
        fs::hard_link(source.join("nested/data.txt"), source.join("hardlink.txt")).unwrap();
        let mut copied = Vec::new();
        for _ in 0..2 {
            let result = core.call("copy", json!([source, path])).unwrap();
            assert_eq!(result["ok"], 1, "{result}");
            let name = result["newName"]
                .as_str()
                .unwrap_or("fluent-core-copy-fixture");
            let destination = path.join(name);
            assert_eq!(
                fs::read_to_string(destination.join("nested/data.txt")).unwrap(),
                "SMB core copy fixture"
            );
            assert_eq!(
                fs::read_to_string(destination.join("hardlink.txt")).unwrap(),
                "SMB core copy fixture"
            );
            copied.push(destination);
        }
        assert!(source.join("nested/data.txt").exists());
        assert_eq!(
            core.call("permanentDelete", json!([copied,{"confirm":true}]))
                .unwrap()["ok"],
            1
        );
        assert!(list_mounted()
            .iter()
            .any(|item| item["path"] == mounted["mountPath"]));
        let mut command = Command::new("gio");
        command.args(["mount", "-u", &smb_uri(&valid)]);
        assert!(
            run_process(&mut command, None, NETWORK_TIMEOUT)
                .unwrap()
                .success
        );
    }

    #[test]
    fn tcp_probe_handles_loopback_without_icmp() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let result = test_host("127.0.0.1", listener.local_addr().unwrap().port());
        assert_eq!(result["ok"], 1);
        // Reserve a distinct, non-listening TCP endpoint. Another concurrent
        // helper can inherit a just-closed listener between fork and exec.
        let closed = gio::Socket::new(
            gio::SocketFamily::Ipv4,
            gio::SocketType::Stream,
            gio::SocketProtocol::Tcp,
        )
        .unwrap();
        let host = gio::InetAddress::from_string("127.0.0.1").unwrap();
        closed
            .bind(&gio::InetSocketAddress::new(&host, 0), false)
            .unwrap();
        let bound = closed
            .local_address()
            .unwrap()
            .downcast::<gio::InetSocketAddress>()
            .unwrap();
        assert_eq!(test_host("127.0.0.1", bound.port())["ok"], 0);
    }
}
