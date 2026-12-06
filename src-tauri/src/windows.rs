//! Ventanas del explorador. `main` restaura y guarda la sesión; las ventanas
//! `explorer-N` abren una carpeta concreta y no tocan la sesión guardada.

use crate::native_drag;
use std::path::Path;
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

pub(crate) const SECONDARY_PREFIX: &str = "explorer-";

pub(crate) fn is_explorer(label: &str) -> bool {
    label == "main" || label.starts_with(SECONDARY_PREFIX)
}
pub(crate) fn notify_budget_change(app: &AppHandle, excluded: Option<&str>) {
    for (label, window) in app.webview_windows() {
        if is_explorer(&label) && Some(label.as_str()) != excluded {
            let _ = window.emit_to(label.as_str(), "fx:resource-windows", ());
        }
    }
}

/// La ventana que atiende peticiones externas (lanzador, xdg-open, D-Bus):
/// la principal si sigue abierta, si no cualquier otra ventana del explorador.
fn request_target(app: &AppHandle) -> Option<WebviewWindow> {
    app.get_webview_window("main").or_else(|| {
        // La más reciente: el número de `explorer-N` crece con cada ventana.
        app.webview_windows()
            .into_values()
            .filter_map(|window| {
                let id = window
                    .label()
                    .strip_prefix(SECONDARY_PREFIX)?
                    .parse::<u64>()
                    .ok()?;
                Some((id, window))
            })
            .max_by_key(|(id, _)| *id)
            .map(|(_, window)| window)
    })
}

/// Como `request_target`, pero si solo quedan ventanas de Fotos (o ninguna) vuelve
/// a crear la principal; al cargar, ésta toma las peticiones pendientes y restaura la sesión.
pub(crate) fn ensure_request_target(app: &AppHandle) -> Option<WebviewWindow> {
    if let Some(window) = request_target(app) {
        return Some(window);
    }
    let config = app
        .config()
        .app
        .windows
        .iter()
        .find(|window| window.label == "main")?
        .clone();
    let window = WebviewWindowBuilder::from_config(app, &config)
        .and_then(|builder| builder.build())
        .map_err(|error| eprintln!("No se pudo abrir la ventana principal: {error}"))
        .ok()?;
    if let Err(error) = native_drag::install(&window) {
        eprintln!("Arrastre nativo: {error}");
    }
    None
}

pub(crate) fn focus(window: &WebviewWindow) {
    let _ = window.show();
    let _ = window.unminimize();
    let _ = window.set_focus();
}

/// Abre `folder` en una ventana nueva del explorador.
pub(crate) fn open_secondary(app: &AppHandle, id: u64, folder: &str) -> Result<String, String> {
    let folder = std::fs::canonicalize(folder).map_err(|error| error.to_string())?;
    if !folder.is_dir() {
        return Err("Sólo se pueden abrir carpetas en una ventana nueva".into());
    }
    let folder = folder
        .to_str()
        .ok_or("La ruta no es texto válido")?
        .to_owned();
    let label = format!("{SECONDARY_PREFIX}{id}");
    let query: String = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("folder", &folder)
        .finish();
    let title = Path::new(&folder)
        .file_name()
        .and_then(|name| name.to_str())
        .map_or_else(|| "Tanatl".to_owned(), |name| format!("{name} — Tanatl"));
    let window = WebviewWindowBuilder::new(
        app,
        &label,
        WebviewUrl::App(format!("explorer.html?{query}").into()),
    )
    .title(title)
    .inner_size(1180.0, 680.0)
    .min_inner_size(800.0, 500.0)
    .decorations(false)
    .build()
    .map_err(|error| error.to_string())?;
    native_drag::install(&window).map_err(|error| error.to_string())?;
    notify_budget_change(app, None);
    let _ = window.set_focus();
    Ok(label)
}
