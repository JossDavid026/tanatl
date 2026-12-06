use super::PDF_BYTES;
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    process::{Command, Stdio},
    sync::Mutex,
    time::{Duration, Instant},
};

static PDF_PROCESS: Mutex<()> = Mutex::new(());
const OUTPUT_BYTES: u64 = 16 * 1024 * 1024;
const DIAGNOSTIC_BYTES: u64 = 64 * 1024;

fn run(mut command: Command, limit: u64, timeout: Duration) -> Result<Vec<u8>, String> {
    let mut output = tempfile::tempfile().map_err(|e| e.to_string())?;
    let mut diagnostic = tempfile::tempfile().map_err(|e| e.to_string())?;
    command
        .stdin(Stdio::null())
        .stderr(diagnostic.try_clone().map_err(|e| e.to_string())?)
        .stdout(output.try_clone().map_err(|e| e.to_string())?);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Resource-limit syscalls are async-signal-safe between fork and exec.
        unsafe {
            command.pre_exec(move || {
                use rustix::process::{setrlimit, Resource, Rlimit};
                for (resource, value) in [
                    (Resource::As, 512 * 1024 * 1024),
                    (Resource::Fsize, limit),
                    (Resource::Cpu, 8),
                    (Resource::Core, 0),
                ] {
                    setrlimit(
                        resource,
                        Rlimit {
                            current: Some(value),
                            maximum: Some(value),
                        },
                    )?;
                }
                Ok(())
            });
        }
    }
    let mut child = command.spawn().map_err(|error| format!("No se pudo iniciar el lector PDF. Instala Poppler (pdfinfo y pdftoppm) o abre el archivo con la aplicación predeterminada: {error}"))?;
    let started = Instant::now();
    let result = loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                break if status.success() {
                    Ok(())
                } else {
                    Err(format!("No se pudo leer este PDF. Puede estar protegido, dañado o superar los límites de vista previa ({status})."))
                }
            }
            Err(error) => break Err(format!("No se pudo consultar el lector PDF: {error}")),
            Ok(None) => {}
        }
        if started.elapsed() >= timeout {
            break Err("El PDF tardó demasiado en generar la vista previa. Ábrelo con la aplicación predeterminada.".into());
        }
        if output.metadata().map(|m| m.len() > limit).unwrap_or(true)
            || diagnostic
                .metadata()
                .map(|m| m.len() > DIAGNOSTIC_BYTES)
                .unwrap_or(true)
        {
            break Err("La vista previa PDF supera el límite de salida.".into());
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    if let Err(error) = result {
        diagnostic
            .seek(SeekFrom::Start(0))
            .map_err(|e| e.to_string())?;
        let mut details = Vec::new();
        diagnostic
            .take(4096)
            .read_to_end(&mut details)
            .map_err(|e| e.to_string())?;
        let details = String::from_utf8_lossy(&details);
        return Err(if details.trim().is_empty() {
            error
        } else {
            format!("{error}\n{}", details.trim())
        });
    }
    output.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    output
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.is_empty() || bytes.len() as u64 > limit {
        return Err("El lector PDF devolvió una salida no válida.".into());
    }
    Ok(bytes)
}

fn page_count(output: &[u8]) -> Result<u32, String> {
    std::str::from_utf8(output)
        .ok()
        .and_then(|text| {
            text.lines().find_map(|line| {
                line.strip_prefix("Pages:")
                    .and_then(|value| value.trim().parse::<u32>().ok())
            })
        })
        .filter(|n| *n > 0)
        .ok_or_else(|| "No se pudo determinar el número de páginas del PDF.".into())
}

pub(super) fn preview(file: File, page: u32) -> Result<Value, String> {
    preview_at(file, page, 1600)
}

pub(super) fn preview_at(mut file: File, page: u32, side: u32) -> Result<Value, String> {
    let _budget = PDF_PROCESS.try_lock().map_err(|_| {
        "Ya se está generando otra vista previa PDF. Inténtalo de nuevo en unos segundos."
            .to_string()
    })?;
    let folder = tempfile::tempdir().map_err(|e| e.to_string())?;
    let snapshot = folder.path().join("document.pdf");
    let mut bytes = Vec::new();
    file.by_ref()
        .take(PDF_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("No se pudo leer el PDF: {e}"))?;
    if bytes.len() as u64 > PDF_BYTES {
        return Err("El PDF supera el límite de vista previa (64 MiB).".into());
    }
    if !bytes.starts_with(b"%PDF-") {
        return Err("El archivo no tiene una cabecera PDF válida.".into());
    }
    std::fs::write(&snapshot, bytes).map_err(|e| e.to_string())?;
    let mut probe = Command::new("pdfinfo");
    probe.env("LC_ALL", "C").arg(&snapshot);
    let pages = page_count(&run(probe, 64 * 1024, Duration::from_secs(4))?)?;
    if page > pages {
        return Err(format!("El PDF sólo tiene {pages} páginas."));
    }
    let mut render = Command::new("pdftoppm");
    render
        .env("LC_ALL", "C")
        .args([
            "-f",
            &page.to_string(),
            "-l",
            &page.to_string(),
            "-singlefile",
            "-scale-to",
            &side.to_string(),
            "-png",
        ])
        .arg(&snapshot);
    let image = run(render, OUTPUT_BYTES, Duration::from_secs(8))?;
    // Validate the fixed PNG header/dimensions before passing bytes to WebKit.
    if image.len() < 24 || !image.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err("El lector PDF no produjo una imagen válida.".into());
    }
    let width = u32::from_be_bytes(image[16..20].try_into().unwrap());
    let height = u32::from_be_bytes(image[20..24].try_into().unwrap());
    if width == 0 || height == 0 || width > 1600 || height > 1600 {
        return Err("La página PDF supera el límite de dimensiones.".into());
    }
    Ok(
        json!({"kind":"pdf", "imageBase64":STANDARD.encode(image), "mime":"image/png", "page":page, "pages":pages, "width":width, "height":height}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quick_preview::open_regular;
    fn fixture() -> Vec<u8> {
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 72 144] >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 144 72] >>",
        ];
        let mut content = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (i, object) in objects.iter().enumerate() {
            offsets.push(content.len());
            content.extend(format!("{} 0 obj\n{}\nendobj\n", i + 1, object).as_bytes());
        }
        let xref = content.len();
        content.extend(b"xref\n0 5\n0000000000 65535 f \n");
        for offset in offsets {
            content.extend(format!("{offset:010} 00000 n \n").as_bytes());
        }
        content.extend(
            format!("trailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes(),
        );
        content
    }
    #[test]
    fn renders_requested_page_and_rejects_out_of_range_or_bad_pdf() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("nombre ; $(touch no).pdf");
        std::fs::write(&path, fixture()).unwrap();
        let result = preview(open_regular(&path).unwrap(), 2).unwrap();
        assert_eq!(result["pages"], 2);
        assert_eq!(result["page"], 2);
        assert!(result["width"].as_u64() > result["height"].as_u64());
        assert!(preview(open_regular(&path).unwrap(), 3)
            .unwrap_err()
            .contains("2 páginas"));
        std::fs::write(&path, b"bad pdf").unwrap();
        assert!(preview(open_regular(&path).unwrap(), 1).is_err());
    }
    #[test]
    fn process_deadline_and_output_cap_are_enforced() {
        let mut sleepy = Command::new("sleep");
        sleepy.arg("2");
        let start = Instant::now();
        assert!(run(sleepy, 1024, Duration::from_millis(30))
            .unwrap_err()
            .contains("tardó demasiado"));
        assert!(start.elapsed() < Duration::from_secs(1));
        let mut noisy = Command::new("head");
        noisy.args(["-c", "2000000", "/dev/zero"]);
        assert!(run(noisy, 1024, Duration::from_secs(2)).is_err());
        assert_eq!(page_count(b"Pages: 12\n").unwrap(), 12);
        assert!(page_count(b"Pages: 0\n").is_err());
    }
}
