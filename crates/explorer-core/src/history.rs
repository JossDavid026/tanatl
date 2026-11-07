//! Session undo history. Never remove an entry changed since the original action.
use crate::files::operations::{self, PublishChoice, ReplacementGuard};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
};

struct Change {
    source: Option<PathBuf>,
    target: PathBuf,
    guard: ReplacementGuard,
}
struct Action {
    label: String,
    changes: Vec<Change>,
}
#[derive(Default)]
pub(crate) struct History(Mutex<VecDeque<Action>>);

pub(crate) fn relocate(source: &Path, target: &Path) -> Result<(), String> {
    match rustix::fs::renameat_with(
        rustix::fs::CWD,
        source,
        rustix::fs::CWD,
        target,
        rustix::fs::RenameFlags::NOREPLACE,
    ) {
        Ok(()) => Ok(()),
        Err(rustix::io::Errno::XDEV) => operations::transfer_named(
            source,
            target.parent().ok_or("Destino inválido")?,
            target.file_name().ok_or("Nombre de destino inválido")?,
            true,
            PublishChoice::New,
            &mut |_, _| Ok(()),
            &mut |_| Ok(()),
        )
        .map(|_| ())
        .map_err(|e| e.message),
        Err(e) => Err(format!(
            "No se pudo restaurar {}. Se conserva el archivo actual: {e}",
            target.display()
        )),
    }
}
impl History {
    pub(crate) fn record(
        &self,
        label: &str,
        paths: Vec<(Option<PathBuf>, PathBuf)>,
    ) -> Result<(), String> {
        let mut changes = Vec::new();
        for (source, target) in paths {
            let guard =
                operations::replacement_guard(&target, &mut |_, _| Ok(())).map_err(|e| {
                    format!("Operación completada, pero no se pudo registrar Deshacer: {e}")
                })?;
            changes.push(Change {
                source,
                target,
                guard,
            });
        }
        if changes.is_empty() {
            return Ok(());
        }
        let mut actions = self.0.lock().unwrap();
        while actions.len() >= 50 {
            actions.pop_front();
        }
        actions.push_back(Action {
            label: label.into(),
            changes,
        });
        Ok(())
    }
    pub(crate) fn barrier(&self) {
        self.0.lock().unwrap().clear();
    }
    pub(crate) fn status(&self) -> Value {
        let actions = self.0.lock().unwrap();
        json!({"ok":1,"available":!actions.is_empty(),"label":actions.back().map(|a| &a.label),"count":actions.len()})
    }
    pub(crate) fn undo(&self) -> Result<Value, String> {
        let mut actions = self.0.lock().unwrap();
        let action = actions
            .back_mut()
            .ok_or("No hay operaciones para deshacer en esta sesión")?;
        // Validate the entire batch before changing anything. NOREPLACE closes collision races.
        for change in &action.changes {
            operations::unchanged(&change.target, &change.guard).map_err(|_| {
                format!(
                    "{} cambió después de la operación. No se deshizo para conservar esos cambios.",
                    change.target.display()
                )
            })?;
            if let Some(source) = &change.source {
                if fs::symlink_metadata(source).is_ok() {
                    return Err(format!(
                        "Ya existe {}. No se sobrescribió ningún archivo.",
                        source.display()
                    ));
                }
            }
        }
        let label = action.label.clone();
        while let Some(change) = action.changes.last() {
            if let Some(source) = &change.source {
                relocate(&change.target, source)?;
            } else {
                trash::delete(&change.target).map_err(|e| e.to_string())?;
            }
            action.changes.pop();
        }
        actions.pop_back();
        Ok(json!({"ok":1,"label":label}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn undo_cross_device_move_restores_original_basename() {
        use std::os::unix::fs::MetadataExt;
        let source_dir = tempfile::tempdir().unwrap();
        let Ok(target_dir) = tempfile::tempdir_in("/dev/shm") else {
            return;
        };
        if fs::metadata(source_dir.path()).unwrap().dev()
            == fs::metadata(target_dir.path()).unwrap().dev()
        {
            return;
        }
        let source = source_dir.path().join("original.txt");
        let target = target_dir.path().join("kept-both.txt");
        fs::write(&source, "verified cross-device move").unwrap();
        relocate(&source, &target).unwrap();
        assert!(!source.exists());
        let history = History::default();
        history
            .record("Mover", vec![(Some(source.clone()), target.clone())])
            .unwrap();
        history.undo().unwrap();
        assert_eq!(
            fs::read_to_string(source).unwrap(),
            "verified cross-device move"
        );
        assert!(!target.exists());
    }
    #[test]
    fn undo_rename_refuses_collision_and_modified_content() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        fs::write(&a, "original").unwrap();
        relocate(&a, &b).unwrap();
        let history = History::default();
        history
            .record("Renombrar", vec![(Some(a.clone()), b.clone())])
            .unwrap();
        fs::write(&a, "otro").unwrap();
        assert!(history.undo().is_err());
        assert_eq!(fs::read_to_string(&a).unwrap(), "otro");
        fs::remove_file(&a).unwrap();
        fs::write(&b, "modificado").unwrap();
        assert!(history.undo().is_err());
        assert_eq!(fs::read_to_string(&b).unwrap(), "modificado");
    }
    #[test]
    fn undo_rename_restores_name_without_replacing() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        fs::write(&a, "original").unwrap();
        relocate(&a, &b).unwrap();
        let history = History::default();
        history
            .record("Renombrar", vec![(Some(a.clone()), b.clone())])
            .unwrap();
        history.undo().unwrap();
        assert_eq!(fs::read_to_string(a).unwrap(), "original");
        assert!(!b.exists());
        assert_eq!(history.status()["available"], false);
    }
}
