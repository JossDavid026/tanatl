//! Removable disks through UDisks, which owns authorization and performs safe unmounts.
//! Phones and cameras (GVfs volumes) are delegated to `portable` with `gvfs:` ids.
use serde_json::{json, Value};
use std::{
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

fn flag(value: &Value) -> bool {
    value == true || value == 1 || value == "1"
}
fn collect(nodes: &[Value], external: bool, rows: &mut Vec<Value>) {
    for node in nodes {
        let external =
            external || flag(&node["rm"]) || flag(&node["hotplug"]) || node["tran"] == "usb";
        if external
            && node["fstype"]
                .as_str()
                .is_some_and(|s| !s.is_empty() && s != "crypto_LUKS" && s != "swap")
        {
            let mounts: Vec<_> = node["mountpoints"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let safe = mounts
                .iter()
                .all(|m| m.starts_with("/run/media/") || m.starts_with("/media/"));
            let id = node["name"].as_str().unwrap_or("");
            if id.starts_with("/dev/") && safe {
                rows.push(json!({"id":id,"name":node["label"].as_str().filter(|s|!s.is_empty()).unwrap_or(id),"size":node["size"],"filesystem":node["fstype"],"path":mounts.first(),"mounted":!mounts.is_empty()}));
            }
        }
        if let Some(children) = node["children"].as_array() {
            collect(children, external, rows);
        }
    }
}
/// Árbol de `lsblk --json`, compartido con la vista Equipo (`drives.rs`).
pub(crate) fn lsblk() -> Result<Value, String> {
    let output = Command::new("lsblk")
        .args([
            "--json",
            "--paths",
            "--bytes",
            "--output",
            "NAME,LABEL,SIZE,FSTYPE,MOUNTPOINTS,TYPE,RM,HOTPLUG,TRAN",
        ])
        .output()
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err("No se pudieron leer las unidades del sistema".into());
    }
    serde_json::from_slice(&output.stdout).map_err(|e| e.to_string())
}
pub(crate) fn removable(data: &Value) -> Result<Vec<Value>, String> {
    let mut rows = Vec::new();
    collect(
        data["blockdevices"]
            .as_array()
            .ok_or("Lista de unidades inválida")?,
        false,
        &mut rows,
    );
    Ok(rows)
}
fn list() -> Result<Vec<Value>, String> {
    removable(&lsblk()?)
}
pub(crate) fn call(method: &str, args: &[Value]) -> Result<Value, String> {
    if method == "deviceList" {
        // Teléfonos y cámaras (GVfs) no son discos: aparecen aunque lsblk falle.
        let mut rows = list()?;
        rows.extend(crate::portable::list());
        return Ok(json!({"ok":1,"devices":rows}));
    }
    let id = crate::string_arg(args, 0)?;
    if let Some(uri) = id.strip_prefix("gvfs:") {
        return crate::portable::call(method, uri);
    }
    let rows = list()?;
    let device = rows
        .iter()
        .find(|r| r["id"] == id)
        .ok_or("La unidad cambió o ya no está conectada. Actualiza la lista")?;
    if method == "deviceMount" && device["mounted"] == true {
        return Ok(json!({"ok":1,"path":device["path"]}));
    }
    let action = match method {
        "deviceMount" => "mount",
        "deviceUnmount" | "deviceEject" => "unmount",
        _ => return Err("Acción de unidad inválida".into()),
    };
    let log = tempfile::tempfile().map_err(|e| e.to_string())?;
    let mut child = Command::new("udisksctl")
        .args([action, "--block-device", id])
        .stdin(Stdio::null())
        .stdout(log.try_clone().map_err(|e| e.to_string())?)
        .stderr(log)
        .spawn()
        .map_err(|e| format!("Instala udisks2 para gestionar las unidades: {e}"))?;
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            if !status.success() {
                return Err("No se pudo montar/desmontar la unidad. Cierra los archivos abiertos y revisa los permisos del disco.".into());
            }
            break;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(
                "La unidad no respondió en 60 segundos. Actualiza su estado antes de reintentar."
                    .into(),
            );
        }
        thread::sleep(Duration::from_millis(100));
    }
    let fresh = list()?;
    Ok(
        json!({"ok":1,"path":fresh.iter().find(|d|d["id"]==id).and_then(|d|d["path"].as_str()),"devices":fresh}),
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_removable_safe_mounts_are_offered() {
        let nodes = json!([{"name":"/dev/sda","tran":"sata","children":[{"name":"/dev/sda1","fstype":"ext4","mountpoints":["/"]}]},{"name":"/dev/sdb","tran":"usb","children":[{"name":"/dev/sdb1","label":"USB","fstype":"exfat","mountpoints":[null]},{"name":"/dev/sdb2","fstype":"ext4","mountpoints":["/home"]}]}]);
        let mut rows = Vec::new();
        collect(nodes.as_array().unwrap(), false, &mut rows);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["id"], "/dev/sdb1");
        assert_eq!(rows[0]["mounted"], false);
    }
}
