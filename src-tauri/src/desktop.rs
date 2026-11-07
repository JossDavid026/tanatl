//! freedesktop FileManager1 integration and removable-volume notifications.
use gio::prelude::*;
use gtk::gio;
use serde_json::{json, Value};
use std::{collections::BTreeMap, sync::Mutex};
use tauri::{Emitter, Manager, State};

#[derive(Default)]
pub(crate) struct Requests(Mutex<Vec<Value>>);
#[tauri::command]
pub(crate) fn take_file_requests(requests: State<'_, Requests>) -> Vec<Value> {
    std::mem::take(&mut *requests.0.lock().unwrap())
}
fn requests(method: &str, uris: Vec<String>) -> Result<Vec<Value>, String> {
    if uris.len() > 100 {
        return Err("Demasiadas ubicaciones".into());
    }
    let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut result = Vec::new();
    for uri in uris {
        let url = url::Url::parse(&uri).map_err(|_| "URI inválida")?;
        let path = url
            .to_file_path()
            .map_err(|_| "Solo se admiten archivos locales o montados")?;
        std::fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
        let folder = if method == "ShowFolders" {
            if !path.is_dir() {
                return Err("La ubicación no es una carpeta".into());
            }
            path.as_path()
        } else {
            path.parent().ok_or("La raíz no tiene carpeta padre")?
        };
        let key = folder.to_str().ok_or("Ruta no representable")?.to_owned();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_owned();
        if method == "ShowItemProperties" {
            result.push(json!({"folder":key,"select":[name],"properties":path}));
        } else {
            let names = groups.entry(key).or_default();
            if method == "ShowItems" {
                names.push(name);
            }
        }
    }
    for (folder, select) in groups {
        result.push(json!({"folder":folder,"select":select}));
    }
    Ok(result)
}
pub(crate) fn install(app: &tauri::AppHandle, isolated: bool) -> Result<(), String> {
    let monitor = gio::VolumeMonitor::get();
    macro_rules! watch {
        ($signal:ident) => {{
            let app = app.clone();
            monitor.$signal(move |_, _| {
                let _ = app.emit_to("main", "fx:devices-changed", ());
            });
        }};
    }
    watch!(connect_volume_added);
    watch!(connect_volume_removed);
    watch!(connect_volume_changed);
    watch!(connect_mount_added);
    watch!(connect_mount_removed);
    // GIO keeps its monitor singleton alive for the process. QA never takes the user's bus name.
    if isolated {
        return Ok(());
    }
    let xml="<node><interface name='org.freedesktop.FileManager1'><method name='ShowFolders'><arg type='as' direction='in'/><arg type='s' direction='in'/></method><method name='ShowItems'><arg type='as' direction='in'/><arg type='s' direction='in'/></method><method name='ShowItemProperties'><arg type='as' direction='in'/><arg type='s' direction='in'/></method></interface></node>";
    let info = gio::DBusNodeInfo::for_xml(xml)
        .map_err(|e| e.to_string())?
        .lookup_interface("org.freedesktop.FileManager1")
        .ok_or("Interfaz D-Bus inválida")?;
    let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)
        .map_err(|e| e.to_string())?;
    let handle = app.clone();
    bus.register_object(
        "/org/freedesktop/FileManager1",
        &info,
        move |_, _, _, _, method, parameters, invocation| {
            let Some((uris, _startup)) = parameters.get::<(Vec<String>, String)>() else {
                invocation.return_dbus_error(
                    "org.freedesktop.DBus.Error.InvalidArgs",
                    "Argumentos inválidos",
                );
                return;
            };
            match requests(method, uris) {
                Ok(requests) => {
                    let state = handle.state::<Requests>();
                    let mut pending = state.0.lock().unwrap();
                    if pending.len() + requests.len() > 100 {
                        invocation.return_dbus_error(
                            "org.freedesktop.DBus.Error.LimitsExceeded",
                            "Demasiadas solicitudes pendientes",
                        );
                        return;
                    }
                    pending.extend(requests);
                    drop(pending);
                    if let Some(w) = handle.get_webview_window("main") {
                        let _ = w.show();
                        let _ = w.unminimize();
                        let _ = w.set_focus();
                    }
                    let _ = handle.emit_to("main", "fx:file-requests", ());
                    invocation.return_value(Some(&().to_variant()));
                }
                Err(error) => {
                    invocation.return_dbus_error("org.freedesktop.DBus.Error.InvalidArgs", &error)
                }
            }
        },
        |_, _, _, _, _| ().to_variant(),
        |_, _, _, _, _, _| false,
    )
    .map_err(|e| e.to_string())?;
    gio::bus_own_name_on_connection(
        &bus,
        "org.freedesktop.FileManager1",
        gio::BusNameOwnerFlags::ALLOW_REPLACEMENT | gio::BusNameOwnerFlags::REPLACE,
        |_, _| {},
        |_, _| {},
    );
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn file_manager_selects_items_and_rejects_remote_uris() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let uri = url::Url::from_file_path(&path).unwrap().to_string();
        let r = requests("ShowItems", vec![uri.clone()]).unwrap();
        assert_eq!(r[0]["select"][0], "Cargo.toml");
        assert_eq!(r[0]["folder"], path.parent().unwrap().to_str().unwrap());
        assert!(requests("ShowFolders", vec![uri]).is_err());
        assert!(requests("ShowItems", vec!["https://example.com/file".into()]).is_err());
    }
}
