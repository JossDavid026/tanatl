use crate::{storage, string_arg, ExplorerCore};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    fs,
    io::{self, Read},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

#[derive(Default)]
pub(crate) struct State {
    config: Option<PathBuf>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pair {
    id: String,
    account: String,
    provider: String,
    remote: String,
    local: PathBuf,
    device: u64,
    inode: u64,
    automatic: bool,
    last_attempt: i64,
    last_success: i64,
    error: String,
}

fn root(core: &ExplorerCore) -> PathBuf {
    core.config_dir.join("cloud")
}
fn lock_file(path: &Path) -> Result<fs::File, String> {
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(path)
        .map_err(|e| e.to_string())
}
fn registry(core: &ExplorerCore) -> Result<fs::File, String> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(root(core))
        .map_err(|e| e.to_string())?;
    let file = lock_file(&root(core).join("folders.lock"))?;
    file.lock().map_err(|e| e.to_string())?;
    Ok(file)
}
fn lease(core: &ExplorerCore, id: &str) -> Result<Option<fs::File>, String> {
    if id.is_empty() || !id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') {
        return Err("Identificador de carpeta inválido.".into());
    }
    let file = lock_file(&root(core).join(format!("{id}.lock")))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(e)) => Err(e.to_string()),
    }
}
const DISABLED: &str = "Activa la sincronización en la nube en Ajustes de Tanatl.";
fn enabled(core: &ExplorerCore) -> Result<bool, String> {
    Ok(storage::load(&root(core), "preferences", Value::Null)?["enabled"] == true)
}
fn require_enabled(core: &ExplorerCore) -> Result<(), String> {
    if enabled(core)? {
        Ok(())
    } else {
        Err(DISABLED.into())
    }
}
fn set_enabled(core: &ExplorerCore, args: &[Value]) -> Result<Value, String> {
    let enabled = args
        .first()
        .and_then(Value::as_bool)
        .ok_or("Indica si la nube está activada.")?;
    let _guard = registry(core)?;
    storage::save(&root(core), "preferences", &json!({"enabled":enabled}))
}
fn pairs(core: &ExplorerCore) -> Result<Vec<Pair>, String> {
    serde_json::from_value(storage::load(&root(core), "folders", json!([]))?)
        .map_err(|_| "No se pudieron leer las carpetas de Nube.".into())
}
fn save(core: &ExplorerCore, all: &[Pair]) -> Result<(), String> {
    fs::create_dir_all(root(core)).map_err(|e| e.to_string())?;
    storage::save(&root(core), "folders", &json!(all)).map(|_| ())
}
fn rclone(core: &ExplorerCore) -> Command {
    let mut c = Command::new("rclone");
    if let Some(config) = &core.cloud.config {
        c.arg("--config").arg(config);
    }
    c.args([
        "--ask-password=false",
        "--contimeout",
        "10s",
        "--timeout",
        "1m",
        "--retries",
        "1",
        "--low-level-retries",
        "2",
    ])
    .stdin(Stdio::null());
    c
}
fn read_output(mut stream: impl Read, limit: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    stream
        .by_ref()
        .take((limit + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        io::copy(&mut stream, &mut io::sink())?;
    }
    Ok(bytes)
}
fn execute(mut c: Command) -> Result<Vec<u8>, String> {
    let mut child = c
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                "Instala rclone para conectar Google Drive o Nextcloud.".to_owned()
            } else {
                e.to_string()
            }
        })?;
    const LIMIT: usize = 12 * 1024 * 1024;
    let (stdout, stderr) = std::thread::scope(|scope| {
        let err = child.stderr.take().unwrap();
        let reading = scope.spawn(move || read_output(err, 64 * 1024));
        let stdout = read_output(child.stdout.take().unwrap(), LIMIT);
        (stdout, reading.join().expect("stderr reader"))
    });
    let status = child.wait().map_err(|e| e.to_string())?;
    let stdout = stdout.map_err(|e| e.to_string())?;
    if status.success() {
        return if stdout.len() <= LIMIT {
            Ok(stdout)
        } else {
            Err("La lista de la nube es demasiado grande para mostrarla.".into())
        };
    }
    let stderr = stderr.map_err(|e| e.to_string())?;
    // Upstream diagnostics may contain remote URLs and user data. Return only known categories.
    let err = String::from_utf8_lossy(&stderr).to_lowercase();
    let msg = if err.contains("unknown flag") {
        "Actualiza rclone para usar las opciones de sincronización de Tanatl."
    } else if err.contains("--max-delete") || err.contains("too many deletes") {
        "Se detuvo la sincronización por la cantidad de archivos que se eliminarían. Revisa ambas carpetas."
    } else if err.contains("must run --resync") || err.contains("cannot find prior") {
        "Hay que reconstruir el historial. Revisa ambas carpetas y vuelve a vincularlas para iniciar una nueva sincronización."
    } else if err.contains("401") || err.contains("403") || err.contains("invalid_grant") {
        "El servicio rechazó el acceso. Revisa la autorización de la cuenta en rclone."
    } else if err.contains("lock file") {
        "Hay una sincronización pendiente para estas carpetas. Espera antes de reintentar."
    } else if err.contains("password") && err.contains("config") {
        "Desbloquea tu configuración de rclone antes de usar Nube."
    } else {
        "rclone no pudo completar la operación. Revisa la conexión, los permisos y la carpeta remota."
    };
    Err(msg.into())
}
fn safe_name(n: &str) -> bool {
    !n.trim().is_empty()
        && !n.starts_with('-')
        && !n
            .chars()
            .any(|c| c.is_control() || matches!(c, ':' | '/' | '\\' | ','))
}
fn account_list(core: &ExplorerCore) -> Result<Vec<Value>, String> {
    let mut c = rclone(core);
    c.args(["listremotes", "--json"]);
    let rows: Vec<Value> = serde_json::from_slice(&execute(c)?)
        .map_err(|_| "rclone no devolvió una lista de cuentas válida.")?;
    Ok(rows
        .into_iter()
        .filter_map(|v| {
            let n = v["name"].as_str()?;
            let t = v["type"].as_str()?;
            (safe_name(n) && matches!(t, "drive" | "webdav"))
                .then(|| json!({"name":n,"provider":t}))
        })
        .collect())
}
fn provider(core: &ExplorerCore, name: &str) -> Result<String, String> {
    account_list(core)?
        .into_iter()
        .find(|a| a["name"] == name)
        .and_then(|a| a["provider"].as_str().map(str::to_owned))
        .ok_or("La cuenta ya no está disponible en rclone.".into())
}
fn remote_path(v: &Value) -> Result<&str, String> {
    let s = v.as_str().ok_or("Indica una carpeta remota.")?;
    if !s.is_empty()
        && (s.chars().any(char::is_control)
            || s.split('/').any(|p| p.is_empty() || p == ".." || p == "."))
    {
        return Err("La carpeta remota debe ser relativa a la cuenta.".into());
    }
    Ok(s)
}
fn flags(c: &mut Command, provider: &str) {
    if provider == "drive" {
        c.args(["--drive-skip-gdocs", "--drive-skip-shortcuts"]);
    }
}
fn location(account: &str, path: &str) -> String {
    format!("{account}:{path}")
}
fn folder_list(core: &ExplorerCore, args: &[Value]) -> Result<Value, String> {
    let account = string_arg(args, 0)?;
    let path = remote_path(args.get(1).ok_or("Falta la ruta.")?)?;
    let mut c = rclone(core);
    flags(&mut c, &provider(core, account)?);
    c.args([
        "lsjson",
        "--dirs-only",
        "--no-modtime",
        "--no-mimetype",
        "--",
    ])
    .arg(location(account, path));
    let entries: Vec<Value> =
        serde_json::from_slice(&execute(c)?).map_err(|_| "No se pudieron leer las subcarpetas.")?;
    let mut folders: Vec<_> = entries
        .iter()
        .filter_map(|e| e["Name"].as_str())
        .filter(|n| !n.is_empty() && !n.contains('/') && remote_path(&json!(n)).is_ok())
        .collect();
    folders.sort_unstable();
    folders.dedup();
    Ok(json!({"ok":1,"folders":folders}))
}

fn overlaps(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}
fn add(core: &ExplorerCore, args: &[Value]) -> Result<Value, String> {
    let account = string_arg(args, 0)?;
    let remote = remote_path(args.get(1).ok_or("Falta la carpeta remota.")?)?;
    let provider = provider(core, account)?;
    let src = Path::new(string_arg(args, 2)?);
    if !src.is_absolute() {
        return Err("Elige una carpeta local.".into());
    }
    let local = fs::canonicalize(src).map_err(|_| "La carpeta local no está disponible.")?;
    let meta = fs::metadata(&local).map_err(|e| e.to_string())?;
    if !meta.is_dir()
        || core.home_dir.starts_with(&local)
        || [&core.config_dir, &core.cache_dir]
            .iter()
            .any(|p| overlaps(&local, p))
        || [".ssh", ".gnupg", ".config", ".local/share/keyrings"]
            .iter()
            .any(|p| overlaps(&local, &core.home_dir.join(p)))
    {
        return Err("Elige una carpeta de archivos distinta de las carpetas de configuración o del sistema.".into());
    }
    let _guard = registry(core)?;
    let mut all = pairs(core)?;
    require_enabled(core)?;
    if all.iter().any(|p| {
        overlaps(&p.local, &local)
            || (p.account == account && overlaps(Path::new(&p.remote), Path::new(remote)))
    }) {
        return Err("Ya hay una sincronización que incluye esa carpeta local o remota.".into());
    }
    fs::create_dir_all(root(core)).map_err(|e| e.to_string())?;
    let work = tempfile::Builder::new()
        .prefix("sync-")
        .tempdir_in(root(core))
        .map_err(|e| e.to_string())?;
    let id = work
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    all.push(Pair {
        id: id.clone(),
        account: account.into(),
        provider,
        remote: remote.into(),
        local,
        device: meta.dev(),
        inode: meta.ino(),
        automatic: false,
        last_attempt: 0,
        last_success: 0,
        error: String::new(),
    });
    save(core, &all)?;
    let _ = work.keep();
    Ok(json!({"ok":1,"id":id}))
}
fn setup() -> Result<Value, String> {
    for (program, arg) in [
        ("konsole", "-e"),
        ("gnome-terminal", "--"),
        ("xfce4-terminal", "-x"),
        ("xterm", "-e"),
    ] {
        match Command::new(program)
            .args([arg, "rclone", "config"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(mut child) => {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                return Ok(json!({"ok":1}));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("No se encontró una terminal para abrir el asistente de cuentas de rclone.".into())
}
fn run_once(core: &ExplorerCore, p: &Pair) -> Result<(), String> {
    let meta = fs::metadata(&p.local).map_err(|_| "La carpeta local no está disponible.")?;
    if meta.dev() != p.device
        || meta.ino() != p.inode
        || fs::canonicalize(&p.local).ok().as_ref() != Some(&p.local)
    {
        return Err("La carpeta local fue reemplazada o desmontada. Revisa su ubicación.".into());
    }
    if provider(core, &p.account)? != p.provider {
        return Err("Cambió el tipo de cuenta. Revisa el vínculo.".into());
    }
    let remote = location(&p.account, &p.remote);
    let mut stat = rclone(core);
    flags(&mut stat, &p.provider);
    stat.args(["lsjson", "--stat", "--no-modtime", "--no-mimetype", "--"])
        .arg(&remote);
    let info: Value = serde_json::from_slice(&execute(stat)?)
        .map_err(|_| "No se pudo verificar la carpeta remota.")?;
    if info["IsDir"] != true {
        return Err("La carpeta remota ya no está disponible.".into());
    }
    let work = root(core).join(&p.id);
    let mut c = rclone(core);
    flags(&mut c, &p.provider);
    c.args(["bisync", "--workdir"]).arg(&work).args([
        "--max-lock",
        "5m",
        "--resilient",
        "--recover",
        "--max-delete",
        "50",
        "--create-empty-src-dirs",
        "--conflict-resolve",
        "none",
        "--conflict-loser",
        "num",
    ]);
    if p.last_success == 0 {
        let backups = work.join("copias-iniciales");
        fs::create_dir_all(&backups).map_err(|e| e.to_string())?;
        let backup = tempfile::Builder::new()
            .prefix("copia-")
            .tempdir_in(backups)
            .map_err(|e| e.to_string())?
            .keep();
        c.args(["--resync-mode", "path2", "--backup-dir1"])
            .arg(backup);
    }
    c.arg("--").arg(&p.local).arg(&remote).stdout(Stdio::null());
    execute(c).map(|_| ())
}
fn run(core: &ExplorerCore, args: &[Value]) -> Result<Value, String> {
    let id = string_arg(args, 0)?;
    let automatic = args.get(1) == Some(&Value::Bool(true));
    let now = Utc::now().timestamp();
    let (p, _lease) = {
        let _guard = registry(core)?;
        if !enabled(core)? {
            return if automatic {
                Ok(json!({"ok":1,"skipped":true}))
            } else {
                Err(DISABLED.into())
            };
        }
        let mut all = pairs(core)?;
        let p = all
            .iter_mut()
            .find(|p| p.id == id)
            .ok_or("Esta carpeta ya no está vinculada.")?;
        if automatic && (!p.automatic || p.last_success == 0 || now - p.last_attempt < 900) {
            return Ok(json!({"ok":1,"skipped":true}));
        }
        let guard = lease(core, id)?.ok_or("La carpeta ya se está sincronizando.")?;
        p.last_attempt = now;
        let copy = p.clone();
        save(core, &all)?;
        (copy, guard)
    };
    let result = run_once(core, &p);
    let _guard = registry(core)?;
    let mut all = pairs(core)?;
    let p = all
        .iter_mut()
        .find(|p| p.id == id)
        .ok_or("Esta carpeta ya no está vinculada.")?;
    match &result {
        Ok(()) => {
            p.last_success = Utc::now().timestamp();
            p.error.clear();
        }
        Err(e) => p.error = e.clone(),
    }
    save(core, &all)?;
    result.map(|_| json!({"ok":1}))
}
fn edit(core: &ExplorerCore, method: &str, args: &[Value]) -> Result<Value, String> {
    if method == "cloudPairs" && !root(core).try_exists().map_err(|e| e.to_string())? {
        return Ok(json!({"ok":1,"enabled":false,"pairs":[]}));
    }
    let _guard = registry(core)?;
    let mut all = pairs(core)?;
    if method == "cloudPairs" {
        let list: Vec<_> = all
            .iter()
            .map(|p| {
                let mut v = json!(p);
                v["running"] = json!(lease(core, &p.id)?.is_none());
                let backups = root(core).join(&p.id).join("copias-iniciales");
                v["backups"] = json!(backups.is_dir().then_some(backups));
                Ok::<_, String>(v)
            })
            .collect::<Result<_, _>>()?;
        return Ok(json!({"ok":1,"enabled":enabled(core)?,"pairs":list}));
    }
    require_enabled(core)?;
    let id = string_arg(args, 0)?;
    let index = all
        .iter()
        .position(|p| p.id == id)
        .ok_or("Esta carpeta ya no está vinculada.")?;
    if lease(core, id)?.is_none() {
        return Err("Espera a que termine la sincronización.".into());
    }
    if method == "cloudRemove" {
        all.remove(index);
    } else {
        let enabled = args
            .get(1)
            .and_then(Value::as_bool)
            .ok_or("Elige un modo de sincronización.")?;
        if enabled && all[index].last_success == 0 {
            return Err("Completa primero una sincronización manual.".into());
        }
        all[index].automatic = enabled;
    }
    save(core, &all)?;
    Ok(json!({"ok":1}))
}
pub(crate) fn call(
    core: &ExplorerCore,
    method: &str,
    args: &[Value],
) -> Option<Result<Value, String>> {
    // Browsing and the account wizard can invoke rclone before taking a registry lock.
    if matches!(
        method,
        "cloudAccounts" | "cloudSetup" | "cloudFolders" | "cloudAdd"
    ) {
        if let Err(err) = require_enabled(core) {
            return Some(Err(err));
        }
    }
    Some(match method {
        "cloudSetEnabled" => set_enabled(core, args),
        "cloudAccounts" => account_list(core).map(|accounts| json!({"ok":1,"accounts":accounts})),
        "cloudSetup" => setup(),
        "cloudFolders" => folder_list(core, args),
        "cloudAdd" => add(core, args),
        "cloudRun" => run(core, args),
        "cloudPairs" | "cloudAutomatic" | "cloudRemove" => edit(core, method, args),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_and_account_names_remain_literal() {
        for invalid in ["/root", "../other", "a/./b", "a//b", "a/", "a\nb"] {
            assert!(remote_path(&json!(invalid)).is_err());
        }
        for valid in ["", "Mi carpeta/Documentos 2026", "Fotos & vídeos"] {
            assert_eq!(remote_path(&json!(valid)).unwrap(), valid);
        }
        for invalid in ["--config", ":local", "drive,token=x", "a/b", ""] {
            assert!(!safe_name(invalid));
        }
        assert!(safe_name("Mi Nextcloud"));
        assert!(overlaps(Path::new(""), Path::new("privado/a")));
        assert!(!overlaps(Path::new("fotos"), Path::new("fotos viejas")));
    }
    #[test]
    fn cloud_is_opt_in_and_the_choice_survives_restarting() {
        let dir = tempfile::tempdir().unwrap();
        let reopen = || {
            ExplorerCore::with_dirs(
                dir.path().join("home"),
                dir.path().join("config"),
                dir.path().join("cache"),
            )
            .unwrap()
        };
        let core = reopen();
        let status = || reopen().call("cloudPairs", json!([])).unwrap()["enabled"].clone();
        assert_eq!(status(), false);
        assert!(!root(&core).exists());
        for enabled in [true, false] {
            core.call("cloudSetEnabled", json!([enabled])).unwrap();
            assert_eq!(status(), enabled);
        }
    }
    #[test]
    fn due_and_concurrent_runs_do_not_contact_any_account() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let core =
            ExplorerCore::with_dirs(dir.join("home"), dir.join("settings"), dir.join("cache"))
                .unwrap();
        let mut p = Pair {
            id: "existing".into(),
            account: "unconfigured".into(),
            provider: "drive".into(),
            remote: String::new(),
            local: dir.join("folder"),
            device: 0,
            inode: 0,
            automatic: true,
            last_attempt: Utc::now().timestamp(),
            last_success: 1,
            error: String::new(),
        };
        save(&core, &[p.clone()]).unwrap();
        assert_eq!(
            core.call("cloudPairs", json!([])).unwrap()["enabled"],
            false
        );
        for cmd in [
            "cloudSetup",
            "cloudFolders",
            "cloudAccounts",
            "cloudAdd",
            "cloudRun",
            "cloudAutomatic",
            "cloudRemove",
        ] {
            assert_eq!(core.call(cmd, json!(["existing"])).unwrap_err(), DISABLED);
        }
        assert_eq!(
            core.call("cloudRun", json!(["existing", true])).unwrap()["skipped"],
            true
        );
        core.call("cloudSetEnabled", json!([true])).unwrap();
        assert_eq!(
            core.call("cloudRun", json!(["existing", true])).unwrap()["skipped"],
            true
        );
        let held = lease(&core, &p.id).unwrap().unwrap();
        assert!(core.call("cloudRun", json!(["existing"])).is_err());
        assert!(core.call("cloudRemove", json!(["existing"])).is_err());
        assert_eq!(
            core.call("cloudPairs", json!([])).unwrap()["pairs"][0]["running"],
            true
        );
        core.call("cloudSetEnabled", json!([false])).unwrap();
        let state = core.call("cloudPairs", json!([])).unwrap();
        assert_eq!(state["enabled"], false);
        assert_eq!(state["pairs"][0]["running"], true);
        assert_eq!(state["pairs"][0]["automatic"], true);
        drop(held);
        core.call("cloudSetEnabled", json!([true])).unwrap();
        p.last_success = 0;
        p.last_attempt = 0;
        save(&core, &[p]).unwrap();
        assert!(core
            .call("cloudAutomatic", json!(["existing", true]))
            .is_err());
        assert_eq!(
            core.call("cloudRun", json!(["existing", true])).unwrap()["skipped"],
            true
        );
    }

    // Opt in with an isolated rclone configuration and a disposable loopback WebDAV server.
    // The remote path is newly generated for every run, including with a real Nextcloud fixture.
    #[test]
    #[ignore = "requires FLUENT_CLOUD_FIXTURE_CONFIG containing the isolated NextcloudFixture account"]
    fn bisync_with_disposable_webdav_account() {
        let cfg = std::env::var_os("FLUENT_CLOUD_FIXTURE_CONFIG").expect("isolated test config");
        let dir = tempfile::tempdir().unwrap();
        let mut core = ExplorerCore::with_dirs(
            dir.path().join("home"),
            dir.path().join("config"),
            dir.path().join("cache"),
        )
        .unwrap();
        core.cloud.config = Some(PathBuf::from(cfg));
        let ipc = |name: &str, args: Value| core.call(name, args).unwrap();
        ipc("cloudSetEnabled", json!([true]));
        let cloud = ipc("cloudAccounts", json!([]));
        assert_eq!(cloud["accounts"].as_array().unwrap().len(), 2);
        assert!(cloud["accounts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["provider"] == "drive"));
        let account = "NextcloudFixture";
        let folder = dir
            .path()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .trim_start_matches('.');
        let remote = location(account, folder);
        let src = dir.path().join("pc");
        fs::create_dir(&src).unwrap();
        let upstream = dir.path().join("remote");
        fs::create_dir_all(upstream.join("subcarpeta")).unwrap();
        fs::write(src.join("subir.txt"), "local").unwrap();
        fs::write(src.join("ambos.txt"), "original local").unwrap();
        fs::write(upstream.join("ambos.txt"), "versión remota inicial").unwrap();
        fs::write(upstream.join("subcarpeta/bajar.txt"), "remoto").unwrap();
        let cli = |args: &[&str]| {
            let mut c = rclone(&core);
            c.args(args);
            execute(c).unwrap()
        };
        cli(&["copy", upstream.to_str().unwrap(), &remote]);
        assert_eq!(
            ipc("cloudFolders", json!([account, folder]))["folders"],
            json!(["subcarpeta"])
        );
        let id = ipc("cloudAdd", json!([account, folder, src]))["id"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(core
            .call("cloudAdd", json!([account, folder, upstream]))
            .is_err());
        ipc("cloudRun", json!([id]));
        assert_eq!(
            fs::read(src.join("ambos.txt")).unwrap(),
            "versión remota inicial".as_bytes()
        );
        assert_eq!(
            fs::read(src.join("subcarpeta/bajar.txt")).unwrap(),
            b"remoto"
        );
        assert_eq!(cli(&["cat", &format!("{remote}/subir.txt")]), b"local");
        let backups = root(&core).join(&id).join("copias-iniciales");
        assert!(fs::read_dir(backups).unwrap().flatten().any(|e| fs::read(
            e.path().join("ambos.txt")
        )
        .ok()
        .as_deref()
            == Some(b"original local")));
        fs::write(src.join("ambos.txt"), "edición de la PC mucho más larga").unwrap();
        fs::write(upstream.join("ambos.txt"), "otra edición remota").unwrap();
        cli(&[
            "copyto",
            upstream.join("ambos.txt").to_str().unwrap(),
            &format!("{remote}/ambos.txt"),
        ]);
        ipc("cloudRun", json!([id]));
        let contents: Vec<_> = fs::read_dir(&src)
            .unwrap()
            .flatten()
            .filter_map(|e| fs::read(e.path()).ok())
            .collect();
        for version in ["edición de la PC mucho más larga", "otra edición remota"] {
            assert!(contents.iter().any(|v| v == version.as_bytes()));
        }
        fs::remove_file(src.join("subir.txt")).unwrap();
        ipc("cloudRun", json!([id]));
        assert!(!String::from_utf8(cli(&["lsf", &remote]))
            .unwrap()
            .lines()
            .any(|n| n == "subir.txt"));
        ipc("cloudAutomatic", json!([id, true]));
        assert_eq!(ipc("cloudRun", json!([id, true]))["skipped"], true);
        {
            let _registry = registry(&core).unwrap();
            let mut all = pairs(&core).unwrap();
            all[0].last_attempt -= 901;
            save(&core, &all).unwrap();
        }
        fs::write(src.join("automatico.txt"), "nuevo").unwrap();
        ipc("cloudRun", json!([id, true]));
        assert_eq!(cli(&["cat", &format!("{remote}/automatico.txt")]), b"nuevo");
        // Removing the root in the provider must never turn the PC into an empty mirror.
        cli(&["moveto", &remote, &format!("{remote}-movido")]);
        assert!(core.call("cloudRun", json!([id])).is_err());
        assert!(src.join("subcarpeta/bajar.txt").is_file());
        cli(&["moveto", &format!("{remote}-movido"), &remote]);
        ipc("cloudRemove", json!([id]));
        assert!(src.join("subcarpeta/bajar.txt").is_file());
        assert_eq!(
            cli(&["cat", &format!("{remote}/subcarpeta/bajar.txt")]),
            b"remoto"
        );
    }
}
