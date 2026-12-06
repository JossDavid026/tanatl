//! Optional Git panel. Reading local references and updating a remote are distinct actions.
use crate::{local_command, ExplorerCore};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Component, Path, PathBuf},
    process::Command,
    sync::{atomic::AtomicBool, Mutex},
    time::{Duration, Instant},
};

#[derive(Default)]
pub(crate) struct State {
    cache: Mutex<BTreeMap<PathBuf, (Instant, Value)>>,
    busy: Mutex<BTreeSet<PathBuf>>,
}
const LIMIT: usize = 4 << 20;
fn git(path: &Path, args: &[&str], cancel: &AtomicBool, remote: bool) -> Result<Vec<u8>, String> {
    let mut cmd = Command::new("git");
    cmd.current_dir(path)
        .env("LC_ALL", "C")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "https:ssh")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args([
            "--no-pager",
            "--literal-pathspecs",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "color.ui=false",
            "-c",
            "diff.ignoreSubmodules=all",
        ])
        .args(args);
    let r = local_command::run(
        &mut cmd,
        Duration::from_secs(if remote { 300 } else { 30 }),
        LIMIT,
        cancel,
    )?;
    if !r.status.success() {
        if remote {
            return Err(format!("Git terminó con {}. Comprueba la conexión, permisos y referencia y actualiza el panel",r.status));
        }
        return Err(String::from_utf8_lossy(&r.stderr)
            .chars()
            .take(1500)
            .collect());
    }
    Ok(r.stdout)
}
fn read(path: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    git(path, args, &AtomicBool::new(false), false)
}
pub(crate) fn short_status(path: &Path) -> Result<Value, String> {
    let bytes = read(
        path,
        &[
            "-c",
            "core.quotepath=false",
            "-c",
            "status.relativePaths=true",
            "status",
            "--short",
            "--branch",
            "--no-renames",
            "--ignore-submodules=all",
            "--",
            ".",
        ],
    )?;
    Ok(json!({"text":String::from_utf8_lossy(&bytes)}))
}
fn root(path: &Path) -> Result<Option<PathBuf>, String> {
    if !path.is_absolute() || !path.is_dir() {
        return Err("Elige una carpeta existente".into());
    }
    if !path
        .ancestors()
        .any(|p| p.join(".git").symlink_metadata().is_ok())
    {
        return Ok(None);
    }
    let out = read(path, &["rev-parse", "--show-toplevel"])?;
    use std::os::unix::ffi::OsStrExt;
    let result = PathBuf::from(std::ffi::OsStr::from_bytes(
        out.strip_suffix(b"\n").unwrap_or(&out),
    ));
    if !result.is_absolute() {
        return Err("La raíz de Git no es una ruta absoluta".into());
    }
    Ok(Some(result))
}
fn status(dir: &Path) -> Result<Value, String> {
    let data = read(
        dir,
        &[
            "status",
            "--porcelain=v2",
            "--branch",
            "--ahead-behind",
            "--untracked-files=all",
            "--ignored=matching",
            "--no-renames",
            "--ignore-submodules=all",
            "-z",
        ],
    )?;
    use sha2::{Digest, Sha256};
    let mut fingerprint = Sha256::new();
    fingerprint.update(&data);
    fingerprint.update(read(
        dir,
        &[
            "diff",
            "--cached",
            "--raw",
            "--no-abbrev",
            "-z",
            "--no-ext-diff",
            "--no-renames",
            "--",
        ],
    )?);
    let review = format!("{:x}", fingerprint.finalize());
    let mut branch = "";
    let mut oid = "";
    let mut upstream = "";
    let (mut ahead, mut behind) = (0, 0);
    let mut rows = Vec::new();
    let (mut dirty, mut conflicted, mut staged, mut count) = (false, false, false, 0);
    for record in data.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        if record.starts_with(b"# ") {
            let h = std::str::from_utf8(record).unwrap_or("");
            if let Some(s) = h.strip_prefix("# branch.head ") {
                branch = s;
            }
            if let Some(s) = h.strip_prefix("# branch.oid ") {
                oid = s;
            }
            if let Some(s) = h.strip_prefix("# branch.upstream ") {
                upstream = s;
            }
            if let Some(s) = h.strip_prefix("# branch.ab ") {
                let mut n = s
                    .split_whitespace()
                    .map(|v| v.trim_start_matches(['+', '-']).parse::<u64>().unwrap_or(0));
                ahead = n.next().unwrap_or(0);
                behind = n.next().unwrap_or(0);
            }
            continue;
        }
        let (kind, fields) = match record[0] {
            b'1' => ("tracked", 9),
            b'u' => ("conflict", 11),
            b'?' => ("new", 2),
            b'!' => ("ignored", 2),
            _ => return Err("Formato de estado Git desconocido".into()),
        };
        let f: Vec<_> = record.splitn(fields, |b| *b == b' ').collect();
        if f.len() != fields {
            return Err("Registro Git incompleto".into());
        }
        let xy = if fields > 2 {
            std::str::from_utf8(f[1]).map_err(|e| e.to_string())?
        } else {
            ""
        };
        dirty |= kind != "ignored";
        conflicted |= kind == "conflict";
        staged |= kind == "tracked" && !xy.starts_with('.');
        count += 1;
        if rows.len() < 1000 {
            let name = f[fields - 1];
            rows.push(json!({"path":String::from_utf8_lossy(name),"addressable":std::str::from_utf8(name).is_ok(),"kind":kind,"xy":xy}));
        }
    }
    Ok(
        json!({"ok":1,"review":review,"root":dir,"branch":branch,"oid":oid,"upstream":upstream,"ahead":ahead,"behind":behind,"dirty":dirty,"conflicts":conflicted,"staged":staged,"rows":rows,"count":count,"summary":format!("{} · {} · {}",dir.display(),branch,if dirty {"Con cambios"}else{"Limpio"})}),
    )
}
fn lines(dir: &Path, args: &[&str]) -> Result<Vec<String>, String> {
    Ok(String::from_utf8_lossy(&read(dir, args)?)
        .lines()
        .take(500)
        .map(str::to_owned)
        .collect())
}
fn tuples(dir: &Path, args: &[&str], width: usize) -> Result<Vec<Vec<String>>, String> {
    let data = read(dir, args)?;
    let data = data.strip_suffix(&[0]).unwrap_or(&data);
    if data.is_empty() {
        return Ok(Vec::new());
    }
    let fields: Vec<_> = data.split(|b| *b == 0).collect();
    if fields.len() % width != 0 {
        return Err("Historial de Git incompleto".into());
    }
    Ok(fields
        .chunks_exact(width)
        .map(|group| {
            group
                .iter()
                .map(|f| String::from_utf8_lossy(f).into_owned())
                .collect()
        })
        .collect())
}
pub fn invalidate(core: &ExplorerCore, folder: &Path) {
    core.git
        .cache
        .lock()
        .unwrap()
        .retain(|r, _| !folder.starts_with(r) && !r.starts_with(folder));
}
pub(crate) fn panel(core: &ExplorerCore, path: &Path, refresh: bool) -> Result<Value, String> {
    let Some(dir) = root(path)? else {
        return Ok(json!({"ok":1,"root":null,"summary":"Carpeta sin repositorio"}));
    };
    if let Some((time, data)) = core.git.cache.lock().unwrap().get(&dir) {
        if !refresh && time.elapsed() < Duration::from_secs(3) {
            return Ok(data.clone());
        }
    }
    let mut v = status(&dir)?;
    v["commits"] = if v["oid"] == "(initial)" {
        json!([])
    } else {
        json!(tuples(
            &dir,
            &[
                "log",
                "-40",
                "-z",
                "--no-show-signature",
                "--format=%H%x00%an%x00%aI%x00%s",
                "--"
            ],
            4
        )?)
    };
    v["branches"] = json!(lines(
        &dir,
        &[
            "for-each-ref",
            "--count=500",
            "--format=%(refname)",
            "refs/heads",
            "refs/remotes"
        ]
    )?);
    v["remotes"] = json!(lines(&dir, &["remote"])?);
    v["stashes"] = json!(tuples(
        &dir,
        &["stash", "list", "-40", "-z", "--format=%gd%x00%H%x00%gs"],
        3
    )?);
    let mut cache = core.git.cache.lock().unwrap();
    if cache.len() >= 24 {
        if let Some(old) = cache
            .iter()
            .min_by_key(|(_, v)| v.0)
            .map(|(k, _)| k.clone())
        {
            cache.remove(&old);
        }
    }
    cache.insert(dir, (Instant::now(), v.clone()));
    Ok(v)
}
fn text<'a>(v: &'a Value, key: &str) -> Result<&'a str, String> {
    v[key]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 4096 && !s.contains('\0'))
        .ok_or_else(|| format!("Falta el valor de {key}"))
}
fn name(v: &str) -> Result<&str, String> {
    if v.starts_with('-') || v.is_empty() || v.chars().any(char::is_control) {
        return Err("Nombre Git inválido".into());
    }
    Ok(v)
}
fn relative(s: &str) -> Result<&str, String> {
    let path = Path::new(s);
    if s.is_empty()
        || !path
            .components()
            .all(|c| matches!(c,Component::Normal(n) if n!=".git"))
    {
        return Err("Ruta de trabajo inválida".into());
    }
    Ok(s)
}
fn oid(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}
pub(crate) fn detail(_core: &ExplorerCore, path: &Path, opts: &Value) -> Result<Value, String> {
    let dir = root(path)?.ok_or("Repositorio no disponible")?;
    let content = match text(opts, "view")? {
        "visual" => {
            use std::io::Read;
            let file = relative(text(opts, "file")?)?;
            let blob = format!(":{file}");
            let left = read(&dir, &["cat-file", "blob", &blob])?;
            let input =
                crate::analysis::regular_file(&dir.join(file)).map_err(|e| e.to_string())?;
            let mut right = Vec::new();
            input
                .take((256 << 10) + 1)
                .read_to_end(&mut right)
                .map_err(|e| e.to_string())?;
            return crate::visual_compare::git_text(&left, &right);
        }
        "commit" => {
            let id = text(opts, "oid")?;
            if !oid(id) {
                return Err("Commit inválido".into());
            }
            let files = read(
                &dir,
                &[
                    "diff-tree",
                    "-r",
                    "--root",
                    "-m",
                    "--no-commit-id",
                    "--name-only",
                    "-z",
                    id,
                    "--",
                ],
            )?;
            return Ok(
                json!({"ok":1,"files":files.split(|b|*b==0).filter(|p|!p.is_empty()).take(1000).map(|p|String::from_utf8_lossy(p)).collect::<Vec<_>>() }),
            );
        }
        "diff" | "staged" => {
            let file = relative(text(opts, "file")?)?;
            let mut args = vec!["diff", "--no-ext-diff", "--no-textconv", "--no-renames"];
            if opts["view"] == "staged" {
                args.push("--cached");
            }
            args.extend(["--", file]);
            read(&dir, &args)?
        }
        "commitDiff" => {
            let id = text(opts, "oid")?;
            if !oid(id) {
                return Err("Commit inválido".into());
            }
            let file = relative(text(opts, "file")?)?;
            read(
                &dir,
                &[
                    "show",
                    "--format=",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-renames",
                    id,
                    "--",
                    file,
                ],
            )?
        }
        _ => return Err("Vista Git desconocida".into()),
    };
    Ok(json!({"ok":1,"text":String::from_utf8_lossy(&content)}))
}
fn remote_url(url: &str) -> bool {
    if url.starts_with('-')
        || url.chars().any(char::is_whitespace)
        || url.chars().any(char::is_control)
    {
        return false;
    }
    if let Some(rest) = url.strip_prefix("https://") {
        return !rest.split('/').next().unwrap_or("").contains('@')
            && rest.contains('/')
            && !url.contains(['?', '#']);
    }
    if let Some(rest) = url.strip_prefix("ssh://") {
        let host = rest.split('/').next().unwrap_or("");
        return !host.split_once('@').is_some_and(|(u, _)| u.contains(':')) && rest.contains('/');
    }
    url.split_once(':').is_some_and(|(host, path)| {
        !path.is_empty() && host.contains('@') && !host.contains('/') && !path.starts_with(':')
    })
}
pub fn operate(
    core: &ExplorerCore,
    path: &Path,
    opts: &Value,
    cancel: &AtomicBool,
) -> Result<Value, String> {
    if opts["confirmed"] != true {
        return Err("Confirma la operación Git".into());
    }
    let op = text(opts, "action")?;
    let existing = root(path)?;
    let dir = existing
        .as_deref()
        .unwrap_or(path)
        .canonicalize()
        .map_err(|e| e.to_string())?;
    {
        let mut busy = core.git.busy.lock().unwrap();
        if !busy.insert(dir.clone()) {
            return Err("Otra ventana está operando sobre este repositorio".into());
        }
    }
    let result = (|| {
        if matches!(op, "init" | "clone") {
            if existing.is_some() {
                return Err("Elige una carpeta situada fuera de un repositorio".into());
            }
            if op == "init" {
                git(&dir, &["init", "--", "."], cancel, false)?;
            } else {
                let url = text(opts, "url")?;
                let leaf = name(text(opts, "folder")?)?;
                if !remote_url(url)
                    || Path::new(leaf).file_name() != Some(leaf.as_ref())
                    || dir.join(leaf).symlink_metadata().is_ok()
                {
                    return Err(
                        "La clonación requiere HTTPS o SSH y un nombre nuevo dentro de la carpeta"
                            .into(),
                    );
                }
                git(
                    &dir,
                    &["clone", "--no-recurse-submodules", "--", url, leaf],
                    cancel,
                    true,
                )?;
            }
            return Ok(json!({"ok":1}));
        }
        if existing.is_none() || Some(dir.as_path()) != opts["root"].as_str().map(Path::new) {
            return Err("Cambió la raíz del repositorio".into());
        }
        let state = status(&dir)?;
        if state["oid"] != opts["oid"]
            || state["branch"] != opts["branch"]
            || state["review"] != opts["review"]
        {
            return Err("Cambió HEAD. Actualiza el panel".into());
        }
        let mut remote = false;
        let args = match op {
            "stage" | "unstage" => {
                let file = relative(text(opts, "file")?)?;
                let r = state["rows"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|r| {
                        r["path"] == file && r["addressable"] == true && r["kind"] != "ignored"
                    })
                    .ok_or("El archivo cambió. Actualiza el panel")?;
                if r["xy"] != opts["xy"] || r["kind"] != opts["kind"] {
                    return Err("El estado del archivo cambió".into());
                }
                if op == "stage" {
                    vec!["add", "--", file]
                } else if state["oid"] == "(initial)" {
                    vec!["rm", "--cached", "--", file]
                } else {
                    vec!["restore", "--staged", "--", file]
                }
            }
            "commit" => {
                if state["conflicts"] == true || state["staged"] != true {
                    return Err(
                        "Prepara los archivos y resuelve los conflictos antes del commit".into(),
                    );
                }
                vec!["commit", "-m", text(opts, "message")?]
            }
            "branch" | "switch" => {
                let branch = name(text(opts, "value")?)?;
                read(&dir, &["check-ref-format", "--branch", branch])?;
                if op == "branch" {
                    vec!["branch", "--", branch]
                } else {
                    if state["dirty"] == true {
                        return Err("Guarda los cambios antes de cambiar de rama".into());
                    }
                    vec![
                        "switch",
                        "--no-guess",
                        "--no-overwrite-ignore",
                        "--",
                        branch,
                    ]
                }
            }
            "stash" => {
                if state["dirty"] != true || state["conflicts"] == true {
                    return Err(
                        "Revisa los cambios y los conflictos antes de guardar un stash".into(),
                    );
                }
                vec![
                    "stash",
                    "push",
                    "--include-untracked",
                    "-m",
                    text(opts, "message")?,
                ]
            }
            "apply" => {
                let id = text(opts, "value")?;
                if !oid(id)
                    || state["dirty"] == true
                    || !tuples(&dir, &["stash", "list", "-40", "-z", "--format=%H"], 1)?
                        .iter()
                        .any(|r| r[0] == id)
                {
                    return Err("Revisa el stash y guarda los cambios pendientes".into());
                }
                vec!["stash", "apply", id]
            }
            "fetch" | "pull" | "push" => {
                remote = true;
                let selected = name(text(opts, "remote")?)?;
                if !lines(&dir, &["remote"])?.iter().any(|r| r == selected) {
                    return Err("Remoto desconocido".into());
                }
                if op == "fetch" {
                    vec![
                        "fetch",
                        "--no-prune",
                        "--no-recurse-submodules",
                        "--",
                        selected,
                    ]
                } else {
                    let branch = name(text(&state, "branch")?)?;
                    if branch == "(detached)" || state["conflicts"] == true {
                        return Err("Selecciona una rama local y resuelve los conflictos".into());
                    }
                    if op == "pull" {
                        if state["dirty"] == true {
                            return Err(
                                "Guarda los cambios antes de incorporar la rama remota".into()
                            );
                        }
                        git(
                            &dir,
                            &[
                                "fetch",
                                "--no-prune",
                                "--no-tags",
                                "--no-recurse-submodules",
                                "--",
                                selected,
                                branch,
                            ],
                            cancel,
                            true,
                        )?;
                        let fetched =
                            read(&dir, &["rev-parse", "--verify", "FETCH_HEAD^{commit}"])?;
                        let fetched = std::str::from_utf8(&fetched)
                            .map_err(|e| e.to_string())?
                            .trim_end();
                        if !oid(fetched) || status(&dir)?["review"] != state["review"] {
                            return Err(
                                "Cambió el repositorio durante fetch. Actualiza el panel".into()
                            );
                        }
                        git(
                            &dir,
                            &[
                                "merge",
                                "--ff-only",
                                "--no-autostash",
                                "--no-overwrite-ignore",
                                fetched,
                            ],
                            cancel,
                            false,
                        )?;
                        return Ok(json!({"ok":1}));
                    } else {
                        let refspec = format!("HEAD:refs/heads/{branch}");
                        git(
                            &dir,
                            &[
                                "push",
                                "--no-force",
                                "--no-follow-tags",
                                "--recurse-submodules=no",
                                "--",
                                selected,
                                &refspec,
                            ],
                            cancel,
                            true,
                        )?;
                        return Ok(json!({"ok":1}));
                    }
                }
            }
            _ => return Err("Operación Git no disponible".into()),
        };
        git(&dir, &args, cancel, remote)?;
        Ok(json!({"ok":1}))
    })();
    invalidate(core, &dir);
    core.git.busy.lock().unwrap().remove(&dir);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    fn command(dir: &Path, args: &[&str]) -> std::process::Output {
        Command::new("git")
            .current_dir(dir)
            .args(args)
            .env("LC_ALL", "C")
            .output()
            .unwrap()
    }
    fn setup() -> (tempfile::TempDir, ExplorerCore, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("repo");
        fs::create_dir(&dir).unwrap();
        let core = ExplorerCore::with_dirs(
            tmp.path().join("home"),
            tmp.path().join("cfg"),
            tmp.path().join("cache"),
        )
        .unwrap();
        operate(
            &core,
            &dir,
            &json!({"action":"init","confirmed":true}),
            &AtomicBool::new(false),
        )
        .unwrap();
        for (k, v) in [
            ("user.name", "Tanatl QA"),
            ("user.email", "qa@example.invalid"),
            ("commit.gpgsign", "false"),
            ("core.hooksPath", "/dev/null"),
        ] {
            assert!(command(&dir, &["config", "--local", k, v]).status.success());
        }
        (tmp, core, dir)
    }
    fn op(core: &ExplorerCore, dir: &Path, action: &str, extras: Value) -> Result<Value, String> {
        let state = panel(core, dir, true)?;
        let mut args = json!({"action":action,"confirmed":true,"root":dir,"oid":state["oid"],"branch":state["branch"],"review":state["review"]});
        for (k, v) in extras.as_object().unwrap() {
            args[k] = v.clone();
        }
        operate(core, dir, &args, &AtomicBool::new(false))
    }
    #[test]
    fn staged_index_working_tree_commits_stash_and_offline_remote() {
        let (_tmp, core, dir) = setup();
        let file = "informe [1].txt";
        fs::write(dir.join(file), "uno\n").unwrap();
        op(
            &core,
            &dir,
            "stage",
            json!({"file":file,"kind":"new","xy":""}),
        )
        .unwrap();
        op(
            &core,
            &dir,
            "unstage",
            json!({"file":file,"kind":"tracked","xy":"A."}),
        )
        .unwrap();
        op(
            &core,
            &dir,
            "stage",
            json!({"file":file,"kind":"new","xy":""}),
        )
        .unwrap();
        op(&core, &dir, "commit", json!({"message":"Primer informe"})).unwrap();
        let view = panel(&core, &dir, true).unwrap();
        assert_eq!(view["dirty"], false);
        assert_eq!(view["commits"][0][1], "Tanatl QA");
        assert_eq!(
            detail(&core, &dir, &json!({"view":"commit","oid":view["oid"]})).unwrap()["files"],
            json!([file])
        );
        op(&core, &dir, "branch", json!({"value":"revision"})).unwrap();
        fs::write(dir.join(file), "dos\n").unwrap();
        assert!(op(&core, &dir, "switch", json!({"value":"revision"})).is_err());
        assert!(
            detail(&core, &dir, &json!({"view":"visual","file":file})).unwrap()["rows"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["kind"] == "changed")
        );
        op(
            &core,
            &dir,
            "stash",
            json!({"message":"Cambios conservados"}),
        )
        .unwrap();
        let view = panel(&core, &dir, true).unwrap();
        let stash = &view["stashes"][0][1];
        assert!(oid(stash.as_str().unwrap()));
        op(&core, &dir, "switch", json!({"value":"revision"})).unwrap();
        op(&core, &dir, "apply", json!({"value":stash})).unwrap();
        assert_eq!(fs::read_to_string(dir.join(file)).unwrap(), "dos\n");
        assert!(op(&core, &dir, "apply", json!({"value":stash})).is_err());
        assert!(command(
            &dir,
            &["remote", "add", "offline", "ssh://localhost:1/unavailable"]
        )
        .status
        .success());
        assert!(op(&core, &dir, "fetch", json!({"remote":"offline"})).is_err());
        assert_eq!(fs::read_to_string(dir.join(file)).unwrap(), "dos\n");
    }
    #[test]
    fn merge_conflict_and_old_index_are_detected_before_writes() {
        let (_tmp, core, dir) = setup();
        fs::write(dir.join("x"), "base").unwrap();
        assert!(command(&dir, &["add", "x"]).status.success());
        assert!(command(&dir, &["commit", "-m", "base"]).status.success());
        let main = panel(&core, &dir, true).unwrap()["branch"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(command(&dir, &["switch", "-c", "other"]).status.success());
        fs::write(dir.join("x"), "other").unwrap();
        assert!(command(&dir, &["commit", "-am", "other"]).status.success());
        assert!(command(&dir, &["switch", &main]).status.success());
        fs::write(dir.join("x"), "main").unwrap();
        assert!(command(&dir, &["add", "x"]).status.success());
        let previous = panel(&core, &dir, true).unwrap();
        fs::write(dir.join("x"), "main2").unwrap();
        assert!(command(&dir, &["add", "x"]).status.success());
        assert!(operate(&core,&dir,&json!({"action":"commit","confirmed":true,"root":dir,"branch":main,"oid":previous["oid"],"review":previous["review"],"message":"stale"}),&AtomicBool::new(false)).is_err());
        assert!(command(&dir, &["commit", "-m", "main"]).status.success());
        assert!(!command(&dir, &["merge", "other"]).status.success());
        let v = panel(&core, &dir, true).unwrap();
        assert_eq!(v["conflicts"], true);
        assert_eq!(v["rows"][0]["kind"], "conflict");
        assert!(op(&core, &dir, "commit", json!({"message":"unresolved"})).is_err());
    }
}
