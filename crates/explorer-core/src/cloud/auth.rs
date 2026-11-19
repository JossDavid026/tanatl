use super::{account_list, rclone, registry, require_enabled, root};
use crate::{string_arg, ExplorerCore};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use url::Url;

const EXPIRED: &str = "La conexión se canceló o caducó. Puedes volver a intentarlo.";
const WALLET: &str = "Desbloquea el llavero del escritorio y vuelve a conectar la cuenta.";
const APP: &str = "com.dvguzman.tanatl";
pub(super) struct Login {
    id: String,
    started: bool,
    deadline: Instant,
}

fn random_key() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .map_err(|e| e.to_string())?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}
pub(super) fn begin(core: &ExplorerCore) -> Result<Value, String> {
    let _guard = registry(core)?;
    require_enabled(core)?;
    let mut slot = core.cloud.login.lock().unwrap();
    if slot.as_ref().is_some_and(|s| s.deadline > Instant::now()) {
        return Err(
            "Ya hay una cuenta esperando autorización. Termina o cancela esa conexión.".into(),
        );
    }
    let id = random_key()?;
    *slot = Some(Login {
        id: id.clone(),
        started: false,
        deadline: Instant::now() + Duration::from_secs(15 * 60),
    });
    Ok(json!({"ok":1,"id":id}))
}
pub(super) fn cancel(core: &ExplorerCore, id: &str) -> Result<Value, String> {
    let mut slot = core.cloud.login.lock().unwrap();
    if slot.as_ref().is_some_and(|s| s.id == id) {
        *slot = None;
    }
    Ok(json!({"ok":1}))
}
fn check(core: &ExplorerCore, id: &str) -> Result<(), String> {
    if core
        .cloud
        .login
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|s| s.id == id && Instant::now() < s.deadline)
    {
        Ok(())
    } else {
        Err(EXPIRED.into())
    }
}
fn profile_type(name: &str) -> Option<&'static str> {
    for (base, kind) in [("Google Drive", "drive"), ("Nextcloud", "webdav")] {
        if name == base
            || name
                .strip_prefix(base)
                .and_then(|s| s.strip_prefix(' '))
                .is_some_and(|n| n.parse::<u32>().is_ok_and(|i| i >= 2 && i.to_string() == n))
        {
            return Some(kind);
        }
    }
    None
}
fn profile_path(core: &ExplorerCore, name: &str) -> PathBuf {
    root(core).join("accounts").join(format!("{name}.conf"))
}
pub(super) fn profiles(core: &ExplorerCore) -> Result<Vec<(String, &'static str)>, String> {
    let entries = match fs::read_dir(root(core).join("accounts")) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e.to_string()),
    };
    let mut items = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        if !entry.file_type().map_err(|e| e.to_string())?.is_file() {
            continue;
        }
        if let Some(name) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.strip_suffix(".conf"))
        {
            if let Some(provider) = profile_type(name) {
                items.push((name.to_owned(), provider));
            }
        }
    }
    items.sort_unstable();
    Ok(items)
}
pub(super) fn account_command(core: &ExplorerCore, name: &str) -> Result<Command, String> {
    let mut cmd = rclone(core);
    if profile_type(name).is_some()
        && profile_path(core, name)
            .try_exists()
            .map_err(|e| e.to_string())?
    {
        let lookup = format!(
            "secret-tool lookup application {APP} cloud {}",
            name.replace(' ', "-")
        );
        cmd.env_remove("RCLONE_CONFIG_PASS")
            .arg("--config")
            .arg(profile_path(core, name))
            .args(["--password-command", &lookup]);
    }
    Ok(cmd)
}
fn piped(mut cmd: Command, input: &[u8], error: &str) -> Result<Vec<u8>, String> {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| error.to_owned())?;
    let written = child.stdin.take().unwrap().write_all(input);
    let output = child.wait_with_output().map_err(|_| error)?;
    if !output.status.success() || written.is_err() {
        return Err(error.into());
    }
    Ok(output.stdout)
}
fn server(text: &str) -> Result<Url, String> {
    let invalid="Escribe la dirección HTTPS de tu servidor Nextcloud, por ejemplo https://nube.ejemplo.com.";
    let text = text.trim();
    if text.is_empty() || text.chars().any(char::is_control) {
        return Err(invalid.into());
    }
    let mut url = Url::parse(&if text.contains("://") {
        text.into()
    } else {
        format!("https://{text}")
    })
    .map_err(|_| invalid)?;
    let loopback = match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain("localhost")) => true,
        _ => false,
    };
    if !(url.scheme() == "https" || url.scheme() == "http" && loopback)
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid.into());
    }
    url.path_segments_mut().map_err(|_| invalid)?.pop_if_empty();
    Ok(url)
}
fn endpoint(base: &Url, segments: &[&str]) -> Url {
    let mut url = base.clone();
    url.path_segments_mut()
        .unwrap()
        .pop_if_empty()
        .extend(segments);
    url
}
fn trusted(base: &Url, v: &Value) -> Result<Url, String> {
    let bad =
        "Nextcloud devolvió una dirección de autorización de otro servidor o con formato inválido.";
    let url = Url::parse(v.as_str().ok_or(bad)?).map_err(|_| bad)?;
    if url.origin() != base.origin()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(bad.into());
    }
    Ok(url)
}
// curl does not follow redirects. Secrets are carried only on stdin, including the OCS header.
fn http(url: &Url, method: &str, body: &[u8], header: bool) -> Result<(u16, Value), String> {
    let err = "No se pudo contactar con Nextcloud. Revisa la dirección y la conexión.";
    let mut cmd = Command::new("curl");
    cmd.args([
        "-q",
        "--silent",
        "--connect-timeout",
        "8",
        "--max-time",
        "20",
        "--max-filesize",
        "262144",
        "--write-out",
        "\n%{http_code}",
        "--user-agent",
        "Tanatl",
        "--request",
        method,
    ]);
    if header {
        cmd.args(["--header", "@-", "--header", "OCS-APIRequest: true"]);
    } else if method == "POST" {
        cmd.args(["--data-binary", "@-"]);
    }
    cmd.arg("--url").arg(url.as_str());
    let data = piped(cmd, body, err)?;
    let i = data.iter().rposition(|&b| b == b'\n').ok_or(err)?;
    let code = std::str::from_utf8(&data[i + 1..])
        .ok()
        .and_then(|s| s.parse().ok())
        .ok_or(err)?;
    Ok((
        code,
        serde_json::from_slice(&data[..i]).unwrap_or(Value::Null),
    ))
}
fn field<'a>(obj: &'a Value, key: &str) -> Result<&'a str, String> {
    obj[key]
        .as_str()
        .filter(|s| !s.is_empty() && s.trim() == *s && !s.chars().any(char::is_control))
        .ok_or_else(|| "El proveedor devolvió datos de cuenta incompletos.".into())
}
fn nextcloud(
    base: &Url,
    open: impl FnOnce(&Url) -> Result<(), String>,
    check: impl Fn() -> Result<(), String>,
) -> Result<String, String> {
    let (code, flow) = http(
        &endpoint(base, &["index.php", "login", "v2"]),
        "POST",
        &[],
        false,
    )?;
    if code != 200 {
        return Err("Ese servidor no pudo iniciar el acceso de Nextcloud. Comprueba la dirección de inicio.".into());
    }
    let login = trusted(base, &flow["login"])?;
    let poll = trusted(base, &flow["poll"]["endpoint"])?;
    let body = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("token", field(&flow["poll"], "token")?)
        .finish();
    check()?;
    open(&login)?;
    let result = loop {
        check()?;
        match http(&poll, "POST", body.as_bytes(), false)? {
            (200, data) => break data,
            (404, _) => thread::sleep(Duration::from_secs(1)),
            _ => {
                return Err(
                    "Nextcloud rechazó la autorización. Vuelve a conectar la cuenta.".into(),
                )
            }
        }
    };
    check()?;
    let base = server(trusted(base, &result["server"])?.as_str())?;
    let user = field(&result, "loginName")?;
    let pass = field(&result, "appPassword")?;
    let auth = format!(
        "Authorization: Basic {}\n",
        STANDARD.encode(format!("{user}:{pass}"))
    );
    let mut who = endpoint(&base, &["ocs", "v2.php", "cloud", "user"]);
    who.set_query(Some("format=json"));
    let (code, account) = http(&who, "GET", auth.as_bytes(), true)?;
    if code != 200 {
        return Err(
            "Nextcloud autorizó el acceso, pero no permitió consultar la carpeta de la cuenta."
                .into(),
        );
    }
    let uid = field(&account["ocs"]["data"], "id")?;
    if uid == "." || uid == ".." || uid.contains('/') {
        return Err("Nextcloud devolvió un identificador de usuario inválido.".into());
    }
    let dav = endpoint(&base, &["remote.php", "dav", "files", uid, ""]);
    let mut cmd = Command::new("rclone");
    cmd.args(["obscure", "-"]);
    let obscure = piped(
        cmd,
        pass.as_bytes(),
        "No se pudo preparar la cuenta con rclone.",
    )?;
    let obscure = std::str::from_utf8(&obscure)
        .map_err(|e| e.to_string())?
        .trim();
    Ok(format!(
        "type = webdav\nvendor = nextcloud\nurl = {dav}\nuser = {user}\npass = {obscure}\n"
    ))
}
fn google(
    core: &ExplorerCore,
    id: &str,
    path: &Path,
    name: &str,
    client: &Value,
) -> Result<(), String> {
    let mut cmd = rclone(core);
    cmd.arg("--config").arg(path).args([
        "config",
        "create",
        name,
        "drive",
        "scope=drive",
        "config_is_local=true",
        "config_shared_client_id=true",
        "config_team_drive=false",
        "--no-output",
    ]);
    let credentials = if !client.is_null() {
        let cid = field(client, "client_id")?;
        let secret = field(client, "client_secret")?;
        if !cid.ends_with(".apps.googleusercontent.com")
            || ![cid, secret].iter().all(|s| {
                s.len() < 512
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
            })
        {
            return Err(
                "El archivo debe corresponder a un cliente de escritorio de Google.".into(),
            );
        }
        cmd.env("RCLONE_DRIVE_CLIENT_ID", cid)
            .env("RCLONE_DRIVE_CLIENT_SECRET", secret);
        Some((cid, secret))
    } else {
        None
    };
    // Isolate this child from credential overrides and the user's global rclone configuration.
    cmd.env_remove("RCLONE_CONFIG_PASS")
        .env_remove("RCLONE_PASSWORD_COMMAND");
    let mut child = cmd
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "No se pudo iniciar rclone para abrir Google Drive.")?;
    loop {
        if let Err(e) = check(core, id) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            if !status.success() {
                return Err("Google no autorizó la conexión. Si tu organización usa su propio cliente de escritorio, selecciónalo en Opciones de Google.".into());
            }
            break;
        }
        thread::sleep(Duration::from_millis(250));
    }
    let data = fs::read_to_string(path).map_err(|_| "No se recibió la autorización de Google.")?;
    if !data
        .lines()
        .filter_map(|line| line.strip_prefix("token = "))
        .filter_map(|v| serde_json::from_str::<Value>(v).ok())
        .any(|v| v["refresh_token"].as_str().is_some_and(|s| !s.is_empty()))
    {
        return Err(
            "Google no concedió acceso continuo a Drive. Vuelve a autorizar la cuenta.".into(),
        );
    }
    if let Some((cid, secret)) = credentials {
        let mut config: Vec<_> = data
            .lines()
            .filter(|s| !s.starts_with("client_id = ") && !s.starts_with("client_secret = "))
            .collect();
        let cid = format!("client_id = {cid}");
        let secret = format!("client_secret = {secret}");
        config.extend([&cid, &secret, ""]);
        fs::write(path, config.join("\n")).map_err(|e| e.to_string())?;
    }
    Ok(())
}
fn connect(core: &ExplorerCore, id: &str, args: &[Value]) -> Result<Value, String> {
    let kind = string_arg(args, 1)?;
    let label = match kind {
        "drive" => "Google Drive",
        "nextcloud" => "Nextcloud",
        _ => return Err("Selecciona Google Drive o Nextcloud.".into()),
    };
    let accounts = account_list(core)?;
    let name = (1..=10000)
        .map(|n| {
            if n == 1 {
                label.to_owned()
            } else {
                format!("{label} {n}")
            }
        })
        .find(|s| !accounts.iter().any(|a| a["name"] == *s))
        .ok_or("Demasiadas cuentas.")?;
    let stage = tempfile::Builder::new()
        .prefix("tanatl-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(gio::glib::user_runtime_dir())
        .map_err(|_| "No se pudo crear una sesión privada de autorización.")?;
    let path = stage.path().join("rclone.conf");
    check(core, id)?;
    if kind == "drive" {
        google(core, id, &path, &name, args.get(3).unwrap_or(&Value::Null))?;
    } else {
        let config = nextcloud(
            &server(string_arg(args, 2)?)?,
            |url| {
                gio::AppInfo::launch_default_for_uri(url.as_str(), None::<&gio::AppLaunchContext>)
                    .map_err(|_| "No se pudo abrir el navegador predeterminado.".into())
            },
            || check(core, id),
        )?;
        fs::write(&path, format!("[{name}]\n{config}")).map_err(|e| e.to_string())?;
    }
    check(core, id)?;
    let key = random_key()?;
    let mut crypt = Command::new("rclone");
    crypt
        .env_remove("RCLONE_CONFIG_PASS")
        .arg("--config")
        .arg(&path)
        .args([
            "--ask-password=false",
            "--password-command",
            "cat",
            "config",
            "encryption",
            "set",
        ]);
    piped(
        crypt,
        key.as_bytes(),
        "No se pudo proteger la cuenta con rclone.",
    )?;
    let data = fs::read(&path).map_err(|e| e.to_string())?;
    if !data.starts_with(b"# Encrypted rclone configuration File") {
        return Err("No se pudo cifrar la cuenta.".into());
    }
    let _guard = registry(core)?;
    require_enabled(core)?;
    check(core, id)?;
    let dir = root(core).join("accounts");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .map_err(|e| e.to_string())?;
    let destination = profile_path(core, &name);
    if destination.try_exists().map_err(|e| e.to_string())? {
        return Err("Ya existe otra cuenta con ese nombre. Vuelve a intentarlo.".into());
    }
    let mut file = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
    file.write_all(&data)
        .and_then(|_| file.as_file().sync_all())
        .map_err(|e| e.to_string())?;
    let attr = name.replace(' ', "-");
    let mut wallet = Command::new("secret-tool");
    wallet
        .arg("store")
        .arg(format!("--label=Tanatl · {name}"))
        .args(["application", APP, "cloud", &attr]);
    piped(wallet, key.as_bytes(), WALLET)?;
    let slot = core.cloud.login.lock().unwrap();
    let saved = if slot
        .as_ref()
        .is_some_and(|s| s.id == id && Instant::now() < s.deadline)
    {
        file.persist_noclobber(destination)
            .map(|_| ())
            .map_err(|e| e.to_string())
    } else {
        Err(EXPIRED.into())
    };
    if let Err(err) = saved {
        let _ = Command::new("secret-tool")
            .args(["clear", "application", APP, "cloud", &attr])
            .status();
        return Err(err);
    }
    Ok(json!({"ok":1,"name":name}))
}
pub(super) fn setup(core: &ExplorerCore, args: &[Value]) -> Result<Value, String> {
    let id = string_arg(args, 0)?;
    {
        let mut slot = core.cloud.login.lock().unwrap();
        let login = slot
            .as_mut()
            .filter(|s| s.id == id && !s.started && Instant::now() < s.deadline)
            .ok_or(EXPIRED)?;
        login.started = true;
    }
    let result = connect(core, id, args);
    cancel(core, id)?;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cloud::folder_list;

    #[test]
    fn login_urls_keep_the_installation_path_and_origin() {
        let base = server(" nube.example/instalación/ ").unwrap();
        assert_eq!(
            endpoint(&base, &["index.php", "login", "v2"]).as_str(),
            "https://nube.example/instalaci%C3%B3n/index.php/login/v2"
        );
        for invalid in [
            "http://nube.example",
            "file:///tmp/a",
            "https://u:p@nube.example",
            "https://nube.example/?token=1",
        ] {
            assert!(server(invalid).is_err());
        }
        for invalid in [
            "https://else.example/poll",
            "https://nube.example:8443/poll",
            "http://nube.example/poll",
            "https://u@nube.example/poll",
        ] {
            assert!(trusted(&base, &json!(invalid)).is_err());
        }
    }

    #[test]
    fn canceled_and_disabled_logins_cannot_register_accounts() {
        let temp = tempfile::tempdir().unwrap();
        let core = ExplorerCore::with_dirs(
            temp.path().join("home"),
            temp.path().join("config"),
            temp.path().join("cache"),
        )
        .unwrap();
        assert!(begin(&core).is_err());
        core.call("cloudSetEnabled", json!([true])).unwrap();
        let first = begin(&core).unwrap()["id"].as_str().unwrap().to_owned();
        assert!(begin(&core).is_err());
        cancel(&core, &first).unwrap();
        let second = begin(&core).unwrap()["id"].as_str().unwrap().to_owned();
        assert!(check(&core, &first).is_err());
        cancel(&core, &first).unwrap();
        check(&core, &second).unwrap();
        core.call("cloudSetEnabled", json!([false])).unwrap();
        assert!(check(&core, &second).is_err());
        assert!(profiles(&core).unwrap().is_empty());
    }

    #[test]
    #[ignore]
    fn denied_google_browser_consent_leaves_no_profile() {
        assert_eq!(
            std::env::var("TANATL_AUTH_TEST_ISOLATED").as_deref(),
            Ok("1")
        );
        let temp = tempfile::tempdir().unwrap();
        let mut core = ExplorerCore::with_dirs(
            temp.path().join("home"),
            temp.path().join("config"),
            temp.path().join("cache"),
        )
        .unwrap();
        core.cloud.config = Some(temp.path().join("empty.conf"));
        core.call("cloudSetEnabled", json!([true])).unwrap();
        let id = begin(&core).unwrap()["id"].clone();
        let response=core.call("cloudSetup",json!([id,"drive","",{"client_id":"fixture.apps.googleusercontent.com","client_secret":"test-only"}]));
        assert!(response.unwrap_err().contains("Google"));
        assert!(profiles(&core).unwrap().is_empty());
        assert!(begin(&core).is_ok());
    }

    // Run only with a disposable Nextcloud, browser handler and unlocked Secret Service.
    #[test]
    #[ignore]
    fn browser_login_saves_an_encrypted_account_and_browses_after_restart() {
        assert_eq!(
            std::env::var("TANATL_AUTH_TEST_ISOLATED").as_deref(),
            Ok("1")
        );
        let base = std::env::var("TANATL_AUTH_TEST_URL").unwrap();
        assert!(base.starts_with("http://127.0.0.1:"));
        let temp = tempfile::tempdir().unwrap();
        let reopen = || {
            let mut core = ExplorerCore::with_dirs(
                temp.path().join("home"),
                temp.path().join("config"),
                temp.path().join("cache"),
            )
            .unwrap();
            core.cloud.config = Some(temp.path().join("empty.conf"));
            core
        };
        let core = reopen();
        core.call("cloudSetEnabled", json!([true])).unwrap();
        let id = begin(&core).unwrap()["id"].clone();
        let result = core
            .call("cloudSetup", json!([id, "nextcloud", base]))
            .unwrap();
        assert_eq!(result, json!({"ok":1,"name":"Nextcloud"}));
        let sealed = fs::read_to_string(profile_path(&core, "Nextcloud")).unwrap();
        assert!(sealed.contains("RCLONE_ENCRYPT_V0:") && !sealed.contains("[Nextcloud]"));
        let fresh = reopen();
        let names = account_list(&fresh).unwrap();
        assert_eq!(names, [json!({"name":"Nextcloud","provider":"webdav"})]);
        let rows = folder_list(&fresh, &[json!("Nextcloud"), json!("")]).unwrap();
        assert!(rows["folders"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "Documents"));
    }
}
