//! Versioned rule drafts and a read-only simulation of the selected directories.
use crate::{
    search, storage,
    transfers::journal::{self, Identity, Ledger, Selection},
    transfers::layout::{self, Folder},
    ExplorerCore,
};
mod execution;
mod triggers;
pub(crate) mod writers;
use chrono::{DateTime, Datelike, Local};
pub(crate) use execution::Run;
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File},
    io::Read,
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant, SystemTime},
};
pub use triggers::{subscriptions, trigger, Subscription, TriggerMode};

const LIMIT_SCAN: usize = 20_000;
const MAX_RULES: usize = 100;
const STORE: &str = "automation-rules";

pub(crate) struct Preview {
    stamp: [u8; 32],
    token: String,
    revisions: Vec<(u64, u64)>,
    roots: BTreeMap<PathBuf, Identity>,
    created: Instant,
    plan: Option<Ledger>,
    summary: Value,
}
fn stamp(rule: &Rule) -> Result<[u8; 32], String> {
    use sha2::Digest;
    Ok(sha2::Sha256::digest(serde_json::to_vec(rule).map_err(|e| e.to_string())?).into())
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
enum Operation {
    Inspect,
    Copy,
    Move,
    ByExtension,
    ByMonth,
    ByAlbum,
    WebImage,
    CopyRemote,
    Rename,
    Tag,
    CreateFolder,
    Compress,
    Trash,
    Custom,
}

impl Operation {
    fn organizes(self) -> bool {
        matches!(self, Self::ByExtension | Self::ByMonth | Self::ByAlbum)
    }
    fn moves(self) -> bool {
        self == Self::Move || self.organizes()
    }
    fn edits(self) -> bool {
        matches!(self, Self::Rename | Self::Tag | Self::CreateFolder)
    }
    fn needs_destination(self) -> bool {
        !matches!(
            self,
            Self::Inspect | Self::Tag | Self::Trash | Self::Custom | Self::Rename
        )
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "action", content = "value", rename_all = "camelCase")]
pub(crate) enum Edit {
    Rename(String),
    Tag(String),
    CreateFolder(String),
}

pub(crate) const TAG_ATTRIBUTE: &str = "user.tanatl.tag";

fn valid_leaf(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !matches!(name, "." | "..")
        && !name.contains('/')
        && !name.chars().any(char::is_control)
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
enum Kind {
    File,
    Folder,
}

#[derive(Serialize, Deserialize)]
#[serde(
    tag = "type",
    content = "value",
    rename_all = "camelCase",
    deny_unknown_fields
)]
enum Condition {
    Name(String),
    Extension(String),
    Pattern(String),
    Mime(String),
    MinBytes(u64),
    MaxBytes(u64),
    OlderDays(u32),
    ModifiedSince(i64),
    InFolder(PathBuf),
    Tag(String),
    Duplicate(bool),
    MinWidth(u32),
    MinHeight(u32),
    Artist(String),
    Album(String),
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Rule {
    version: u8,
    name: String,
    description: String,
    pub sources: Vec<PathBuf>,
    destination: Option<PathBuf>,
    kind: Kind,
    any: bool,
    conditions: Vec<Condition>,
    excluded: Vec<PathBuf>,
    action: Operation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    argument: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    allow_trash: bool,
    limit: usize,
    priority: u8,
}

fn protected(path: &Path, core: &ExplorerCore) -> bool {
    path == core.home_dir
        || path.parent().is_none_or(|p| p == Path::new("/"))
        || [
            "/etc",
            "/dev",
            "/proc",
            "/sys",
            "/boot",
            "/root",
            "/usr",
            "/var/lib",
            "/run/systemd",
        ]
        .iter()
        .any(|p| path.starts_with(p))
        || path.starts_with(&core.config_dir)
        || path.starts_with(&core.cache_dir)
        || path
            .components()
            .filter_map(|c| c.as_os_str().to_str())
            .any(|s| {
                matches!(
                    s,
                    ".ssh" | ".gnupg" | ".config" | ".git" | ".aws" | ".kube" | ".snapshots"
                )
            })
}

fn open_folder(path: &Path, core: &ExplorerCore) -> Result<File, String> {
    if !path.is_absolute()
        || path.components().any(|c| matches!(c, Component::ParentDir))
        || protected(path, core)
    {
        return Err(format!(
            "Carpeta protegida o ruta no válida · {}",
            path.display()
        ));
    }
    let root = search::open_directory(Path::new("/")).map_err(|e| e.to_string())?;
    search::open_subdirectory(&root, path.strip_prefix("/").map_err(|e| e.to_string())?).map_err(
        |e| {
            format!(
                "No se pudo abrir la carpeta sin seguir enlaces · {} · {e}",
                path.display()
            )
        },
    )
}

impl Rule {
    fn execution_root(&self) -> Option<&Path> {
        self.destination.as_deref().or_else(|| {
            matches!(self.action, Operation::Rename | Operation::Tag)
                .then(|| self.sources.first().map(PathBuf::as_path))
                .flatten()
        })
    }

    fn edit(&self, source: &Path) -> Result<Option<Edit>, String> {
        let name = source
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or("Falta el nombre")?;
        Ok(Some(match self.action {
            Operation::Rename => {
                let prefix = self.argument.as_deref().ok_or("Falta el prefijo")?;
                let name = format!("{prefix}{name}");
                if !valid_leaf(&name) {
                    return Err("Nombre de destino no válido".into());
                }
                Edit::Rename(name)
            }
            Operation::Tag => Edit::Tag(self.argument.clone().ok_or("Falta la etiqueta")?),
            Operation::CreateFolder => {
                let stem = source
                    .file_stem()
                    .and_then(|name| name.to_str())
                    .filter(|name| valid_leaf(name))
                    .ok_or("Nombre de carpeta no válido")?;
                Edit::CreateFolder(stem.to_owned())
            }
            _ => return Ok(None),
        }))
    }
    fn validate(&self) -> Result<Vec<Option<Regex>>, String> {
        if self.version != 1
            || self.name.trim().is_empty()
            || self.name.len() > 128
            || self.description.len() > 1024
            || self.sources.is_empty()
            || self.sources.len() > 8
            || self.conditions.len() > 12
            || self.excluded.len() > 32
            || !(1..=500).contains(&self.limit)
            || self.priority > 9
            || (self.action.needs_destination() != self.destination.is_some())
        {
            return Err(
                "Revisa el nombre, las carpetas, las condiciones y el límite de la regla".into(),
            );
        }
        match (self.action, self.argument.as_deref()) {
            (Operation::Rename, Some(prefix))
                if !prefix.is_empty()
                    && prefix.len() <= 100
                    && !prefix.starts_with('.')
                    && !prefix.contains(['/', '\\'])
                    && !prefix.chars().any(char::is_control) => {}
            (Operation::Tag | Operation::Custom, Some(label))
                if !label.trim().is_empty()
                    && label.trim() == label
                    && label.len() <= 256
                    && !label.chars().any(char::is_control) => {}
            (Operation::Tag | Operation::Custom | Operation::Rename, _) => {
                return Err("Revisa el parámetro de la acción".into())
            }
            (_, Some(_)) => return Err("Esta acción no admite parámetros".into()),
            _ => {}
        }
        if self.allow_trash != (self.action == Operation::Trash) {
            return Err("La regla de papelera requiere autorización explícita".into());
        }
        let mut unique = HashSet::new();
        if !self
            .sources
            .iter()
            .all(|p| p.is_absolute() && unique.insert(p))
            || self.excluded.iter().any(|p| !p.is_absolute())
        {
            return Err("Las carpetas deben ser absolutas y los orígenes distintos".into());
        }
        self.conditions
            .iter()
            .map(|condition| match condition {
                Condition::Pattern(s) if s.len() <= 256 => RegexBuilder::new(s)
                    .size_limit(128 << 10)
                    .dfa_size_limit(256 << 10)
                    .build()
                    .map(Some)
                    .map_err(|e| format!("Expresión regular inválida · {e}")),
                Condition::Pattern(_) => Err("Expresión regular demasiado larga".into()),
                Condition::Name(s)
                | Condition::Extension(s)
                | Condition::Mime(s)
                | Condition::Tag(s)
                | Condition::Artist(s)
                | Condition::Album(s)
                    if s.is_empty() || s.len() > 256 =>
                {
                    Err("Condición vacía o demasiado larga".into())
                }
                _ => Ok(None),
            })
            .collect()
    }
}

#[derive(Default)]
struct Extra {
    duplicate: bool,
    dimensions: Option<(u32, u32)>,
    audio: Option<(String, String)>,
}

fn image_size(path: &Path) -> Option<(u32, u32)> {
    let input = crate::analysis::regular_file(path).ok()?;
    let mut header = Vec::new();
    input.take(512 << 10).read_to_end(&mut header).ok()?;
    image::ImageReader::new(std::io::Cursor::new(header))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()
}

impl Condition {
    fn matches(
        &self,
        path: &Path,
        anchored: &Path,
        meta: &fs::Metadata,
        pattern: Option<&Regex>,
        now: i64,
        extra: &Extra,
    ) -> bool {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        match self {
            Self::Duplicate(want) => extra.duplicate == *want,
            Self::MinWidth(width) => extra.dimensions.is_some_and(|(w, _)| w >= *width),
            Self::MinHeight(height) => extra.dimensions.is_some_and(|(_, h)| h >= *height),
            Self::Artist(s) => extra
                .audio
                .as_ref()
                .is_some_and(|(artist, _)| artist.eq_ignore_ascii_case(s)),
            Self::Album(s) => extra
                .audio
                .as_ref()
                .is_some_and(|(_, album)| album.eq_ignore_ascii_case(s)),
            Self::Name(s) => name.to_lowercase().contains(&s.to_lowercase()),
            Self::Extension(s) => s.split(',').any(|ext| {
                path.extension()
                    .is_some_and(|v| v.eq_ignore_ascii_case(ext.trim().trim_start_matches('.')))
            }),
            Self::Pattern(_) => pattern.is_some_and(|r| r.is_match(&name)),
            Self::Mime(mime) => {
                let (ty, uncertain) = gio::content_type_guess(Some(path), &[]);
                !uncertain
                    && gio::content_type_get_mime_type(&ty)
                        .is_some_and(|m| m.eq_ignore_ascii_case(mime))
            }
            Self::MinBytes(n) => meta.is_file() && meta.len() >= *n,
            Self::MaxBytes(n) => meta.is_file() && meta.len() <= *n,
            Self::OlderDays(days) => now.saturating_sub(meta.mtime()) >= i64::from(*days) * 86400,
            Self::ModifiedSince(t) => meta.mtime() >= *t,
            Self::InFolder(dir) => path.starts_with(dir),
            Self::Tag(tag) => {
                let mut buf = [0; 256];
                rustix::fs::lgetxattr(anchored, "user.tanatl.tag", &mut buf[..])
                    .is_ok_and(|n| buf[..n] == *tag.as_bytes())
            }
        }
    }
}

pub(crate) fn call(
    core: &ExplorerCore,
    method: &str,
    args: &[Value],
) -> Option<Result<Value, String>> {
    if !matches!(
        method,
        "automationList"
            | "automationSave"
            | "automationRemove"
            | "automationRun"
            | "automationMode"
    ) {
        return None;
    }
    Some((|| {
        let _lock = core.tool_preferences.lock().unwrap();
        let mut book = storage::load(
            &core.config_dir,
            STORE,
            json!({"version":1,"next":1,"rules":[]}),
        )?;
        if book["version"] != 1 {
            return Err("Versión del archivo de reglas no admitida".into());
        }
        if method == "automationList" {
            let runs = execution::history(&core.config_dir)?;
            for row in book["rules"].as_array_mut().ok_or("Catálogo dañado")? {
                if let Some(last) = runs
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|r| r["ruleId"] == row["id"])
                {
                    row["lastRun"] = last["time"].clone();
                }
            }
            return Ok(json!({"ok":1,"rules":book["rules"],"runs":runs}));
        }
        if !core.transfers.available() {
            return Err("Otra instancia administra las reglas y las transferencias".into());
        }
        let edit_id = args.get(1).and_then(Value::as_u64);
        let revision = args.get(2).and_then(Value::as_u64);
        let current = if let Some(id) = edit_id {
            let rows = book["rules"]
                .as_array()
                .ok_or("Catálogo de reglas dañado")?;
            let i = rows
                .iter()
                .position(|r| r["id"].as_u64() == Some(id))
                .ok_or("La regla ya no existe")?;
            if revision.is_none() || rows[i]["revision"].as_u64() != revision {
                return Err("La regla cambió en otra ventana. Vuelve a abrirla.".into());
            }
            Some(i)
        } else {
            None
        };
        if method == "automationMode" {
            let index = current.ok_or("Selecciona una regla guardada")?;
            return triggers::configure(
                core,
                &mut book,
                index,
                args.first().ok_or("Falta la autorización")?,
            );
        }
        if method == "automationRun" {
            let entry = &book["rules"][current.ok_or("Selecciona una regla guardada")?];
            return execution::start(
                core,
                entry,
                args.first()
                    .and_then(Value::as_str)
                    .ok_or("Simula la regla antes de ejecutarla")?,
                args.get(3) == Some(&Value::Bool(true)),
                false,
            );
        }
        if method == "automationRemove" {
            let index = current.ok_or("Selecciona una regla guardada")?;
            book["rules"]
                .as_array_mut()
                .ok_or("Catálogo inválido")?
                .remove(index);
            return storage::save(&core.config_dir, STORE, &book);
        }
        let rule: Rule = serde_json::from_value(args.first().ok_or("Falta la regla")?.clone())
            .map_err(|e| e.to_string())?;
        rule.validate()?;
        for path in rule.sources.iter().chain(rule.destination.iter()) {
            open_folder(path, core)?;
        }
        // Simulating is read-only. Saving the draft explicitly can persist the
        // bounded summaries generated by the backend for these exact settings.
        let stamp = stamp(&rule)?;
        let summaries: Vec<_> = core
            .automation_previews
            .lock()
            .unwrap()
            .iter()
            .filter(|p| p.stamp == stamp)
            .rev()
            .take(8)
            .map(|p| p.summary.clone())
            .collect();
        let id = book["next"].as_u64().ok_or("Índice de reglas inválido")?;
        let rows = book["rules"]
            .as_array_mut()
            .ok_or("Catálogo de reglas dañado")?;
        if let Some(i) = current {
            let revision = revision
                .and_then(|r| r.checked_add(1))
                .ok_or("Revisión agotada")?;
            let same_rule = rows[i]["rule"] == json!(rule);
            let mut history = summaries.clone();
            if same_rule {
                for previous in rows[i]["history"].as_array().into_iter().flatten() {
                    if history.len() < 8 && !history.contains(previous) {
                        history.push(previous.clone());
                    }
                }
            }
            rows[i]["history"] = json!(history);
            rows[i]["rule"] = json!(rule);
            rows[i]["enabled"] = json!(false);
            rows[i]["mode"] = json!("manual");
            rows[i].as_object_mut().unwrap().remove("grant");
            rows[i]["revision"] = json!(revision);
            storage::save(&core.config_dir, STORE, &book)?;
            return Ok(json!({"ok":1,"id":edit_id,"revision":revision}));
        }
        if rows.len() >= MAX_RULES {
            return Err("Se alcanzó el límite de reglas guardadas".into());
        }
        rows.push(json!({"id":id,"revision":1,"created":Local::now().to_rfc3339(),"enabled":false,"mode":"manual","conflict":"skip",
            "lastRun":null,"history":summaries,"rule":rule}));
        book["next"] = json!(id.checked_add(1).ok_or("Identificador agotado")?);
        storage::save(&core.config_dir, STORE, &book)?;
        Ok(json!({"ok":1,"id":id,"revision":1}))
    })())
}

fn destination_parts(
    rule: &Rule,
    source: &Path,
    metadata: &fs::Metadata,
    extra: &Extra,
) -> Result<PathBuf, String> {
    let mut relative = PathBuf::new();
    let operation = rule.action;
    match operation {
        Operation::ByAlbum => {
            let (artist, album) = extra
                .audio
                .as_ref()
                .ok_or("Artista y álbum no disponibles")?;
            for label in [artist, album] {
                if label.is_empty()
                    || label.len() > 200
                    || label.starts_with('.')
                    || label.contains(['/', '\\', '\0'])
                    || label.chars().any(char::is_control)
                {
                    return Err("Artista o álbum no utilizables como nombre".into());
                }
                relative.push(label);
            }
        }
        Operation::ByExtension => relative.push(
            source
                .extension()
                .filter(|ext| !ext.is_empty())
                .unwrap_or("Sin extensión".as_ref()),
        ),
        Operation::ByMonth => {
            let when: DateTime<Local> = metadata.modified().map_err(|e| e.to_string())?.into();
            relative.push(format!("{:04}", when.year()));
            relative.push(format!("{:02}", when.month()));
        }
        _ => {}
    }
    let name = source
        .file_name()
        .and_then(|v| v.to_str())
        .ok_or("Falta el nombre")?;
    match operation {
        Operation::Rename => relative.push(format!(
            "{}{name}",
            rule.argument.as_deref().ok_or("Falta el prefijo")?
        )),
        Operation::CreateFolder => {
            relative.push(source.file_stem().ok_or("Falta el nombre de la carpeta")?)
        }
        Operation::Compress => relative.push(format!("{name}.zip")),
        _ => relative.push(name),
    }
    if relative
        .components()
        .any(|part| part.as_os_str().len() > 255)
    {
        return Err("El nombre previsto supera los 255 bytes".into());
    }
    if operation == Operation::WebImage {
        if !metadata.is_file()
            || !matches!(
                source
                    .extension()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase()
                    .as_str(),
                "png"
                    | "jpg"
                    | "jpeg"
                    | "webp"
                    | "tif"
                    | "tiff"
                    | "avif"
                    | "heic"
                    | "heif"
                    | "gif"
                    | "bmp"
                    | "ico"
            )
        {
            return Err("Formato de imagen no compatible".into());
        }
        relative.set_extension("webp");
    }
    if !relative
        .components()
        .all(|c| matches!(c, Component::Normal(_)))
    {
        return Err("Nombre de destino no válido".into());
    }
    Ok(relative)
}

/// Missing parent folders belong to the preview only. Walk existing components by
/// descriptor and treat every verification error as a conflict.
fn check_target(destination: &File, relative: &Path) -> Result<Vec<PathBuf>, &'static str> {
    let mut dir = destination
        .try_clone()
        .map_err(|_| "No se pudo abrir el destino")?;
    let mut prefix = PathBuf::new();
    let mut missing = Vec::new();
    let mut parts = relative.components().peekable();
    while let Some(part) = parts.next() {
        let component = Path::new(part.as_os_str());
        prefix.push(component);
        if !missing.is_empty() {
            if parts.peek().is_some() {
                missing.push(prefix.clone());
            }
            continue;
        }
        let anchored = PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd())).join(component);
        match fs::symlink_metadata(anchored) {
            Ok(_) if parts.peek().is_none() => return Err("Nombre ocupado"),
            Ok(_) => {
                dir = search::open_subdirectory(&dir, component)
                    .map_err(|_| "Subcarpeta bloqueada o enlace simbólico")?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if parts.peek().is_some() {
                    missing.push(prefix.clone());
                }
            }
            Err(_) => return Err("No se pudo comprobar el destino"),
        }
    }
    Ok(missing)
}

fn duplicate_names(
    base: &Path,
    source: &Path,
    rule: &Rule,
    core: &ExplorerCore,
    cancel: &AtomicBool,
) -> Result<HashSet<PathBuf>, String> {
    let mut inventory = BTreeMap::new();
    for (i, entry) in fs::read_dir(base).map_err(|e| e.to_string())?.enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Err("Simulación cancelada".into());
        }
        if i >= LIMIT_SCAN {
            return Err(
                "Demasiadas entradas para comprobar duplicados. Elige una carpeta menor.".into(),
            );
        }
        let entry = entry.map_err(|e| e.to_string())?;
        let path = source.join(entry.file_name());
        if path.to_str().is_none()
            || protected(&path, core)
            || rule.excluded.iter().any(|p| path.starts_with(p))
        {
            continue;
        }
        if let Ok(meta) = fs::symlink_metadata(entry.path()) {
            if meta.is_file() {
                inventory.insert(PathBuf::from(entry.file_name()), meta);
            }
        }
    }
    let mut sizes = BTreeMap::new();
    for meta in inventory.values() {
        *sizes.entry(meta.len()).or_insert(0u64) += 1;
    }
    let candidates = sizes
        .into_iter()
        .filter(|(_, count)| *count > 1)
        .fold(0u64, |total, (size, count)| {
            total.saturating_add(size.saturating_mul(count))
        });
    if candidates > 512 << 20 {
        return Err("Los candidatos a duplicado superan 512 MiB. Elige una carpeta menor.".into());
    }
    let report = crate::analysis::duplicates(base, &inventory, cancel)?;
    Ok(report["groups"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|group| group["paths"].as_array().into_iter().flatten())
        .filter_map(|p| p.as_str().map(PathBuf::from))
        .collect())
}

pub fn simulate(
    core: &ExplorerCore,
    rule: &Rule,
    cancel: &AtomicBool,
    progress: impl FnMut(usize, usize),
) -> Result<Value, String> {
    simulate_limited(core, rule, cancel, progress, None)
}
fn simulate_limited(
    core: &ExplorerCore,
    rule: &Rule,
    cancel: &AtomicBool,
    mut progress: impl FnMut(usize, usize),
    background: Option<usize>,
) -> Result<Value, String> {
    let limit = rule.limit.min(background.unwrap_or(rule.limit));
    let patterns = rule.validate()?;
    if rule.action == Operation::CopyRemote
        && !rule
            .destination
            .as_ref()
            .is_some_and(|d| core.resources.describe(d)["storageType"] == "remote")
    {
        return Err("El destino seleccionado no es un montaje remoto activo".into());
    }
    if rule.action == Operation::Custom {
        let actions = storage::load(&core.config_dir, "custom-actions", json!({}))?;
        let selected = rule
            .argument
            .as_deref()
            .and_then(|key| actions.get(key))
            .and_then(Value::as_str);
        if !selected.is_some_and(|s| {
            Path::new(s).is_absolute()
                && fs::metadata(s).is_ok_and(|m| m.is_file() && m.mode() & 0o111 != 0)
        }) {
            return Err(
                "La acción personalizada debe estar registrada con un ejecutable disponible".into(),
            );
        }
    }
    let use_duplicates = rule
        .conditions
        .iter()
        .any(|c| matches!(c, Condition::Duplicate(_)));
    let use_images = rule
        .conditions
        .iter()
        .any(|c| matches!(c, Condition::MinWidth(_) | Condition::MinHeight(_)));
    let use_audio = rule.action == Operation::ByAlbum
        || rule
            .conditions
            .iter()
            .any(|c| matches!(c, Condition::Artist(_) | Condition::Album(_)));
    let started = Instant::now();
    let dest = rule
        .execution_root()
        .map(|p| open_folder(p, core))
        .transpose()?;
    let mut selection = BTreeMap::new();
    let mut candidates = BTreeMap::new();
    let mut layouts = BTreeMap::new();
    let mut edits = BTreeMap::new();
    let mut roots = BTreeMap::new();
    let mut selection_valid = rule.executable();
    let dest_identity = dest
        .as_ref()
        .and_then(|fd| Identity::fd(fd).ok())
        .filter(Identity::recoverable);
    let now = Local::now().timestamp();
    let mut rows = Vec::new();
    let mut omitted = Vec::new();
    let mut omitted_count = 0;
    let mut skip = |path: &Path, reason: &str| {
        omitted_count += 1;
        if omitted.len() < 100 {
            omitted.push(json!({"path":path,"reason":reason}));
        }
    };
    let mut planned = HashSet::new();
    let mut folders = std::collections::BTreeSet::new();
    let (mut scanned, mut bytes, mut operations, mut conflicts) = (0usize, 0u64, 0usize, 0usize);
    let mut truncated = false;
    let mut unknown_space = false;
    'sources: for source in &rule.sources {
        if cancel.load(Ordering::Relaxed) {
            return Err("Simulación cancelada".into());
        }
        if rule.excluded.iter().any(|p| source.starts_with(p)) {
            skip(source, "Carpeta excluida");
            continue;
        }
        let dir = open_folder(source, core)?;
        if let Ok(identity) = Identity::fd(&dir) {
            roots.insert(source.clone(), identity);
        }
        let target_root = if rule.action == Operation::Rename {
            Some((source.as_path(), &dir))
        } else {
            rule.destination.as_deref().zip(dest.as_ref())
        };
        let base = PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()));
        let duplicate_set = if use_duplicates {
            duplicate_names(&base, source, rule, core, cancel)?
        } else {
            HashSet::new()
        };
        for entry in fs::read_dir(&base).map_err(|e| e.to_string())? {
            if cancel.load(Ordering::Relaxed) {
                return Err("Simulación cancelada".into());
            }
            if operations >= limit
                || rows.len() >= limit
                || scanned >= LIMIT_SCAN
                || started.elapsed() > Duration::from_secs(60)
            {
                truncated = true;
                break 'sources;
            }
            scanned += 1;
            if scanned % 64 == 0 {
                progress(scanned, rows.len());
            }
            let entry = entry.map_err(|e| e.to_string())?;
            let path = source.join(entry.file_name());
            let anchored = entry.path();
            if rule.action == Operation::Rename
                && rule
                    .argument
                    .as_ref()
                    .is_some_and(|prefix| entry.file_name().to_string_lossy().starts_with(prefix))
            {
                skip(&path, "El nombre ya tiene el prefijo de esta regla");
                continue;
            }
            if path.to_str().is_none() {
                skip(source, "Nombre no representable en UTF-8");
                continue;
            }
            if protected(&path, core) || rule.excluded.iter().any(|dir| path.starts_with(dir)) {
                skip(&path, "Ruta excluida");
                continue;
            }
            let meta = match fs::symlink_metadata(&anchored) {
                Ok(m) => m,
                Err(_) => {
                    skip(&path, "Entrada ilegible");
                    continue;
                }
            };
            if meta.is_symlink() || (!meta.is_file() && !meta.is_dir()) {
                skip(&path, "Enlace o archivo especial");
                continue;
            }
            if (rule.kind == Kind::Folder) != meta.is_dir() {
                skip(&path, "Tipo de entrada diferente");
                continue;
            }
            let extra = Extra {
                duplicate: duplicate_set.contains(&anchored),
                dimensions: if meta.is_file() && use_images {
                    image_size(&anchored)
                } else {
                    None
                },
                audio: if meta.is_file() && use_audio {
                    crate::conversion::audio_tags(&anchored, cancel)
                } else {
                    None
                },
            };
            let mut conditions = rule
                .conditions
                .iter()
                .zip(&patterns)
                .map(|(c, p)| c.matches(&path, &anchored, &meta, p.as_ref(), now, &extra));
            let matched = rule.conditions.is_empty()
                || if rule.any {
                    conditions.any(|v| v)
                } else {
                    conditions.all(|v| v)
                };
            if !matched {
                skip(&path, "No coincide");
                continue;
            }
            let mut reason = None;
            let mut target = None;
            let mut selected_layout = None;
            if rule.action == Operation::Tag {
                let mut buf = [0; 256];
                match rustix::fs::lgetxattr(&anchored, TAG_ATTRIBUTE, &mut buf[..]) {
                    Ok(_) => reason = Some("La entrada ya tiene una etiqueta"),
                    Err(rustix::io::Errno::NODATA) if meta.nlink() == 1 => {}
                    Err(rustix::io::Errno::NODATA) => {
                        reason = Some("La etiqueta afectaría a otros enlaces duros")
                    }
                    Err(_) => reason = Some("No se pudo comprobar la etiqueta"),
                }
            }
            let edit = match rule.edit(&path) {
                Ok(edit) => edit,
                Err(error) => {
                    skip(&path, &error);
                    continue;
                }
            };
            if matches!(edit, Some(Edit::Tag(_))) {
                target = Some(path.clone());
            }
            if let Some((destination, fd)) = target_root {
                let relative = match destination_parts(rule, &path, &meta, &extra) {
                    Ok(relative) => relative,
                    Err(e) => {
                        skip(&path, &e);
                        continue;
                    }
                };
                let output = destination.join(&relative);
                if output == path || (meta.is_dir() && output.starts_with(&path)) {
                    reason = Some("El destino coincide con el origen o está dentro de él");
                } else if protected(&output, core) {
                    reason = Some("Destino protegido");
                } else if planned.contains(&output) || folders.contains(&output) {
                    reason = Some("Otra entrada produciría el mismo destino");
                } else {
                    match check_target(fd, &relative) {
                        Ok(missing) => {
                            if rule.action.organizes() && selection_valid && dest_identity.is_some()
                            {
                                let parent = relative.parent().expect("nombre relativo validado");
                                match layout::snapshot(fd, parent) {
                                    Ok(directories)
                                        if directories
                                            .iter()
                                            .filter_map(|(path, state)| {
                                                matches!(state, Folder::Missing).then_some(path)
                                            })
                                            .eq(missing.iter()) =>
                                    {
                                        selected_layout = Some((parent.to_path_buf(), directories));
                                    }
                                    _ => {
                                        reason =
                                            Some("Cambió la subcarpeta o pertenece a otro montaje")
                                    }
                                }
                            }
                            let new_folders: Vec<_> = missing
                                .into_iter()
                                .map(|dir| destination.join(dir))
                                .filter(|p| !folders.contains(p))
                                .collect();
                            if reason.is_none() {
                                if new_folders.iter().any(|p| planned.contains(p)) {
                                    reason = Some("Otra operación usaría la carpeta como archivo");
                                } else if operations + 1 + new_folders.len() > limit {
                                    truncated = true;
                                    break 'sources;
                                } else {
                                    operations += new_folders.len();
                                    folders.extend(new_folders);
                                    planned.insert(output.clone());
                                }
                            }
                        }
                        Err(conflict) => reason = Some(conflict),
                    }
                }
                if reason.is_none()
                    && (matches!(
                        rule.action,
                        Operation::Copy
                            | Operation::CopyRemote
                            | Operation::WebImage
                            | Operation::Compress
                    ) || rule.action.moves())
                {
                    if meta.is_dir()
                        || matches!(rule.action, Operation::WebImage | Operation::Compress)
                    {
                        unknown_space = true;
                    } else {
                        bytes = bytes.saturating_add(meta.len());
                    }
                }
                target = Some(output);
            }
            if matches!(rule.action, Operation::Custom | Operation::Trash) {
                unknown_space = true;
            }
            if background.is_some() && reason.is_some() {
                continue;
            }
            if reason.is_some() {
                conflicts += 1;
            } else {
                operations += 1;
            }
            let recent = meta
                .modified()
                .ok()
                .and_then(|t| SystemTime::now().duration_since(t).ok())
                .is_none_or(|d| d.as_secs() < 2);
            if selection_valid && reason.is_none() && !recent && dest_identity.is_some() {
                match Selection::at(&dir, &entry.file_name()) {
                    Ok(selected)
                        if selected.entry.matches_stat(&meta)
                            && selected.entry.recoverable()
                            && (selected.entry.regular_local()
                                || matches!(edit, Some(Edit::CreateFolder(_))))
                            && selected.parent.recoverable() =>
                    {
                        if let Some(layout) = selected_layout {
                            layouts.insert(path.clone(), layout);
                        }
                        if let Some(edit) = edit {
                            edits.insert(path.clone(), edit);
                        }
                        if meta.is_file() {
                            candidates.insert(path.clone(), (meta.dev(), meta.ino()));
                        }
                        selection.insert(path.clone(), selected);
                    }
                    _ => selection_valid = false,
                }
            }
            rows.push(json!({"source":path,"target":target,"conflict":reason,"recent":recent}));
        }
    }
    if cancel.load(Ordering::Relaxed) {
        return Err("Simulación cancelada".into());
    }
    let observed = writers::inspect(&candidates.values().copied().collect(), || {
        if cancel.load(Ordering::Acquire) {
            Err(std::io::Error::other("Simulación cancelada"))
        } else {
            Ok(())
        }
    })
    .map_err(|e| e.to_string())?;
    for row in &mut rows {
        if let Some(path) = row["source"].as_str().map(PathBuf::from) {
            if candidates
                .get(&path)
                .is_some_and(|key| observed.open.contains(key) || observed.truncated)
            {
                selection.remove(&path);
                row["writing"] = json!(true);
            }
        }
    }
    let summary = json!({"kind":"simulation","time":Local::now().to_rfc3339(),"scanned":scanned,
        "operations":operations,"conflicts":conflicts,"omitted":omitted_count,"truncated":truncated});
    let rule_json = json!(rule);
    let book = storage::load(&core.config_dir, STORE, Value::Null)?;
    let revisions = book["rules"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| row["rule"] == rule_json)
        .filter_map(|r| Some((r["id"].as_u64()?, r["revision"].as_u64()?)))
        .collect();
    let mut previews = core.automation_previews.lock().unwrap();
    if previews.len() >= 64 {
        previews.pop_front();
    }
    let count = selection.len();
    let plan = if selection_valid && roots.len() == rule.sources.len() {
        dest_identity
            .map(|destination| -> Result<_, String> {
                let mut plan = Ledger::selection(
                    selection,
                    destination,
                    journal::boot().map_err(|e| e.to_string())?,
                );
                for (source, edit) in edits {
                    if plan.items.contains_key(&source) {
                        if let Edit::CreateFolder(name) = &edit {
                            plan.folders.insert(PathBuf::from(name), Folder::Missing);
                        }
                        plan.edits.insert(source, edit);
                    }
                }
                for (source, (parent, folders)) in layouts {
                    if let Some(item) = plan.items.get_mut(&source) {
                        item.subdirectory = Some(parent);
                        for (path, state) in folders {
                            let recorded = plan.folders.entry(path).or_insert_with(|| state.clone());
                            if *recorded != state {
                                return Err("Las subcarpetas cambiaron durante la simulación; vuelve a simular".into());
                            }
                        }
                    }
                }
                Ok(plan)
            })
            .transpose()?
    } else {
        None
    };
    let token = if plan.is_some() {
        fs::read_to_string("/proc/sys/kernel/random/uuid")
            .map_err(|e| e.to_string())?
            .trim()
            .to_owned()
    } else {
        String::new()
    };
    previews.push_back(Preview {
        roots,
        revisions,
        token: token.clone(),
        created: Instant::now(),
        plan,
        stamp: stamp(rule)?,
        summary,
    });
    drop(previews);
    progress(scanned, rows.len());
    Ok(
        json!({"ok":1,"runToken":token,"executableCount":if token.is_empty(){0}else{count},"rows":rows,"folders":folders,"operations":operations,"conflicts":conflicts,"bytes":bytes,"unknownSpace":unknown_space,
        "scanned":scanned,"omitted":omitted,"omittedCount":omitted_count,"truncated":truncated}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    fn fixture() -> (tempfile::TempDir, ExplorerCore, Value) {
        let root = tempfile::tempdir().unwrap();
        let core = ExplorerCore::with_dirs(
            root.path().join("home"),
            root.path().join("config"),
            root.path().join("cache"),
        )
        .unwrap();
        let src = root.path().join("selección");
        let dest = root.path().join("destino");
        fs::create_dir(&src).unwrap();
        fs::create_dir(&dest).unwrap();
        let spec = json!({"version":1,"name":"Colección","description":"","sources":[src],"destination":dest,
                "kind":"file","any":false,"conditions":[{"type":"extension","value":"pdf"}],"action":"copy",
                "excluded":[],"priority":5,"limit":100});
        (root, core, spec)
    }
    #[test]
    fn previews_names_tags_trash_and_registered_actions_without_mutation() {
        let (_tmp, core, mut spec) = fixture();
        let source = PathBuf::from(spec["sources"][0].as_str().unwrap());
        let pdf = source.join("uno.pdf");
        fs::write(&pdf, b"ejemplo").unwrap();
        let destination = spec["destination"].clone();
        let preview = |value: &Value| {
            simulate(
                &core,
                &serde_json::from_value(value.clone()).unwrap(),
                &AtomicBool::new(false),
                |_, _| {},
            )
        };
        for (action, output) in [("compress", "uno.pdf.zip"), ("createFolder", "uno")] {
            spec["action"] = json!(action);
            let result = preview(&spec).unwrap();
            let target = Path::new(destination.as_str().unwrap()).join(output);
            assert_eq!(result["rows"][0]["target"], json!(target));
            assert!(!target.exists());
        }
        spec["action"] = json!("rename");
        spec["destination"] = Value::Null;
        spec["argument"] = json!("lista-");
        assert_eq!(
            preview(&spec).unwrap()["rows"][0]["target"],
            json!(source.join("lista-uno.pdf"))
        );
        spec["argument"] = json!("../");
        assert!(preview(&spec).is_err());
        spec["action"] = json!("tag");
        spec["argument"] = json!("Informe");
        assert_eq!(preview(&spec).unwrap()["operations"], 1);
        rustix::fs::lsetxattr(
            &pdf,
            "user.tanatl.tag",
            b"Anterior",
            rustix::fs::XattrFlags::empty(),
        )
        .unwrap();
        assert_eq!(preview(&spec).unwrap()["conflicts"], 1);
        spec["action"] = json!("custom");
        spec["argument"] = json!("prueba");
        assert!(preview(&spec).is_err());
        storage::save(
            &core.config_dir,
            "custom-actions",
            &json!({"prueba":"/usr/bin/false"}),
        )
        .unwrap();
        assert_eq!(preview(&spec).unwrap()["operations"], 1);
        spec["action"] = json!("trash");
        spec.as_object_mut().unwrap().remove("argument");
        assert!(preview(&spec).is_err());
        spec["allowTrash"] = json!(true);
        assert_eq!(preview(&spec).unwrap()["operations"], 1);
        assert_eq!(fs::read(&pdf).unwrap(), b"ejemplo");
        assert_eq!(fs::read_dir(source).unwrap().count(), 1);
    }
    #[test]
    fn repeated_preview_is_read_only_and_counts_conflicts() {
        let (_root, core, spec) = fixture();
        let src = Path::new(spec["sources"][0].as_str().unwrap());
        let dest = Path::new(spec["destination"].as_str().unwrap());
        fs::write(src.join("informe.pdf"), b"nuevo").unwrap();
        fs::write(src.join("libre.PDF"), b"1234").unwrap();
        fs::write(src.join("otro.txt"), b"skip").unwrap();
        fs::write(dest.join("informe.pdf"), b"existente").unwrap();
        symlink(dest.join("informe.pdf"), src.join("enlace.pdf")).unwrap();
        let rule = serde_json::from_value(spec.clone()).unwrap();
        for _ in 0..2 {
            let result = simulate(&core, &rule, &AtomicBool::new(false), |_, _| {}).unwrap();
            assert_eq!(result["operations"], 1);
            assert_eq!(result["bytes"], 4);
            assert_eq!(result["conflicts"], 1);
            assert_eq!(result["omittedCount"], 2);
            assert_eq!(fs::read(dest.join("informe.pdf")).unwrap(), b"existente");
            assert_eq!(fs::read_dir(dest).unwrap().count(), 1);
            assert_eq!(fs::read_dir(src).unwrap().count(), 4);
            assert!(!core.config_dir.join("automation-rules.json").exists());
        }
        assert!(simulate(&core, &rule, &AtomicBool::new(true), |_, _| {}).is_err());
    }
    #[test]
    fn symlink_roots_and_nested_destination_links_fail_closed() {
        let (root, core, mut spec) = fixture();
        let src = PathBuf::from(spec["sources"][0].as_str().unwrap());
        let dest = PathBuf::from(spec["destination"].as_str().unwrap());
        fs::write(src.join("uno.pdf"), b"data").unwrap();
        symlink(root.path(), dest.join("pdf")).unwrap();
        spec["action"] = json!("byExtension");
        let result = simulate(
            &core,
            &serde_json::from_value(spec.clone()).unwrap(),
            &AtomicBool::new(false),
            |_, _| {},
        )
        .unwrap();
        assert_eq!(result["conflicts"], 1);
        symlink(&src, root.path().join("alias")).unwrap();
        spec["sources"] = json!([root.path().join("alias")]);
        assert!(simulate(
            &core,
            &serde_json::from_value(spec).unwrap(),
            &AtomicBool::new(false),
            |_, _| {}
        )
        .is_err());
        assert!(!root.path().join("uno.pdf").exists());
    }
    #[test]
    fn metadata_duplicates_and_remote_offline_are_checked_in_the_preview() {
        let (_root, core, mut spec) = fixture();
        let source = PathBuf::from(spec["sources"][0].as_str().unwrap());
        let dest = PathBuf::from(spec["destination"].as_str().unwrap());
        let first = source.join("uno.png");
        image::RgbaImage::new(32, 16).save(&first).unwrap();
        fs::copy(first, source.join("dos.png")).unwrap();
        spec["conditions"] = json!([{"type":"duplicate","value":true},{"type":"minWidth","value":32},{"type":"minHeight","value":16}]);
        spec["action"] = json!("byExtension");
        let preview = |v: Value| {
            simulate(
                &core,
                &serde_json::from_value(v).unwrap(),
                &AtomicBool::new(false),
                |_, _| {},
            )
        };
        let result = preview(spec.clone()).unwrap();
        assert_eq!(result["operations"], 3);
        assert_eq!(result["folders"], json!([dest.join("png")]));
        assert!(!dest.join("png").exists());
        spec["action"] = json!("copyRemote");
        assert!(preview(spec.clone()).unwrap_err().contains("remoto"));
        spec["action"] = json!("webImage");
        spec["conditions"] = json!([{"type":"name","value":"uno"}]);
        let result = preview(spec.clone()).unwrap();
        assert_eq!(result["rows"][0]["target"], json!(dest.join("uno.webp")));
        assert_eq!(result["unknownSpace"], true);
        let saved = core.call("automationSave", json!([spec])).unwrap();
        let row = &core.call("automationList", json!([])).unwrap()["rules"][0];
        assert_eq!(row["history"][0]["kind"], "simulation");
        spec["limit"] = json!(1);
        core.call("automationSave", json!([spec, saved["id"], 1]))
            .unwrap();
        assert_eq!(
            core.call("automationList", json!([])).unwrap()["rules"][0]["history"],
            json!([])
        );
    }

    #[test]
    fn music_tags_are_data_and_cannot_escape_the_destination() {
        let (_root, core, mut spec) = fixture();
        let Some(ffmpeg) = gio::glib::find_program_in_path("ffmpeg") else {
            return;
        };
        if gio::glib::find_program_in_path("ffprobe").is_none() {
            return;
        }
        let src = PathBuf::from(spec["sources"][0].as_str().unwrap());
        let destination = PathBuf::from(spec["destination"].as_str().unwrap());
        for (name, artist) in [("uno", "Artista"), ("dos", "../escape")] {
            assert!(std::process::Command::new(&ffmpeg)
                .args([
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "sine=d=0.1",
                    "-metadata",
                    &format!("artist={artist}"),
                    "-metadata",
                    "album=Álbum",
                    "-c:a",
                    "flac"
                ])
                .arg(src.join(format!("{name}.flac")))
                .status()
                .unwrap()
                .success());
        }
        spec["action"] = json!("byAlbum");
        spec["conditions"] = json!([{"type":"album","value":"Álbum"}]);
        let report = simulate(
            &core,
            &serde_json::from_value(spec.clone()).unwrap(),
            &AtomicBool::new(false),
            |_, _| {},
        )
        .unwrap();
        assert_eq!(report["operations"], 3);
        assert_eq!(
            report["rows"][0]["target"],
            json!(destination.join("Artista/Álbum/uno.flac"))
        );
        assert_eq!(report["omittedCount"], 1);
        assert_eq!(fs::read_dir(&destination).unwrap().count(), 0);
        for name in ["uno.flac", "dos.flac"] {
            File::options()
                .write(true)
                .open(src.join(name))
                .unwrap()
                .set_modified(SystemTime::now() - Duration::from_secs(10))
                .unwrap();
        }
        let saved = core.call("automationSave", json!([spec.clone()])).unwrap();
        let preview = snapshot(&core, &spec);
        assert_eq!(preview["executableCount"], 1);
        let result = core
            .call(
                "automationRun",
                json!([preview["runToken"], saved["id"], 1, true]),
            )
            .unwrap();
        wait_run(&core, &result["id"], "completed");
        assert!(destination.join("Artista/Álbum/uno.flac").is_file());
        assert!(src.join("dos.flac").is_file() && !src.join("uno.flac").exists());
    }

    fn stable(path: &Path, bytes: &[u8]) {
        fs::write(path, bytes).unwrap();
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(10))
            .unwrap();
    }
    fn snapshot(core: &ExplorerCore, spec: &Value) -> Value {
        simulate(
            core,
            &serde_json::from_value(spec.clone()).unwrap(),
            &AtomicBool::new(false),
            |_, _| {},
        )
        .unwrap()
    }
    fn wait_run(core: &ExplorerCore, id: &Value, state: &str) -> Value {
        let start = Instant::now();
        loop {
            let list = core.call("transferList", json!([])).unwrap();
            if let Some(job) = list["jobs"]
                .as_array()
                .unwrap()
                .iter()
                .find(|j| j["id"] == *id && j["state"] == state)
            {
                return job.clone();
            }
            assert!(start.elapsed() < Duration::from_secs(5), "{list}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    #[test]
    fn manual_run_is_bound_to_one_saved_review_and_uses_skip_conflicts() {
        let (_root, core, spec) = fixture();
        let input = Path::new(spec["sources"][0].as_str().unwrap());
        let out = Path::new(spec["destination"].as_str().unwrap());
        stable(&input.join("uno.pdf"), b"first");
        stable(&input.join("dos.pdf"), b"second");
        let fresh = input.join("recent.pdf");
        fs::write(&fresh, b"open").unwrap();
        let before = snapshot(&core, &spec);
        let saved = core.call("automationSave", json!([spec])).unwrap();
        let id = &saved["id"];
        assert!(core
            .call("automationRun", json!([before["runToken"], id, 1, false]))
            .is_err());
        let preview = snapshot(&core, &spec);
        assert_eq!(preview["executableCount"], 2);
        fs::write(out.join("dos.pdf"), b"occupied").unwrap();
        let options = json!([preview["runToken"], id, 1, false]);
        let run = core.call("automationRun", options.clone()).unwrap();
        assert!(core.call("automationRun", options).is_err());
        wait_run(&core, &run["id"], "completed");
        assert_eq!(fs::read(out.join("uno.pdf")).unwrap(), b"first");
        assert_eq!(fs::read(out.join("dos.pdf")).unwrap(), b"occupied");
        assert!(fresh.exists() && !out.join("recent.pdf").exists());
        let history = &core.call("automationList", json!([])).unwrap()["runs"][0];
        assert_eq!(history["state"], "completed");
        assert_eq!(history["skipped"], 1);
        assert_eq!(history["entries"].as_array().unwrap().len(), 2);
    }
    #[test]
    fn organization_uses_the_simulated_month_and_does_not_adopt_replaced_parents() {
        for replace in [None, Some(false), Some(true)] {
            let (_root, core, mut spec) = fixture();
            spec["action"] = json!("byMonth");
            let input = Path::new(spec["sources"][0].as_str().unwrap()).join("uno.pdf");
            let destination = Path::new(spec["destination"].as_str().unwrap());
            stable(&input, b"first");
            let modified: DateTime<Local> =
                fs::metadata(&input).unwrap().modified().unwrap().into();
            let year = destination.join(format!("{:04}", modified.year()));
            let month = year.join(format!("{:02}", modified.month()));
            if replace == Some(false) {
                fs::create_dir(&year).unwrap();
            }
            let saved = core.call("automationSave", json!([spec.clone()])).unwrap();
            let preview = snapshot(&core, &spec);
            assert_eq!(preview["executableCount"], 1);
            assert_eq!(preview["rows"][0]["target"], json!(month.join("uno.pdf")));
            assert_eq!(preview["bytes"], 5);
            assert!(!month.exists());
            let id = &saved["id"];
            let token = &preview["runToken"];
            assert!(core
                .call(
                    "automationMode",
                    json!([{"mode":"change","confirmed":true,"token":token},id,1])
                )
                .is_err());
            assert!(core
                .call("automationRun", json!([token, id, 1, false]))
                .is_err());
            if replace == Some(false) {
                fs::rename(&year, destination.join("old-year")).unwrap();
                fs::create_dir(&year).unwrap();
            } else if replace == Some(true) {
                symlink(input.parent().unwrap(), &year).unwrap();
            }
            let run = core
                .call("automationRun", json!([token, id, 1, true]))
                .unwrap();
            wait_run(
                &core,
                &run["id"],
                if replace.is_none() {
                    "completed"
                } else {
                    "review"
                },
            );
            if replace.is_none() {
                assert_eq!(fs::read(month.join("uno.pdf")).unwrap(), b"first");
                assert!(!input.exists());
            } else {
                assert_eq!(fs::read(input).unwrap(), b"first");
                assert!(!month.exists());
            }
        }
    }
    #[test]
    fn rename_preserves_metadata_and_leaves_chains_and_collisions_untouched() {
        use std::os::unix::fs::PermissionsExt;
        let (_root, core, mut spec) = fixture();
        let input = PathBuf::from(spec["sources"][0].as_str().unwrap());
        spec["action"] = json!("rename");
        spec["argument"] = json!("arch-");
        spec["destination"] = Value::Null;
        let renamed = input.join("nuevo.pdf");
        stable(&renamed, b"contents");
        fs::set_permissions(&renamed, fs::Permissions::from_mode(0o640)).unwrap();
        let attrs = rustix::fs::lsetxattr(
            &renamed,
            "user.fixture",
            b"metadata",
            rustix::fs::XattrFlags::CREATE,
        )
        .is_ok();
        let source = fs::metadata(&renamed).unwrap();
        stable(&input.join("conflicto.pdf"), b"source");
        stable(&input.join("arch-conflicto.pdf"), b"occupied");
        let id = core.call("automationSave", json!([spec.clone()])).unwrap()["id"].clone();
        let preview = snapshot(&core, &spec);
        assert_eq!(preview["conflicts"], 1);
        assert_eq!(preview["executableCount"], 1);
        assert!(core
            .call("automationRun", json!([preview["runToken"], id, 1, false]))
            .is_err());
        let run = core
            .call("automationRun", json!([preview["runToken"], id, 1, true]))
            .unwrap();
        wait_run(&core, &run["id"], "completed");
        let target = input.join("arch-nuevo.pdf");
        let read = fs::metadata(&target).unwrap();
        assert_eq!(
            (
                source.ino(),
                source.mode(),
                source.uid(),
                source.gid(),
                source.modified().unwrap()
            ),
            (
                read.ino(),
                read.mode(),
                read.uid(),
                read.gid(),
                read.modified().unwrap()
            )
        );
        if attrs {
            let mut buff = [0u8; 20];
            let len = rustix::fs::lgetxattr(&target, "user.fixture", &mut buff[..]).unwrap();
            assert_eq!(&buff[..len], b"metadata");
        }
        assert_eq!(
            fs::read(input.join("arch-conflicto.pdf")).unwrap(),
            b"occupied"
        );
        assert_eq!(fs::read(input.join("conflicto.pdf")).unwrap(), b"source");
        assert_eq!(snapshot(&core, &spec)["executableCount"], 0);
    }

    #[test]
    fn concurrent_rules_create_a_shared_target_once_and_leave_both_sources() {
        let (_root, core, mut spec) = fixture();
        let first = PathBuf::from(spec["sources"][0].as_str().unwrap()).join("uno.pdf");
        let second = first.with_file_name("uno.txt");
        stable(&first, b"one");
        stable(&second, b"two");
        spec["action"] = json!("createFolder");
        let first_id = core.call("automationSave", json!([spec.clone()])).unwrap()["id"].clone();
        let preview1 = snapshot(&core, &spec);
        spec["name"] = json!("Otro filtro");
        spec["conditions"][0]["value"] = json!("txt");
        let second_id = core.call("automationSave", json!([spec.clone()])).unwrap()["id"].clone();
        let preview2 = snapshot(&core, &spec);
        let (left, right) = std::thread::scope(|scope| {
            let left = scope.spawn(|| {
                core.call(
                    "automationRun",
                    json!([preview1["runToken"], first_id, 1, false]),
                )
                .unwrap()
            });
            let right = core
                .call(
                    "automationRun",
                    json!([preview2["runToken"], second_id, 1, false]),
                )
                .unwrap();
            (left.join().unwrap(), right)
        });
        let mut results = [
            wait_run(&core, &left["id"], "completed")["results"][0]["action"].clone(),
            wait_run(&core, &right["id"], "completed")["results"][0]["action"].clone(),
        ];
        results.sort_by_key(Value::to_string);
        assert_eq!(results, [json!("created"), json!("skipped")]);
        assert!(first.is_file() && second.is_file());
        assert!(Path::new(spec["destination"].as_str().unwrap())
            .join("uno")
            .is_dir());
    }

    #[test]
    fn tag_refuses_inode_substitution_and_keeps_existing_metadata() {
        let (_root, core, mut spec) = fixture();
        let input = PathBuf::from(spec["sources"][0].as_str().unwrap()).join("uno.pdf");
        stable(&input, b"original");
        if rustix::fs::lsetxattr(
            &input,
            "user.fixture",
            b"existing",
            rustix::fs::XattrFlags::CREATE,
        )
        .is_err()
        {
            return;
        }
        spec["action"] = json!("tag");
        spec["argument"] = json!("Fotos");
        spec["destination"] = Value::Null;
        let id = core.call("automationSave", json!([spec.clone()])).unwrap()["id"].clone();
        let preview = snapshot(&core, &spec);
        fs::rename(&input, input.with_extension("old")).unwrap();
        stable(&input, b"replacement");
        let run = core
            .call("automationRun", json!([preview["runToken"], id, 1, false]))
            .unwrap();
        wait_run(&core, &run["id"], "review");
        let mut buf = [0u8; 256];
        assert_eq!(
            rustix::fs::lgetxattr(&input, TAG_ATTRIBUTE, &mut buf[..]),
            Err(rustix::io::Errno::NODATA)
        );
        rustix::fs::lsetxattr(
            &input,
            "user.fixture",
            b"existing",
            rustix::fs::XattrFlags::CREATE,
        )
        .unwrap();
        let ready = snapshot(&core, &spec);
        let run = core
            .call("automationRun", json!([ready["runToken"], id, 1, false]))
            .unwrap();
        wait_run(&core, &run["id"], "completed");
        let len = rustix::fs::lgetxattr(&input, TAG_ATTRIBUTE, &mut buf[..]).unwrap();
        assert_eq!(&buf[..len], b"Fotos");
        let len = rustix::fs::lgetxattr(&input, "user.fixture", &mut buf[..]).unwrap();
        assert_eq!(&buf[..len], b"existing");
        assert_eq!(snapshot(&core, &spec)["conflicts"], 1);
    }

    #[test]
    fn a_quiet_but_open_writer_is_excluded_from_the_executable_selection() {
        let (_temp, core, spec) = fixture();
        let file = Path::new(spec["sources"][0].as_str().unwrap()).join("x.pdf");
        stable(&file, b"still open");
        let writer = File::options().write(true).open(&file).unwrap();
        let result = snapshot(&core, &spec);
        assert_eq!(result["rows"][0]["writing"], true);
        assert_eq!(result["executableCount"], 0);
        assert!(writers::check_retirement(&file).is_err());
        drop(writer);
        assert_eq!(snapshot(&core, &spec)["executableCount"], 1);
    }
    #[test]
    fn changed_file_after_simulation_is_never_moved() {
        let (_root, core, mut spec) = fixture();
        spec["action"] = json!("move");
        let input = Path::new(spec["sources"][0].as_str().unwrap()).join("uno.pdf");
        let out = Path::new(spec["destination"].as_str().unwrap()).join("uno.pdf");
        stable(&input, b"first");
        let saved = core.call("automationSave", json!([spec])).unwrap();
        let preview = snapshot(&core, &spec);
        let id = &saved["id"];
        let token = &preview["runToken"];
        assert!(core
            .call("automationRun", json!([token, id, 1, false]))
            .is_err());
        stable(&input, b"other");
        let transfer = core
            .call("automationRun", json!([token, id, 1, true]))
            .unwrap();
        wait_run(&core, &transfer["id"], "review");
        assert_eq!(fs::read(&input).unwrap(), b"other");
        assert!(!out.exists());
        let current = snapshot(&core, &spec);
        let transfer = core
            .call("automationRun", json!([current["runToken"], id, 1, true]))
            .unwrap();
        wait_run(&core, &transfer["id"], "completed");
        assert!(!input.exists());
        assert_eq!(fs::read(out).unwrap(), b"other");
    }
    #[test]
    fn automatic_authority_is_revision_bound_and_rejects_cycles_and_replaced_directories() {
        let (_tmp, core, mut spec) = fixture();
        let source = PathBuf::from(spec["sources"][0].as_str().unwrap());
        let output = PathBuf::from(spec["destination"].as_str().unwrap());
        let id = core.call("automationSave", json!([spec])).unwrap()["id"].clone();
        let enable = |token: &Value, id: &Value, rev: u64| {
            core.call(
                "automationMode",
                json!([{"mode":"change","token":token,"confirmed":true},id,rev]),
            )
        };
        assert!(enable(&json!("unknown"), &id, 1).is_err());
        let preview = snapshot(&core, &spec);
        enable(&preview["runToken"], &id, 1).unwrap();
        assert!(enable(&preview["runToken"], &id, 1).is_err());
        let subscriptions = subscriptions(&core).unwrap();
        assert_eq!(subscriptions.len(), 1);
        stable(&source.join("x.pdf"), b"authorized");
        // Reverse the two roots. The generated files would feed the first rule.
        spec["sources"] = json!([output]);
        spec["destination"] = json!(source);
        spec["name"] = json!("ciclo");
        let second = core.call("automationSave", json!([spec])).unwrap()["id"].clone();
        let preview = snapshot(&core, &spec);
        assert!(enable(&preview["runToken"], &second, 1).is_err());
        let before = core.call("automationList", json!([])).unwrap();
        assert!(triggers::validate(&before["rules"][0]).is_ok());
        fs::rename(&output, output.with_extension("old")).unwrap();
        fs::create_dir(&output).unwrap();
        assert!(trigger(&core, &subscriptions[0], &AtomicBool::new(false)).is_err());
        assert!(!output.join("x.pdf").exists());
        core.call("automationMode", json!([{"mode":"manual"},id,2]))
            .unwrap();
        assert!(super::subscriptions(&core).unwrap().is_empty());
        assert!(trigger(&core, &subscriptions[0], &AtomicBool::new(false)).is_err());
    }
    #[test]
    fn saved_drafts_are_versioned_and_stale_edits_cannot_replace_them() {
        let (_root, core, mut spec) = fixture();
        let saved = core.call("automationSave", json!([spec])).unwrap();
        let id = saved["id"].clone();
        spec["name"] = json!("Revisión 2");
        core.call("automationSave", json!([spec, id, 1])).unwrap();
        assert!(core.call("automationSave", json!([spec, id, 1])).is_err());
        assert!(core.call("automationRemove", json!([null, id, 1])).is_err());
        let list = core.call("automationList", json!([])).unwrap();
        assert_eq!(list["rules"][0]["enabled"], false);
        assert_eq!(list["rules"][0]["rule"]["name"], "Revisión 2");
        core.call("automationRemove", json!([null, id, 2])).unwrap();
        assert_eq!(
            core.call("automationList", json!([])).unwrap()["rules"],
            json!([])
        );
        spec["version"] = json!(2);
        assert!(core.call("automationSave", json!([spec])).is_err());
    }
}
