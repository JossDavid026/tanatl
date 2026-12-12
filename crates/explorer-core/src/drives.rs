//! «Este equipo»: espacio usado y libre de cada disco montado y de las memorias USB,
//! como la vista Equipo de Windows. Sólo lee `/proc/self/mountinfo`, `lsblk` y `statvfs`.
//! Los montajes de red no se consultan: un servidor caído bloquearía `statvfs`.
use serde_json::{json, Value};
use std::{collections::HashMap, path::Path};

#[derive(Debug, Clone, PartialEq)]
struct Mount {
    device: String,
    path: String,
    filesystem: String,
    read_only: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
struct BlockInfo {
    label: String,
    removable: bool,
}

/// `mountinfo` escapa espacio, tabulador, salto de línea y `\` como `\ooo` octal.
fn unescape(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            if let Some(octal) = field.get(i + 1..i + 4) {
                if let Ok(value) = u8::from_str_radix(octal, 8) {
                    out.push(value);
                    i += 4;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_mountinfo(text: &str) -> Vec<Mount> {
    text.lines()
        .filter_map(|line| {
            let (left, right) = line.split_once(" - ")?;
            let left: Vec<_> = left.split(' ').collect();
            let mut right = right.split(' ');
            let filesystem = right.next()?.to_string();
            let device = unescape(right.next()?);
            Some(Mount {
                device,
                path: unescape(left.get(4)?),
                filesystem,
                read_only: left.get(5)?.split(',').any(|o| o == "ro"),
            })
        })
        .collect()
}

fn hidden(mount: &Mount) -> bool {
    let path = mount.path.as_str();
    !mount.device.starts_with("/dev/")
        || mount.device.starts_with("/dev/loop")
        || mount.device.starts_with("/dev/zram")
        || matches!(mount.filesystem.as_str(), "squashfs" | "swap")
        // La partición EFI y /boot no son unidades que el usuario abra, igual que en Windows.
        || path == "/boot"
        || path.starts_with("/boot/")
        || path == "/efi"
}

/// Un disco btrfs con subvolúmenes (/, /home, /var/log…) o un montaje enlazado aparece varias
/// veces con el mismo dispositivo y la misma capacidad: se muestra una vez, en su ruta más corta.
fn visible(mounts: Vec<Mount>) -> Vec<Mount> {
    let mut chosen: Vec<Mount> = Vec::new();
    for mount in mounts.into_iter().filter(|m| !hidden(m)) {
        let depth = |m: &Mount| (m.path.matches('/').count(), m.path.len());
        match chosen.iter_mut().find(|m| m.device == mount.device) {
            Some(existing) if depth(&mount) < depth(existing) => *existing = mount,
            Some(_) => {}
            None => chosen.push(mount),
        }
    }
    chosen
}

fn block_info(nodes: &[Value], external: bool, out: &mut HashMap<String, BlockInfo>) {
    let flag = |v: &Value| v == true || v == 1 || v == "1";
    for node in nodes {
        let external =
            external || flag(&node["rm"]) || flag(&node["hotplug"]) || node["tran"] == "usb";
        if let Some(name) = node["name"].as_str() {
            let info = BlockInfo {
                label: node["label"].as_str().unwrap_or("").trim().to_string(),
                removable: external,
            };
            // /dev/mapper/* son enlaces a /dev/dm-N; mountinfo puede usar cualquiera de los dos.
            if let Ok(real) = std::fs::canonicalize(name) {
                out.insert(real.to_string_lossy().into_owned(), info.clone());
            }
            out.insert(name.to_string(), info);
        }
        if let Some(children) = node["children"].as_array() {
            block_info(children, external, out);
        }
    }
}

/// (total, usado, libre para el usuario) en bytes, con la misma cuenta que `df`.
fn usage(blocks: u64, free: u64, available: u64, fragment: u64) -> (u64, u64, u64) {
    let total = blocks.saturating_mul(fragment);
    let used = blocks.saturating_sub(free).saturating_mul(fragment);
    (total, used, available.saturating_mul(fragment))
}

fn display_name(mount: &Mount, info: Option<&BlockInfo>) -> String {
    if let Some(label) = info.map(|i| i.label.as_str()).filter(|l| !l.is_empty()) {
        return label.to_string();
    }
    if mount.path == "/" {
        return "Disco del sistema".into();
    }
    Path::new(&mount.path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| mount.device.clone())
}

fn assemble(
    mounts: Vec<Mount>,
    blocks: &HashMap<String, BlockInfo>,
    safe_ids: &[String],
    stat: impl Fn(&str) -> Option<(u64, u64, u64)>,
) -> Vec<Value> {
    let mut rows: Vec<Value> = visible(mounts)
        .into_iter()
        .filter_map(|mount| {
            let info = blocks.get(&mount.device).or_else(|| {
                let real = std::fs::canonicalize(&mount.device).ok()?;
                blocks.get(real.to_string_lossy().as_ref())
            });
            let (total, used, free) = stat(&mount.path)?;
            if total == 0 {
                return None;
            }
            let removable = info.is_some_and(|i| i.removable);
            Some(json!({
                "name": display_name(&mount, info),
                "path": mount.path,
                "device": mount.device,
                "filesystem": mount.filesystem,
                "total": total,
                "used": used,
                "free": free,
                "readOnly": mount.read_only,
                "removable": removable,
                "mounted": true,
                // devices.rs sólo desmonta lo que UDisks montó en /run/media o /media.
                "canUnmount": removable && safe_ids.contains(&mount.device),
            }))
        })
        .collect();
    // El sistema primero, luego discos internos y al final las unidades externas.
    rows.sort_by_key(|r| {
        (
            r["removable"] == true,
            r["path"] != "/",
            r["path"].to_string(),
        )
    });
    rows
}

fn statvfs(path: &str) -> Option<(u64, u64, u64)> {
    let s = rustix::fs::statvfs(path).ok()?;
    let fragment = if s.f_frsize > 0 {
        s.f_frsize
    } else {
        s.f_bsize
    };
    Some(usage(s.f_blocks, s.f_bfree, s.f_bavail, fragment))
}

/// Sistemas de archivos remotos: `statvfs` sobre un servidor caído se queda esperando.
fn remote(filesystem: &str) -> bool {
    (filesystem.starts_with("fuse.") && filesystem != "fuse.portal")
        || matches!(
            filesystem,
            "cifs" | "smb3" | "smbfs" | "nfs" | "nfs4" | "ceph" | "9p" | "davfs" | "afs"
        )
}

/// El montaje que contiene `path`: el de ruta más larga que la incluye.
fn mount_of<'a>(mounts: &'a [Mount], path: &str) -> Option<&'a Mount> {
    mounts
        .iter()
        .filter(|m| {
            m.path == "/"
                || path == m.path
                || path
                    .strip_prefix(m.path.as_str())
                    .is_some_and(|rest| rest.starts_with('/'))
        })
        .max_by_key(|m| m.path.len())
}

/// Espacio libre del disco donde está una carpeta, para la barra de estado.
pub(crate) fn folder_space(path: &str) -> Result<Value, String> {
    if !path.starts_with('/') {
        return Ok(json!({"ok":0}));
    }
    let mountinfo = std::fs::read_to_string("/proc/self/mountinfo")
        .map_err(|e| format!("No se pudieron leer los discos montados: {e}"))?;
    let mounts = parse_mountinfo(&mountinfo);
    let Some(mount) = mount_of(&mounts, path) else {
        return Ok(json!({"ok":0}));
    };
    if remote(&mount.filesystem) {
        return Ok(json!({"ok":0,"remote":true}));
    }
    Ok(match statvfs(path) {
        Some((total, used, free)) if total > 0 => {
            json!({"ok":1,"total":total,"used":used,"free":free,"readOnly":mount.read_only})
        }
        _ => json!({"ok":0}),
    })
}

pub(crate) fn list() -> Result<Value, String> {
    let mountinfo = std::fs::read_to_string("/proc/self/mountinfo")
        .map_err(|e| format!("No se pudieron leer los discos montados: {e}"))?;
    // Sin lsblk aún se muestran los discos, sólo sin etiqueta ni unidades sin montar.
    let tree = crate::devices::lsblk().ok();
    let mut blocks = HashMap::new();
    let mut external = Vec::new();
    if let Some(nodes) = tree.as_ref().and_then(|t| t["blockdevices"].as_array()) {
        block_info(nodes, false, &mut blocks);
    }
    if let Some(tree) = &tree {
        external = crate::devices::removable(tree).unwrap_or_default();
    }
    let safe_ids: Vec<String> = external
        .iter()
        .filter_map(|d| d["id"].as_str().map(str::to_string))
        .collect();
    let mut drives = assemble(parse_mountinfo(&mountinfo), &blocks, &safe_ids, statvfs);
    for device in external.into_iter().filter(|d| d["mounted"] == false) {
        drives.push(json!({
            "name": device["name"],
            "device": device["id"],
            "filesystem": device["filesystem"],
            "total": device["size"],
            "removable": true,
            "mounted": false,
        }));
    }
    Ok(json!({"ok":1,"drives":drives}))
}

#[cfg(test)]
mod tests {

    #[test]
    fn folder_space_uses_the_deepest_mount_and_skips_remote_ones() {
        let mounts = parse_mountinfo(
            "1 0 8:2 / / rw - btrfs /dev/sda2 rw\n\
             2 1 8:17 / /run/media/david/USB rw - vfat /dev/sdb1 rw\n\
             3 1 0:50 / /run/media/david/USB2 rw - exfat /dev/sdc1 rw\n\
             4 1 0:60 / /mnt/servidor rw - fuse.sshfs david@host: rw\n",
        );
        let of = |path| mount_of(&mounts, path).map(|m| m.path.as_str());
        assert_eq!(of("/home/david"), Some("/"));
        assert_eq!(
            of("/run/media/david/USB/fotos"),
            Some("/run/media/david/USB")
        );
        assert_eq!(of("/run/media/david/USB"), Some("/run/media/david/USB"));
        assert_eq!(of("/run/media/david/USB2x"), Some("/"));
        assert!(remote(&of_fs(&mounts, "/mnt/servidor/a")));
        assert!(!remote("btrfs"));
        assert!(!remote("fuseblk"));
        assert!(remote("cifs"));
        let real = folder_space("/").unwrap();
        assert_eq!(real["ok"], 1);
        assert!(real["total"].as_u64().unwrap() >= real["free"].as_u64().unwrap());
        assert_eq!(folder_space("relativo").unwrap()["ok"], 0);
    }

    fn of_fs(mounts: &[Mount], path: &str) -> String {
        mount_of(mounts, path).unwrap().filesystem.clone()
    }
    use super::*;

    const MOUNTINFO: &str = "\
22 1 0:21 / /proc rw,nosuid shared:5 - proc proc rw
25 1 0:26 /@ / rw,noatime shared:1 - btrfs /dev/nvme0n1p2 rw,ssd,subvol=/@
26 25 0:26 /@home /home rw,noatime shared:2 - btrfs /dev/nvme0n1p2 rw,ssd,subvol=/@home
27 25 0:26 /@log /var/log rw,noatime shared:3 - btrfs /dev/nvme0n1p2 rw,ssd,subvol=/@log
28 25 259:1 / /boot rw,relatime shared:4 - vfat /dev/nvme0n1p1 rw,fmask=0077
29 25 0:30 / /tmp rw,nosuid shared:6 - tmpfs tmpfs rw
30 25 7:0 / /var/lib/snapd/snap/core/1 ro,nodev shared:7 - squashfs /dev/loop0 ro
31 25 8:1 / /mnt/datos rw,relatime shared:8 - ext4 /dev/sda1 rw
32 25 8:17 / /run/media/david/MI\\040USB ro,nosuid shared:9 - exfat /dev/sdb1 ro
33 25 0:40 / /run/user/1000/gvfs rw shared:10 - fuse.gvfsd-fuse gvfsd-fuse rw
34 25 0:41 / /mnt/nas rw shared:11 - cifs //nas/datos rw
";

    #[test]
    fn mountinfo_fields_and_escapes_are_parsed() {
        let mounts = parse_mountinfo(MOUNTINFO);
        let usb = mounts.iter().find(|m| m.device == "/dev/sdb1").unwrap();
        assert_eq!(usb.path, "/run/media/david/MI USB");
        assert_eq!(usb.filesystem, "exfat");
        assert!(usb.read_only);
        assert!(!mounts.iter().find(|m| m.path == "/").unwrap().read_only);
        assert_eq!(unescape("a\\134b\\011c"), "a\\b\tc");
        assert_eq!(
            unescape("fin\\04"),
            "fin\\04",
            "un escape truncado queda literal"
        );
    }

    #[test]
    fn pseudo_filesystems_boot_snaps_and_network_are_hidden() {
        let paths: Vec<_> = visible(parse_mountinfo(MOUNTINFO))
            .into_iter()
            .map(|m| m.path)
            .collect();
        assert_eq!(paths, ["/", "/mnt/datos", "/run/media/david/MI USB"]);
    }

    #[test]
    fn btrfs_subvolumes_count_once_at_the_shortest_path() {
        let text = "\
26 25 0:26 /@home /home rw - btrfs /dev/sda2 rw
25 1 0:26 /@ / rw - btrfs /dev/sda2 rw
";
        let mounts = visible(parse_mountinfo(text));
        assert_eq!(mounts.len(), 1);
        assert_eq!(mounts[0].path, "/");
    }

    #[test]
    fn usage_matches_df() {
        // 100 bloques de 4 KiB, 30 libres de los cuales 25 están disponibles para el usuario.
        assert_eq!(usage(100, 30, 25, 4096), (409_600, 286_720, 102_400));
        assert_eq!(usage(10, 20, 0, 4096).1, 0, "nunca negativo");
    }

    #[test]
    fn labels_and_removable_flags_come_from_lsblk() {
        let tree = json!([
            {"name":"/dev/nvme0n1","tran":"nvme","children":[{"name":"/dev/nvme0n1p2","label":"","fstype":"btrfs"}]},
            {"name":"/dev/sdb","tran":"usb","rm":true,"children":[{"name":"/dev/sdb1","label":"MI USB","fstype":"exfat"}]}
        ]);
        let mut blocks = HashMap::new();
        block_info(tree.as_array().unwrap(), false, &mut blocks);
        let stat = |path: &str| match path {
            "/" => Some((500, 200, 300)),
            "/mnt/datos" => Some((0, 0, 0)),
            _ => Some((64, 60, 4)),
        };
        let rows = assemble(
            parse_mountinfo(MOUNTINFO),
            &blocks,
            &["/dev/sdb1".to_string()],
            stat,
        );
        assert_eq!(rows.len(), 2, "un disco de 0 bytes no se muestra");
        assert_eq!(rows[0]["name"], "Disco del sistema");
        assert_eq!(rows[0]["removable"], false);
        assert_eq!(rows[0]["canUnmount"], false);
        assert_eq!(rows[1]["name"], "MI USB");
        assert_eq!(rows[1]["removable"], true);
        assert_eq!(rows[1]["canUnmount"], true);
        assert_eq!(rows[1]["free"], 4);
        assert_eq!(rows[1]["readOnly"], true);
    }

    #[test]
    fn removable_disk_outside_media_cannot_be_unmounted_from_here() {
        let tree = json!([{"name":"/dev/sdb","tran":"usb","children":[{"name":"/dev/sdb1","label":"MI USB"}]}]);
        let mut blocks = HashMap::new();
        block_info(tree.as_array().unwrap(), false, &mut blocks);
        let rows = assemble(parse_mountinfo(MOUNTINFO), &blocks, &[], |_| {
            Some((1, 0, 1))
        });
        let usb = rows.iter().find(|r| r["device"] == "/dev/sdb1").unwrap();
        assert_eq!(usb["canUnmount"], false);
    }

    #[test]
    fn real_system_listing_is_well_formed() {
        let result = list().unwrap();
        for drive in result["drives"].as_array().unwrap() {
            if drive["mounted"] == true {
                let total = drive["total"].as_u64().unwrap();
                assert!(total > 0);
                assert!(drive["used"].as_u64().unwrap() <= total);
                assert!(drive["path"].as_str().unwrap().starts_with('/'));
            }
        }
    }
}
