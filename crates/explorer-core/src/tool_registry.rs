//! Internal tools available from the explorer. Probe programs only when the catalog is opened.
use crate::{storage, string_arg, ExplorerCore};
use serde_json::{json, Value};

struct Tool {
    id: &'static str,
    title: &'static str,
    section: &'static str,
    capability: &'static str,
    program: Option<&'static str>,
}

const fn tool(
    id: &'static str,
    title: &'static str,
    section: &'static str,
    capability: &'static str,
    program: Option<&'static str>,
) -> Tool {
    Tool {
        id,
        title,
        section,
        capability,
        program,
    }
}
const TOOLS: &[Tool] = &[
    tool(
        "compare",
        "Comparar carpetas",
        "Carpeta",
        "Lee dos carpetas. La sincronización requiere confirmar la copia.",
        None,
    ),
    tool(
        "storage",
        "Uso de almacenamiento",
        "Carpeta",
        "Lee metadatos de archivos y carpetas.",
        None,
    ),
    tool(
        "duplicates",
        "Archivos duplicados",
        "Carpeta",
        "Lee el contenido de los archivos.",
        None,
    ),
    tool(
        "search",
        "Búsqueda avanzada",
        "Carpeta",
        "Lee nombres, metadatos y contenido según los filtros.",
        None,
    ),
    tool(
        "index",
        "Índice de nombres",
        "Carpeta",
        "Lee nombres y guarda el índice en la caché de Tanatl.",
        None,
    ),
    tool(
        "automation",
        "Reglas de archivos",
        "Automatización",
        "Simula reglas, ejecuta archivos seleccionados y programa copias locales.",
        None,
    ),
    tool(
        "git",
        "Panel Git",
        "Desarrollo",
        "Consulta cambios, commits, ramas y remotos del repositorio.",
        Some("git"),
    ),
    tool(
        "workspaces",
        "Espacios de trabajo",
        "Explorador",
        "Guarda y restaura pestañas y carpetas.",
        None,
    ),
    tool(
        "performance",
        "Rendimiento",
        "Explorador",
        "Configura los límites de la aplicación.",
        None,
    ),
    tool("connections","Administrador de conexiones","Red","Consulta accesos, montajes, nube y dispositivos de Tailscale.",None),
    tool(
        "nfs",
        "Conectar NFS",
        "Explorador",
        "Monta una exportación mediante el servicio NFS de GVfs.",
        None,
    ),
    tool(
        "custom",
        "Acciones personalizadas",
        "Explorador",
        "Ejecuta el programa elegido con los permisos de tu cuenta.",
        None,
    ),
    tool(
        "hash",
        "SHA-256",
        "Selección",
        "Lee un archivo completo para calcular su huella.",
        None,
    ),
    tool(
        "convert",
        "Convertir archivos",
        "Selección",
        "Convierte imágenes con ImageMagick, audio y video con FFmpeg y documentos con LibreOffice aislado. Conserva los originales.",
        None,
    ),
    tool(
        "visualCompare",
        "Comparación visual",
        "Selección",
        "Lee dos archivos para comparar texto, imágenes o páginas de PDF.",
        None,
    ),
    tool(
        "tags",
        "Etiqueta",
        "Selección",
        "Lee y escribe atributos extendidos del archivo.",
        None,
    ),
    tool(
        "access",
        "Permisos y ACL",
        "Selección",
        "Modifica permisos. Las ACL requieren getfacl y setfacl.",
        None,
    ),
    tool(
        "versions",
        "Versiones de Snapper",
        "Selección",
        "Lee las instantáneas accesibles en .snapshots.",
        None,
    ),
    tool(
        "forge",
        "Abrir proyecto en Forge Code",
        "Selección",
        "Abre la ruta en una aplicación externa.",
        Some("forge-code"),
    ),
    tool(
        "music",
        "Enviar a la biblioteca de Disaylix",
        "Selección",
        "Copia la selección a la biblioteca que elijas.",
        None,
    ),
    tool(
        "share",
        "Compartir con LocalSend",
        "Selección",
        "Entrega la ruta a LocalSend para compartir.",
        Some("localsend"),
    ),
    tool(
        "dvg",
        "Abrir DVG Tools",
        "Selección",
        "Inicia una aplicación externa.",
        Some("dvg-software"),
    ),
];

pub(crate) fn program(id: &str) -> Option<&'static str> {
    TOOLS
        .iter()
        .find(|tool| tool.id == id)
        .and_then(|tool| tool.program)
}

pub(crate) fn call(
    core: &ExplorerCore,
    method: &str,
    args: &[Value],
) -> Option<Result<Value, String>> {
    match method {
        "toolCatalog" => Some(catalog(core)),
        "setToolEnabled" => Some(set_enabled(core, args)),
        _ => None,
    }
}

fn catalog(core: &ExplorerCore) -> Result<Value, String> {
    let prefs = storage::load(&core.config_dir, "tool-registry", json!({}))?;
    let tools: Vec<_> = TOOLS.iter().map(|t|{
        let available=t.program.is_none_or(|p|gio::glib::find_program_in_path(p).is_some());
        json!({"id":t.id,"title":t.title,"section":t.section,"capability":t.capability,"program":t.program,
            "available":available,"enabled":t.id=="performance" || prefs[t.id].as_bool().unwrap_or(true),"configurable":t.id!="performance"})
    }).collect();
    Ok(json!({"ok":1,"tools":tools}))
}

fn set_enabled(core: &ExplorerCore, args: &[Value]) -> Result<Value, String> {
    let id = string_arg(args, 0)?;
    if id == "performance" || !TOOLS.iter().any(|t| t.id == id) {
        return Err("Herramienta no configurable".into());
    }
    let enabled = args
        .get(1)
        .and_then(Value::as_bool)
        .ok_or("Estado de herramienta inválido")?;
    let _lock = core.tool_preferences.lock().unwrap();
    let mut prefs = storage::load(&core.config_dir, "tool-registry", json!({}))?;
    let map = prefs
        .as_object_mut()
        .ok_or("Preferencias de herramientas inválidas")?;
    if enabled {
        map.remove(id);
    } else {
        map.insert(id.into(), Value::Bool(false));
    }
    storage::save(&core.config_dir, "tool-registry", &prefs)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn catalog_preserves_independent_choices_across_restart() {
        let dir = tempfile::tempdir().unwrap();
        let open = || {
            ExplorerCore::with_dirs(
                dir.path().to_owned(),
                dir.path().join("config"),
                dir.path().join("cache"),
            )
            .unwrap()
        };
        let core = open();
        for id in ["hash", "git"] {
            core.call("setToolEnabled", json!([id, false])).unwrap();
        }
        core.call("setToolEnabled", json!(["git", true])).unwrap();
        assert!(core
            .call("setToolEnabled", json!(["performance", false]))
            .is_err());
        assert!(core
            .call("setToolEnabled", json!(["unknown", false]))
            .is_err());
        let rows = catalog(&open()).unwrap();
        let rows = rows["tools"].as_array().unwrap();
        let ids: std::collections::HashSet<_> =
            rows.iter().map(|t| t["id"].as_str().unwrap()).collect();
        assert_eq!(ids.len(), TOOLS.len());
        for row in rows {
            assert_eq!(row["enabled"], row["id"] != "hash");
        }
    }
}
