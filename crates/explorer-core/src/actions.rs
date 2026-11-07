//! Explicit file actions: batch rename, trash management and the system archive UI.
use crate::{
    files::operations,
    history::{self, History},
    string_arg,
};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\', '\0'])
}
pub(crate) fn rename_plan(options: &Value) -> Result<Value, String> {
    let paths = options["paths"]
        .as_array()
        .filter(|p| !p.is_empty() && p.len() <= 1000)
        .ok_or("Selecciona de 1 a 1000 elementos")?;
    let mode = options["mode"].as_str().unwrap_or("number");
    let text = options["text"].as_str().unwrap_or("");
    let replacement = options["replacement"].as_str().unwrap_or("");
    let start = options["start"].as_u64().unwrap_or(1).min(1_000_000_000);
    let digits = options["digits"].as_u64().unwrap_or(3).clamp(1, 9) as usize;
    if mode == "replace" && text.is_empty() {
        return Err("Escribe el texto que se reemplazará".into());
    }
    if mode == "number" && !valid_name(text) {
        return Err("Escribe un prefijo válido para la numeración".into());
    }
    if !matches!(mode, "number" | "replace") {
        return Err("Modo de renombrado inválido".into());
    }
    let mut targets = HashSet::new();
    let mut sources = HashSet::new();
    let mut rows = Vec::new();
    for (i, p) in paths.iter().enumerate() {
        let source = PathBuf::from(p.as_str().ok_or("Ruta inválida")?);
        if !source.is_absolute() || !sources.insert(source.clone()) {
            return Err("Rutas repetidas o no absolutas".into());
        }
        let meta = fs::symlink_metadata(&source).map_err(|e| e.to_string())?;
        let name = source
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or("Nombre no representable")?;
        let next = if mode == "replace" {
            name.replace(text, replacement)
        } else {
            let suffix = if meta.is_file() {
                source
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| format!(".{e}"))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            format!("{text}{:0digits$}{suffix}", start + i as u64)
        };
        if !valid_name(&next) {
            return Err(format!("Nombre inválido: {next}"));
        }
        let target = source.with_file_name(&next);
        let conflict = !targets.insert(target.clone())
            || (source != target && fs::symlink_metadata(&target).is_ok());
        rows.push(json!({"source":source,"target":target,"name":name,"newName":next,"conflict":conflict,"changed":source!=target}));
    }
    for a in &sources {
        for b in &sources {
            if a != b && a.starts_with(b) {
                return Err("No selecciones simultáneamente una carpeta y sus hijos".into());
            }
        }
    }
    Ok(json!({"ok":1,"valid":rows.iter().all(|r|r["conflict"]==false),"rows":rows}))
}
pub(crate) fn rename_batch(history: &History, options: &Value) -> Result<Value, String> {
    let plan = rename_plan(options)?;
    if plan["valid"] != true {
        return Err("Resuelve los nombres repetidos antes de aplicar".into());
    }
    // Bind execution to the reviewed paths/names, then snapshot before changing anything.
    let reviewed = options
        .get("reviewed")
        .ok_or("Revisa la vista previa antes de aplicar")?;
    if reviewed != &plan["rows"] {
        return Err("La vista previa cambió. Revísala de nuevo".into());
    }
    let mut guards = Vec::new();
    for row in plan["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["changed"] == true)
    {
        let source = PathBuf::from(row["source"].as_str().unwrap());
        let target = PathBuf::from(row["target"].as_str().unwrap());
        let guard = operations::replacement_guard(&source, &mut |_, _| Ok(()))
            .map_err(|e| e.to_string())?;
        guards.push((source, target, guard));
    }
    let mut done = Vec::new();
    for (source, target, guard) in guards {
        let result = operations::unchanged(&source, &guard)
            .map_err(|e| e.to_string())
            .and_then(|_| history::relocate(&source, &target));
        if let Err(error) = result {
            // Retain every successful move in undo if a late conflict interrupts the batch.
            history.record("Renombrar lote (parcial)", done)?;
            return Err(format!(
                "Se detuvo el lote: {error}. Puedes deshacer los cambios ya realizados."
            ));
        }
        done.push((Some(source), target));
    }
    let count = done.len();
    history.record("Renombrar lote", done)?;
    Ok(json!({"ok":1,"count":count}))
}

fn trash_item_value(item: &trash::TrashItem) -> Value {
    json!({"id":item.id.to_string_lossy(),"name":item.name.to_string_lossy(),"original":item.original_path(),"deleted":item.time_deleted})
}
pub(crate) fn trash_call(method: &str, args: &[Value]) -> Result<Value, String> {
    let mut items = trash::os_limited::list().map_err(|e| e.to_string())?;
    items.sort_by_key(|i| std::cmp::Reverse(i.time_deleted));
    if method == "trashList" {
        return Ok(json!({"ok":1,"items":items.iter().map(trash_item_value).collect::<Vec<_>>()}));
    }
    let options = args.first().ok_or("Falta la selección de la papelera")?;
    if options["confirmed"] != true {
        return Err("Confirma la operación de papelera".into());
    }
    let ids = options["ids"]
        .as_array()
        .ok_or("Falta la selección de la papelera")?;
    // Only current backend-enumerated IDs are accepted. Empty uses the reviewed snapshot,
    // so files newly trashed by another application are never swept into this deletion.
    let selected: Vec<_> = items
        .into_iter()
        .filter(|i| ids.iter().any(|v| v.as_str() == i.id.to_str()))
        .collect();
    if selected.len() != ids.len() {
        return Err("La papelera cambió. Actualiza la lista antes de continuar".into());
    }
    let mut completed = Vec::new();
    let mut errors = Vec::new();
    for item in selected {
        let result = if method == "trashRestore" {
            let info = Path::new(&item.id);
            let source = info
                .parent()
                .and_then(Path::parent)
                .ok_or("Papelera inválida")?
                .join("files")
                .join(info.file_stem().ok_or("Papelera inválida")?);
            let destination = item.original_path();
            fs::create_dir_all(&item.original_parent)
                .map_err(|e| e.to_string())
                .and_then(|_| history::relocate(&source, &destination))
                .and_then(|_| {
                    fs::remove_file(info)
                        .map_err(|e| format!("Restaurado; no se pudo quitar la ficha: {e}"))
                })
        } else if method == "trashEmpty" {
            trash::os_limited::purge_all([&item]).map_err(|e| e.to_string())
        } else {
            return Err("Operación de papelera inválida".into());
        };
        match result {
            Ok(()) => completed.push(item.id.to_string_lossy().into_owned()),
            Err(e) => errors.push(format!("{}: {e}", item.name.to_string_lossy())),
        }
    }
    Ok(json!({"ok":if errors.is_empty(){1}else{0},"completed":completed,"error":errors.join("\n")}))
}
pub(crate) fn archive(args: &[Value]) -> Result<Value, String> {
    let action = string_arg(args, 0)?;
    let paths = args
        .get(1)
        .and_then(Value::as_array)
        .filter(|p| !p.is_empty() && p.len() <= 1000)
        .ok_or("Selecciona archivos para comprimir o extraer")?;
    let mut cmd = Command::new("ark");
    match action {
        "create" => {
            cmd.args(["--dialog", "--add", "--changetofirstpath"]);
        }
        "extract" => {
            cmd.args([
                "--dialog",
                "--batch",
                "--autodestination",
                "--autosubfolder",
            ]);
        }
        _ => return Err("Operación de archivo inválida".into()),
    };
    cmd.arg("--");
    for path in paths {
        let path = Path::new(path.as_str().ok_or("Ruta inválida")?);
        if !path.is_absolute() {
            return Err("La ruta debe ser absoluta".into());
        }
        fs::symlink_metadata(path).map_err(|e| e.to_string())?;
        cmd.arg(path);
    }
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("No se pudo abrir Ark. Instala ark, 7zip y unrar: {e}"))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(json!({"ok":1}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn batch_preview_rejects_collisions_and_requires_review() {
        let t = tempfile::tempdir().unwrap();
        let a = t.path().join("a.txt");
        let b = t.path().join("b.txt");
        fs::write(&a, "a").unwrap();
        fs::write(&b, "b").unwrap();
        let mut o = json!({"paths":[a,b],"mode":"number","text":"foto-","start":1,"digits":2});
        assert!(rename_batch(&History::default(), &o).is_err());
        o["reviewed"] = rename_plan(&o).unwrap()["rows"].clone();
        let history = History::default();
        rename_batch(&history, &o).unwrap();
        assert_eq!(
            fs::read_to_string(t.path().join("foto-01.txt")).unwrap(),
            "a"
        );
        history.undo().unwrap();
        assert_eq!(fs::read_to_string(&a).unwrap(), "a");
        o["mode"] = json!("replace");
        o["text"] = json!("a");
        o["replacement"] = json!("b");
        assert_eq!(rename_plan(&o).unwrap()["valid"], false);
        o["replacement"] = json!("../bad");
        assert!(rename_plan(&o).is_err());
    }
}
