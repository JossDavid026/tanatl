//! Public SSH identities and explicit local key management. Passphrases are entered
//! in the desktop OpenSSH prompt, never in command arguments or Explorer settings.
use crate::ExplorerCore;
use base64::{
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD},
    Engine,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 80
        && !name.starts_with(['.', '-'])
        && !name.ends_with(".pub")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}
pub(crate) fn identity_file(core: &ExplorerCore, name: &str) -> Result<PathBuf, String> {
    if !safe_name(name) {
        return Err("Nombre de llave inválido.".into());
    }
    let dir = core.home_dir.join(".ssh");
    let path = dir.join(name);
    let m = fs::symlink_metadata(&path)
        .map_err(|_| "No se encontró la llave privada en este equipo.")?;
    if !m.is_file() || m.uid() != rustix::process::getuid().as_raw() || m.mode() & 0o077 != 0 {
        return Err("Revisa el propietario y los permisos privados de la llave.".into());
    }
    Ok(path)
}
fn public_info(dir: &Path, name: &str) -> Option<Value> {
    if !safe_name(name) {
        return None;
    }
    let path = dir.join(format!("{name}.pub"));
    let meta = fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > 32768 {
        return None;
    }
    let text = fs::read_to_string(path).ok()?;
    let mut fields = text.split_whitespace();
    let kind = fields.next()?;
    let data = fields.next()?;
    if !(kind.starts_with("ssh-") || kind.starts_with("ecdsa-") || kind.starts_with("sk-")) {
        return None;
    }
    let hash = Sha256::digest(STANDARD.decode(data).ok()?);
    Some(
        json!({"name":name,"kind":kind,"public":format!("{kind} {data}"),"fingerprint":format!("SHA256:{}",STANDARD_NO_PAD.encode(hash))}),
    )
}
pub(crate) fn agent_socket() -> Option<PathBuf> {
    use std::os::unix::fs::FileTypeExt;
    let desktop = std::env::var_os("SSH_AUTH_SOCK").map(PathBuf::from);
    desktop
        .into_iter()
        .chain([gio::glib::user_runtime_dir().join("gcr/ssh")])
        .find(|p| p.is_absolute() && fs::metadata(p).is_ok_and(|m| m.file_type().is_socket()))
}
fn desktop_prompt(cmd: &mut Command) -> Result<(), String> {
    let helper = std::env::var_os("SSH_ASKPASS")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && p.is_file())
        .or_else(|| {
            [
                "/usr/bin/ksshaskpass",
                "/usr/lib/ssh/ssh-askpass",
                "/usr/bin/ssh-askpass",
            ]
            .iter()
            .map(PathBuf::from)
            .find(|p| p.is_file())
        })
        .ok_or("Instala un diálogo de OpenSSH, como ksshaskpass, para proteger la llave.")?;
    cmd.env("SSH_ASKPASS_REQUIRE", "force")
        .env("SSH_ASKPASS", helper)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Ok(())
}
pub(crate) fn call(
    core: &ExplorerCore,
    method: &str,
    args: &[Value],
) -> Option<Result<Value, String>> {
    if !matches!(method, "netKeys" | "netKeyCreate" | "netKeyUnlock") {
        return None;
    }
    Some((|| {
        let dir = core.home_dir.join(".ssh");
        if method == "netKeys" {
            let mut keys = Vec::new();
            match fs::read_dir(&dir) {
                Ok(entries) => {
                    for entry in entries.flatten() {
                        let file = entry.file_name();
                        let Some(name) = file.to_str().and_then(|s| s.strip_suffix(".pub")) else {
                            continue;
                        };
                        if identity_file(core, name).is_ok() {
                            if let Some(key) = public_info(&dir, name) {
                                keys.push(key)
                            }
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(_) => return Err("No se pudieron listar las llaves SSH.".into()),
            }
            keys.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
            return Ok(json!({"ok":1,"keys":keys}));
        }
        let name = crate::string_arg(args, 0)?;
        if !safe_name(name) {
            return Err("Usa letras, números, guiones o guiones bajos para la llave.".into());
        }
        if method == "netKeyUnlock" {
            let path = identity_file(core, name)?;
            let socket = agent_socket()
                .or_else(|| {
                    // Only start the desktop agent on the explicit Unlock action.
                    Command::new("systemctl")
                        .args(["--user", "start", "gcr-ssh-agent.socket"])
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status()
                        .ok()?;
                    agent_socket()
                })
                .ok_or("Activa un agente SSH en tu sesión y vuelve a desbloquear la llave.")?;
            let mut cmd = Command::new("ssh-add");
            cmd.env("SSH_AUTH_SOCK", socket);
            desktop_prompt(&mut cmd)?;
            if !cmd.arg(path).status().is_ok_and(|s| s.success()) {
                return Err("El agente SSH no pudo desbloquear la llave.".into());
            }
            return Ok(json!({"ok":1}));
        }
        if !dir.exists() {
            std::os::unix::fs::DirBuilderExt::mode(&mut fs::DirBuilder::new(), 0o700)
                .create(&dir)
                .map_err(|e| e.to_string())?;
        }
        if !fs::symlink_metadata(&dir).is_ok_and(|m| {
            m.is_dir() && m.uid() == rustix::process::getuid().as_raw() && m.mode() & 0o022 == 0
        }) {
            return Err("Revisa los permisos de tu carpeta .ssh.".into());
        }
        let target = dir.join(name);
        let pubtarget = dir.join(format!("{name}.pub"));
        if target.symlink_metadata().is_ok() || pubtarget.symlink_metadata().is_ok() {
            return Err("Ya existe una llave con ese nombre.".into());
        }
        let staging = tempfile::Builder::new()
            .prefix(".tanatl-")
            .tempdir_in(&dir)
            .map_err(|e| e.to_string())?;
        let key = staging.path().join("key");
        let mut cmd = Command::new("ssh-keygen");
        desktop_prompt(&mut cmd)?;
        if !cmd
            .args(["-q", "-t", "ed25519", "-C", name, "-f"])
            .arg(&key)
            .status()
            .is_ok_and(|s| s.success())
        {
            return Err("Se canceló la creación o no se pudo generar la llave.".into());
        }
        fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).map_err(|e| e.to_string())?;
        fs::hard_link(&key, &target).map_err(|_| "No se pudo guardar la llave con ese nombre.")?;
        if let Err(e) = fs::hard_link(key.with_extension("pub"), &pubtarget) {
            let _ = fs::remove_file(target);
            return Err(e.to_string());
        }
        Ok(json!({"ok":1,"key":public_info(&dir,name)}))
    })())
}
