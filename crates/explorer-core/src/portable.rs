//! Teléfonos, cámaras y reproductores conectados por USB: MTP, PTP (gphoto2) e
//! iPhone/iPad (AFC). GVfs los monta y gvfsd-fuse los publica como carpetas locales
//! en `$XDG_RUNTIME_DIR/gvfs`, así el resto de Tanatl los recorre como cualquier ruta.
//!
//! Direcciones aceptadas (llegan desde fuera: son datos no confiables):
//! - `mtp:udi=<UDI>` y `gphoto2:udi=<UDI>`: las acciones de dispositivo de Plasma pasan
//!   el UDI de Solid, que para udev nombra el dispositivo USB dentro de /sys/devices.
//! - `mtp://…`, `gphoto2://…` y `afc://…`: URI de GVfs (GNOME, o `afc://<UDID>/` de Plasma).
//!
//! Llamar desde un hilo de trabajo: montar espera al dispositivo. El monitor de volúmenes
//! de GIO debe haberse creado antes en el hilo principal (lo hace la integración de escritorio).
use crate::network::gio_wait;
use gio::{glib, prelude::*};
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

const SCHEMES: [&str; 3] = ["mtp", "gphoto2", "afc"];
const SOLID_UDEV: &str = "/org/kde/solid/udev";
/// Desbloquear el teléfono o aceptar «Transferir archivos» puede tardar.
const MOUNT_TIMEOUT: Duration = Duration::from_secs(45);
/// El monitor de volúmenes de GVfs ve el dispositivo un momento después que udev,
/// y gvfsd-fuse publica la carpeta un momento después del montaje.
const SETTLE: Duration = Duration::from_secs(5);
const MAX_URI: usize = 4096;

#[derive(Debug, PartialEq)]
enum Target {
    /// Nodo del dispositivo USB, p. ej. `/dev/bus/usb/005/003`.
    Usb(String),
    Uri(String),
}

/// Esquema reconocido y el resto de la dirección después de `esquema:`.
fn split(arg: &str) -> Option<(&'static str, &str)> {
    let (scheme, rest) = arg.split_once(':')?;
    let scheme = SCHEMES
        .iter()
        .copied()
        .find(|s| s.eq_ignore_ascii_case(scheme))?;
    Some((scheme, rest))
}

/// ¿Es la dirección de un teléfono, cámara o reproductor que Tanatl sabe abrir?
pub fn is_device_uri(arg: &str) -> bool {
    split(arg).is_some_and(|(scheme, rest)| {
        rest.starts_with("//") || (scheme != "afc" && rest.starts_with("udi="))
    })
}

fn parse(arg: &str, sys: &Path) -> Result<Target, String> {
    if arg.len() > MAX_URI || arg.chars().any(char::is_control) {
        return Err("Dirección de dispositivo inválida".into());
    }
    let (scheme, rest) = split(arg).ok_or("Dirección de dispositivo no reconocida")?;
    if let Some(udi) = rest.strip_prefix("udi=").filter(|_| scheme != "afc") {
        return usb_node(udi, sys).map(Target::Usb);
    }
    let host = rest
        .strip_prefix("//")
        .ok_or("Dirección de dispositivo no reconocida")?
        .split('/')
        .next()
        .unwrap_or("");
    if host.is_empty() {
        return Err("Falta el dispositivo en la dirección".into());
    }
    Ok(Target::Uri(arg.to_owned()))
}

/// UDI de Solid → nodo USB. Sólo se leen `busnum` y `devnum` de un dispositivo dentro
/// de /sys/devices, así que un UDI manipulado no lleva a otra ruta.
fn usb_node(udi: &str, sys: &Path) -> Result<String, String> {
    let relative = udi
        .strip_prefix(SOLID_UDEV)
        .and_then(|path| path.strip_prefix("/sys/devices/"))
        .ok_or("Tanatl sólo abre dispositivos USB por su UDI")?
        .trim_end_matches('/');
    if relative.is_empty()
        || relative
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err("Identificador de dispositivo inválido".into());
    }
    let dir = sys.join("devices").join(relative);
    let number = |name: &str| -> Option<u16> {
        std::fs::read_to_string(dir.join(name))
            .ok()?
            .trim()
            .parse()
            .ok()
    };
    let (bus, device) = number("busnum")
        .zip(number("devnum"))
        .ok_or("El dispositivo ya no está conectado")?;
    Ok(format!("/dev/bus/usb/{bus:03}/{device:03}"))
}

fn wait_for<T>(limit: Duration, mut probe: impl FnMut() -> Option<T>) -> Option<T> {
    let until = Instant::now() + limit;
    loop {
        if let Some(found) = probe() {
            return Some(found);
        }
        if Instant::now() >= until {
            return None;
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn root_scheme(volume: &gio::Volume) -> Option<String> {
    Some(volume.activation_root()?.uri_scheme()?.to_string())
}

/// Volumen de GVfs del nodo USB. gvfs-gphoto2 deja los teléfonos MTP a gvfs-mtp;
/// si ambos lo ofrecieran, se prefiere MTP.
fn volume_for_node(node: &str) -> Option<gio::Volume> {
    gio::VolumeMonitor::get()
        .volumes()
        .into_iter()
        .filter(|volume| volume.identifier("unix-device").as_deref() == Some(node))
        .max_by_key(|volume| root_scheme(volume).as_deref() == Some("mtp"))
}

fn local_root(volume: &gio::Volume) -> Option<PathBuf> {
    volume
        .get_mount()
        .map(|mount| mount.root())
        .or_else(|| volume.activation_root())?
        .path()
        .filter(|path| path.is_dir())
}

fn gvfs_disabled() -> bool {
    std::env::var_os("GIO_USE_VFS").is_some_and(|value| value == "local")
}

/// KDE abre los teléfonos MTP con kmtpd (dentro de kiod6) cuando Dolphin los usa y los
/// retiene, incluso al reconectarlos, hasta que kiod6 termina: gvfs-mtp no puede abrirlos.
fn kde_holds_mtp() -> bool {
    let Ok(bus) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) else {
        return false;
    };
    bus.call_sync(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "NameHasOwner",
        Some(&("org.kde.kmtpd5",).to_variant()),
        glib::VariantTy::new("(b)").ok(),
        gio::DBusCallFlags::NONE,
        1000,
        gio::Cancellable::NONE,
    )
    .ok()
    .and_then(|reply| reply.get::<(bool,)>())
    .is_some_and(|(owned,)| owned)
}

fn mount_error(name: &str, mtp: bool, error: &glib::Error) -> String {
    if gvfs_disabled() {
        return "Tanatl se abrió con GIO_USE_VFS=local y no puede usar GVfs. Ciérralo y ábrelo desde su lanzador.".into();
    }
    match error.kind::<gio::IOErrorEnum>() {
        Some(gio::IOErrorEnum::TimedOut | gio::IOErrorEnum::Cancelled) => format!(
            "«{name}» no respondió. Desbloquéalo, elige «Transferir archivos» en su aviso USB y vuelve a abrirlo."
        ),
        Some(gio::IOErrorEnum::NotSupported) => {
            "Falta el módulo de GVfs para este dispositivo: instala gvfs-mtp, gvfs-gphoto2 o gvfs-afc.".into()
        }
        _ if mtp && kde_holds_mtp() => format!(
            "KDE tiene abierto «{name}» porque antes se usó con Dolphin. Cierra Dolphin, ejecuta «pkill kiod6» (o cierra sesión), desconecta el teléfono y vuelve a conectarlo."
        ),
        _ => format!(
            "No se pudo abrir «{name}» ({}). Desbloquéalo, elige «Transferir archivos» en su aviso USB y cierra otras aplicaciones que lo estén usando.",
            error.message()
        ),
    }
}

fn no_folder(name: &str) -> String {
    format!(
        "GVfs montó «{name}», pero no publicó su carpeta local. Revisa que gvfsd-fuse esté activo."
    )
}

fn mount_volume(volume: &gio::Volume) -> Result<PathBuf, String> {
    let name = volume.name().to_string();
    if let Some(path) = local_root(volume) {
        return Ok(path);
    }
    if volume.get_mount().is_none() {
        let mounted = gio_wait(MOUNT_TIMEOUT, |cancel, done| {
            volume.mount(
                gio::MountMountFlags::NONE,
                gio::MountOperation::NONE,
                Some(cancel),
                done,
            )
        });
        if let Err(error) = mounted {
            if !error.matches(gio::IOErrorEnum::AlreadyMounted) {
                let mtp = root_scheme(volume).as_deref() == Some("mtp");
                return Err(mount_error(&name, mtp, &error));
            }
        }
    }
    wait_for(SETTLE, || local_root(volume)).ok_or_else(|| no_folder(&name))
}

fn mount_uri(uri: &str) -> Result<PathBuf, String> {
    let file = gio::File::for_uri(uri);
    let local = || file.path().filter(|path| path.is_dir());
    if let Some(path) = local() {
        return Ok(path);
    }
    // Nombre para los mensajes: el host de la URI (el dispositivo).
    let name = uri
        .split_once("//")
        .and_then(|(_, rest)| rest.split('/').next())
        .unwrap_or(uri)
        .to_owned();
    let mounted = gio_wait(MOUNT_TIMEOUT, |cancel, done| {
        file.mount_enclosing_volume(
            gio::MountMountFlags::NONE,
            gio::MountOperation::NONE,
            Some(cancel),
            done,
        )
    });
    if let Err(error) = mounted {
        if !error.matches(gio::IOErrorEnum::AlreadyMounted) {
            let mtp = file.uri_scheme().as_deref() == Some("mtp");
            return Err(mount_error(&name, mtp, &error));
        }
    }
    wait_for(SETTLE, local).ok_or_else(|| no_folder(&name))
}

/// Monta el dispositivo si hace falta y devuelve su carpeta local.
pub fn open(arg: &str) -> Result<PathBuf, String> {
    match parse(arg, Path::new("/sys"))? {
        Target::Usb(node) => {
            let volume = wait_for(SETTLE, || volume_for_node(&node)).ok_or(
                "GVfs no reconoce el dispositivo. Instala gvfs-mtp (teléfonos) o gvfs-gphoto2 (cámaras) y vuelve a conectarlo.",
            )?;
            mount_volume(&volume)
        }
        Target::Uri(uri) => mount_uri(&uri),
    }
}

/// Dispositivos portátiles para el panel lateral, con la misma forma que los discos.
pub(crate) fn list() -> Vec<Value> {
    gio::VolumeMonitor::get()
        .volumes()
        .iter()
        .filter_map(|volume| {
            let root = volume.activation_root()?;
            let scheme = root.uri_scheme()?;
            if !SCHEMES.contains(&scheme.as_str()) {
                return None;
            }
            let path = local_root(volume);
            Some(json!({
                "id": format!("gvfs:{}", root.uri()),
                "name": volume.name().as_str(),
                "size": null,
                "filesystem": scheme.as_str(),
                "path": path,
                "mounted": path.is_some(),
                "portable": true,
            }))
        })
        .collect()
}

fn unmount(uri: &str) -> Result<Value, String> {
    let file = gio::File::for_uri(uri);
    let mounted = gio_wait(MOUNT_TIMEOUT, |cancel, done| {
        match file.find_enclosing_mount(Some(cancel)) {
            Ok(mount) => mount.unmount_with_operation(
                gio::MountUnmountFlags::NONE,
                gio::MountOperation::NONE,
                Some(cancel),
                done,
            ),
            Err(error) => done(Err(error)),
        }
    });
    match mounted {
        Ok(()) => Ok(json!({"ok":1,"unmounted":true})),
        Err(error) => Err(match error.kind::<gio::IOErrorEnum>() {
            Some(gio::IOErrorEnum::NotMounted | gio::IOErrorEnum::NotFound) => {
                "El dispositivo ya estaba desmontado. Actualiza la lista.".into()
            }
            Some(gio::IOErrorEnum::Busy) => {
                "El dispositivo está en uso. Cierra sus archivos abiertos y vuelve a intentar."
                    .into()
            }
            _ => format!("No se pudo desmontar el dispositivo ({}).", error.message()),
        }),
    }
}

/// Montar o desmontar desde el panel lateral (`id` = `gvfs:<URI>`).
pub(crate) fn call(method: &str, uri: &str) -> Result<Value, String> {
    if !uri.contains("://") || !is_device_uri(uri) {
        return Err("Dispositivo inválido".into());
    }
    match method {
        "deviceMount" => {
            let selected = gio::VolumeMonitor::get()
                .volumes()
                .into_iter()
                .find(|volume| {
                    volume
                        .activation_root()
                        .is_some_and(|root| root.uri() == uri)
                });
            let path = match selected {
                Some(volume) => mount_volume(&volume),
                None => mount_uri(uri),
            }?;
            Ok(json!({"ok":1,"path":path}))
        }
        "deviceUnmount" | "deviceEject" => unmount(uri),
        _ => Err("Acción de unidad inválida".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UDI: &str = "/org/kde/solid/udev/sys/devices/pci0000:00/0000:00:08.3/usb5/5-1";

    fn fake_sys() -> tempfile::TempDir {
        let sys = tempfile::tempdir().unwrap();
        let device = sys.path().join("devices/pci0000:00/0000:00:08.3/usb5/5-1");
        std::fs::create_dir_all(&device).unwrap();
        std::fs::write(device.join("busnum"), "5\n").unwrap();
        std::fs::write(device.join("devnum"), "3\n").unwrap();
        sys
    }

    #[test]
    fn recognizes_only_device_addresses() {
        assert!(is_device_uri(&format!("mtp:udi={UDI}/")));
        assert!(is_device_uri(&format!("gphoto2:udi={UDI}")));
        assert!(is_device_uri("mtp://SAMSUNG_SAMSUNG_Android_R5CX/"));
        assert!(is_device_uri("AFC://00008110-001A/"));
        assert!(!is_device_uri("afc:udi=/org/kde/solid/imobile/x"));
        assert!(!is_device_uri("mtp:/S24 FE/"));
        assert!(!is_device_uri("smb://nas/share"));
        assert!(!is_device_uri("/home/david/mtp:udi=x"));
        assert!(!is_device_uri("carpeta"));
    }

    #[test]
    fn solid_udi_maps_to_usb_node() {
        let sys = fake_sys();
        assert_eq!(
            parse(&format!("mtp:udi={UDI}/"), sys.path()),
            Ok(Target::Usb("/dev/bus/usb/005/003".into()))
        );
        assert_eq!(
            parse(&format!("gphoto2:udi={UDI}"), sys.path()),
            Ok(Target::Usb("/dev/bus/usb/005/003".into()))
        );
    }

    #[test]
    fn rejects_foreign_or_missing_devices() {
        let sys = fake_sys();
        for bad in [
            "mtp:udi=/org/kde/solid/udev/sys/devices/../../etc",
            "mtp:udi=/org/kde/solid/udev/sys/devices//x",
            "mtp:udi=/org/kde/solid/udev/sys/class/net/lo",
            "mtp:udi=/org/kde/solid/imobile/abc",
            "mtp:udi=/org/kde/solid/udev/sys/devices/pci0000:00/usb9/9-9",
            "mtp:udi=/org/kde/solid/udev/sys/devices/pci0000:00/0000:00:08.3/usb5/5-1\n",
            "mtp:///",
            "mtp:/S24/",
        ] {
            assert!(parse(bad, sys.path()).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn gvfs_uris_pass_through() {
        let sys = fake_sys();
        let uri = "gphoto2://Canon_Inc._Canon_Digital_Camera/DCIM/";
        assert_eq!(parse(uri, sys.path()), Ok(Target::Uri(uri.into())));
    }
}
