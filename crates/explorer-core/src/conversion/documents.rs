use super::{
    codecs::{self, Limits, OUTPUT},
    program, Format,
};
use std::{
    fs::{self, File},
    io::Read,
    os::{fd::AsRawFd, unix::process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
    time::Duration,
};

const MAX_OUTPUT: u64 = 128 << 20;
// Calc mapped 4.4 GiB of read-only fonts on IdeapadS81. RLIMIT_DATA
// separately caps allocations even when those file mappings are present.
const OFFICE_MAPPING_MIB: usize = 5120;
const CONFIG: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<oor:items xmlns:oor="http://openoffice.org/2001/registry">
<item oor:path="/org.openoffice.Office.Common/Security/Scripting"><prop oor:name="DisableMacrosExecution" oor:op="fuse"><value>true</value></prop></item>
<item oor:path="/org.openoffice.Office.Common/Security/Scripting"><prop oor:name="MacroSecurityLevel" oor:op="fuse"><value>3</value></prop></item>
</oor:items>"#;

// Only an installation tree can be exposed in the sandbox. Distribution
// launchers may be symlinks or wrappers around the system installation.
pub(super) fn installation() -> Option<PathBuf> {
    let from_path = ["libreoffice", "soffice"]
        .into_iter()
        .filter_map(program)
        .filter_map(|p| p.canonicalize().ok())
        .filter_map(|p| Some(p.parent()?.parent()?.to_owned()));
    from_path
        .chain([
            PathBuf::from("/usr/lib/libreoffice"),
            PathBuf::from("/usr/lib64/libreoffice"),
        ])
        .find(|p| {
            p.join("program/soffice.bin").is_file()
                && p.join("program/soffice").is_file()
                && p.join("share/registry").is_dir()
        })
}

#[cfg(test)]
pub(super) fn available() -> bool {
    program("bwrap").is_some() && installation().is_some()
}

// This exact development build can exhaust its address space in Calc while
// restoring a sheet view, even when the source contains only one cell.
pub(super) fn calc_limitation(office: &Path) -> Option<&'static str> {
    let mut version = String::new();
    File::open(office.join("program/versionrc"))
        .ok()?
        .take(8192)
        .read_to_string(&mut version)
        .ok()?;
    version.lines().any(|line| line.trim() == "buildid=2c87e51eeaa2b413ff4ae097b2705eea1995d8e5").then_some(
        "Esta compilación alfa de LibreOffice falla al abrir hojas de cálculo. Usa una versión estable para convertir ODS o XLSX."
    )
}

pub(super) fn validate_package(input: &File, ext: &str) -> Result<(), String> {
    let mut archive =
        zip::ZipArchive::new(input).map_err(|_| "El documento no es un paquete ZIP válido")?;
    if archive.len() > 12000 {
        return Err("El documento contiene demasiadas entradas".into());
    }
    let mut total = 0u64;
    for i in 0..archive.len() {
        let entry = archive
            .by_index_raw(i)
            .map_err(|_| "Entrada de documento ilegible")?;
        total = total.saturating_add(entry.size());
        if total > 256 << 20 {
            return Err("El documento supera el límite descomprimido".into());
        }
        let name = entry
            .name()
            .map_err(|_| "Nombre de entrada no válido")?
            .to_ascii_lowercase();
        if entry.enclosed_name().is_none()
            || name.starts_with("basic/")
            || name.starts_with("scripts/")
            || name.contains("vbaproject")
        {
            return Err("Documento con scripts, macros o rutas no admitidas".into());
        }
    }
    let required = match ext {
        "docx" => "word/document.xml",
        "xlsx" => "xl/workbook.xml",
        "pptx" => "ppt/presentation.xml",
        _ => "content.xml",
    };
    if archive.index_for_name(required).is_none() {
        return Err("El contenido no corresponde al tipo de documento".into());
    }
    Ok(())
}

pub(super) fn convert(
    format: Format,
    source: &Path,
    input: &File,
    stage: &Path,
    cancel: &AtomicBool,
    limits: Limits,
) -> Result<(), String> {
    let ext = codecs::extension(source);
    let filter = match (ext.as_str(), format) {
        ("docx" | "odt", Format::Pdf) => "pdf:writer_pdf_Export",
        ("xlsx" | "ods", Format::Pdf) => "pdf:calc_pdf_Export",
        ("pptx" | "odp", Format::Pdf) => "pdf:impress_pdf_Export",
        ("docx", Format::Odt) => "odt:writer8",
        ("odt", Format::Docx) => "docx:Office Open XML Text",
        _ => return Err("Combinación de documento y destino no admitida".into()),
    };
    validate_package(input, &ext)?;
    let office = installation()
        .ok_or("Falta una instalación de LibreOffice compatible con el aislamiento")?;
    if matches!(ext.as_str(), "ods" | "xlsx") {
        if let Some(reason) = calc_limitation(&office) {
            return Err(reason.into());
        }
    }
    let mut cmd = Command::new(program("bwrap").ok_or("Falta bubblewrap para aislar LibreOffice")?);
    cmd.env_clear()
        .stdin(
            File::open(format!("/proc/self/fd/{}", input.as_raw_fd()))
                .map_err(|e| e.to_string())?,
        )
        .stdout(File::create_new(stage.join(OUTPUT)).map_err(|e| e.to_string())?);
    cmd.args([
        "--unshare-all",
        "--die-with-parent",
        "--new-session",
        "--cap-drop",
        "ALL",
        "--ro-bind",
        "/usr",
        "/usr",
    ]);
    for path in ["/bin", "/lib", "/lib64", "/etc/fonts", "/etc/ld.so.cache"] {
        if Path::new(path).exists() {
            cmd.args(["--ro-bind", path, path]);
        }
    }
    let source = format!("/input.{ext}");
    // Only stdin enters the sandbox and only stdout can become a published file.
    // LibreOffice and its helpers have no writable host mount or session bus.
    const EXPORT: &str = r#"mkdir -p /tmp/profile/user /tmp/out
printf '%s' "$4" > /tmp/profile/user/registrymodifications.xcu
/office/program/soffice -env:UserInstallation=file:///tmp/profile --headless --norestore --nologo --nodefault --convert-to "$1" --outdir /tmp/out "$2" >&2
test -f "$3" && test ! -L "$3" && test -s "$3" || exit 1
exec cat -- "$3""#;
    let output = format!("/tmp/out/input.{}", format.extension());
    cmd.arg("--ro-bind").arg(office).arg("/office");
    cmd.args([
        "--ro-bind-data",
        "0",
        &source,
        "--proc",
        "/proc",
        "--dev",
        "/dev",
    ]);
    cmd.args([
        "--size",
        "268435456",
        "--tmpfs",
        "/tmp",
        "--remount-ro",
        "/",
        "--chdir",
        "/tmp",
    ]);
    for (key, value) in [
        ("PATH", "/usr/bin:/bin"),
        ("HOME", "/tmp"),
        ("SAL_USE_VCLPLUGIN", "svp"),
        ("MAX_CONCURRENCY", "1"),
        ("MALLOC_ARENA_MAX", "2"),
        ("SAL_DISABLE_OPENCL", "1"),
        ("OMP_NUM_THREADS", "1"),
        ("SAL_DISABLESKIA", "1"),
    ] {
        cmd.args(["--setenv", key, value]);
    }
    cmd.args([
        "--", "/bin/sh", "-ec", EXPORT, "tanatl", filter, &source, &output, CONFIG,
    ]);
    // Some office components create worker pools independently of MAX_CONCURRENCY.
    // Give the isolated office process one CPU from the caller's existing affinity.
    use rustix::thread::{sched_getaffinity, sched_setaffinity, CpuSet};
    let allowed = sched_getaffinity(None).map_err(|e| e.to_string())?;
    let cpu = (0..CpuSet::MAX_CPU)
        .find(|i| allowed.is_set(*i))
        .ok_or("Sin CPU disponible")?;
    let mut cpu_set = CpuSet::new();
    cpu_set.set(cpu);
    unsafe {
        cmd.pre_exec(move || {
            use rustix::process::{setrlimit, Resource, Rlimit};
            let bytes = Some((limits.memory_mib as u64) << 20);
            setrlimit(
                Resource::Data,
                Rlimit {
                    current: bytes,
                    maximum: bytes,
                },
            )?;
            sched_setaffinity(None, &cpu_set).map_err(Into::into)
        });
    }
    codecs::run(
        &mut cmd,
        cancel,
        Duration::from_secs(90),
        MAX_OUTPUT,
        Limits {
            memory_mib: limits.memory_mib + OFFICE_MAPPING_MIB,
            ..limits
        },
        || {},
    )?;
    let output = stage.join(OUTPUT);
    let size = fs::metadata(output).map_err(|e| e.to_string())?.len();
    if size == 0 || size > MAX_OUTPUT {
        return Err("LibreOffice no produjo un documento válido".into());
    }
    Ok(())
}
