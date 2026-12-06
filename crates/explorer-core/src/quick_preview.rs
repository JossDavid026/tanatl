//! Read-only, bounded previews. PDF processes see an isolated snapshot and never
//! share the original path or retain a persistent preview cache.
mod pdf;

use crate::{media, search, ExplorerCore};
use serde_json::{json, Value};
use std::{
    fs::{self, File, OpenOptions},
    io::Read,
    path::{Path, PathBuf},
};

const TEXT_BYTES: u64 = 256 * 1024;
const PDF_BYTES: u64 = 64 * 1024 * 1024;

fn open_regular(path: &Path) -> Result<File, String> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32);
    }
    let file = options
        .open(path)
        .map_err(|e| format!("No se pudo leer el archivo: {e}"))?;
    if !file.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err("La vista previa sólo admite archivos regulares.".into());
    }
    Ok(file)
}

fn text_format(path: &Path) -> bool {
    let ext = path
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase();
    matches!(
        ext.as_str(),
        "" | "txt"
            | "md"
            | "markdown"
            | "log"
            | "csv"
            | "tsv"
            | "json"
            | "jsonl"
            | "xml"
            | "html"
            | "htm"
            | "css"
            | "js"
            | "jsx"
            | "ts"
            | "tsx"
            | "rs"
            | "py"
            | "sh"
            | "bash"
            | "zsh"
            | "toml"
            | "yaml"
            | "yml"
            | "ini"
            | "conf"
            | "cfg"
            | "c"
            | "h"
            | "cpp"
            | "hpp"
            | "java"
            | "sql"
            | "svg"
            | "vue"
            | "svelte"
            | "gitignore"
    )
}

fn unsupported() -> Value {
    json!({"kind":"unsupported", "message":"Este formato no tiene vista previa. Usa «Abrir con la aplicación predeterminada» para consultarlo."})
}

fn preview_text(file: File) -> Result<Value, String> {
    let mut bytes = Vec::new();
    file.take(TEXT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("No se pudo leer el texto: {e}"))?;
    let truncated = bytes.len() as u64 > TEXT_BYTES;
    bytes.truncate(TEXT_BYTES as usize);
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes);
    if bytes
        .iter()
        .any(|b| *b == 0 || (*b < 0x20 && !matches!(*b, b'\t' | b'\n' | b'\r' | 0x0c)))
    {
        return Ok(unsupported());
    }
    let text = match std::str::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) if truncated && error.error_len().is_none() => {
            std::str::from_utf8(&bytes[..error.valid_up_to()]).map_err(|e| e.to_string())?
        }
        Err(_) => {
            return Ok(
                json!({"kind":"unsupported","message":"El archivo no contiene texto UTF-8. Usa «Abrir con la aplicación predeterminada» para elegir su codificación."}),
            )
        }
    };
    Ok(json!({"kind":"text", "content":text, "truncated":truncated, "limitBytes":TEXT_BYTES}))
}

fn preview(core: &ExplorerCore, args: &[Value]) -> Result<Value, String> {
    let raw = args
        .first()
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty() && !p.contains('\0'))
        .ok_or("Selecciona un archivo válido para la vista previa.")?;
    if !Path::new(raw).is_absolute() {
        return Err("La vista previa necesita una ruta absoluta.".into());
    }
    let path: PathBuf =
        fs::canonicalize(raw).map_err(|e| format!("El archivo ya no está disponible: {e}"))?;
    let file = open_regular(&path)?;
    let metadata = file.metadata().map_err(|e| e.to_string())?;
    let extension = path
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase();
    let mut result = if crate::files::VIDEOS.contains(&extension.as_str()) {
        json!({"kind":"video"})
    } else if extension == "pdf" {
        let _permit =
            core.resources
                .acquire(crate::performance::Priority::Interactive, &[&path], None)?;
        if metadata.len() > PDF_BYTES {
            return Err("El PDF supera el límite de vista previa (64 MiB). Ábrelo con la aplicación predeterminada.".into());
        }
        let page = match args.get(1).and_then(|v| v.get("page")) {
            None => 1,
            Some(page) => page
                .as_u64()
                .filter(|n| *n >= 1 && *n <= u32::MAX as u64)
                .ok_or("El número de página no es válido.")? as u32,
        };
        pdf::preview(file, page)?
    } else if search::is_image(&extension) {
        drop(file);
        let image = media::call(core, "imageBytes", &[json!(path)])
            .ok_or("No se encontró el lector de imágenes.")?
            .map_err(|error| {
                format!("No se pudo generar la vista previa de esta imagen: {error}")
            })?;
        json!({"kind":"image", "imageBase64":image["base64"], "mime":image["mime"]})
    } else if text_format(&path) {
        preview_text(file)?
    } else {
        unsupported()
    };
    result["name"] = json!(Path::new(raw)
        .file_name()
        .unwrap_or_default()
        .to_string_lossy());
    result["path"] = json!(raw);
    result["bytes"] = json!(metadata.len());
    result["ok"] = json!(1);
    Ok(result)
}

pub(crate) fn comparison_pdf(file: File, page: u32, side: u32) -> Result<Value, String> {
    if file.metadata().map_err(|e| e.to_string())?.len() > PDF_BYTES {
        return Err("El PDF supera los 64 MiB de la vista previa".into());
    }
    pdf::preview_at(file, page, side.min(1024))
}

pub fn call(core: &ExplorerCore, method: &str, args: &[Value]) -> Option<Result<Value, String>> {
    (method == "quickPreview").then(|| preview(core, args))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn core(root: &Path) -> ExplorerCore {
        ExplorerCore::with_dirs(root.into(), root.join("config"), root.join("cache")).unwrap()
    }
    #[test]
    fn text_is_inert_bounded_and_preserves_utf8_boundaries() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("<script>&' archivo.txt");
        fs::write(&path, "<script>alert('texto')</script>").unwrap();
        let app = core(temp.path());
        let result = preview(&app, &[json!(path)]).unwrap();
        assert_eq!(result["content"], "<script>alert('texto')</script>");
        assert_eq!(result["truncated"], false);
        let mut bytes = vec![b'x'; TEXT_BYTES as usize - 1];
        bytes.extend("ñ más".as_bytes());
        fs::write(&path, bytes).unwrap();
        let result = preview(&app, &[json!(path)]).unwrap();
        assert_eq!(result["truncated"], true);
        assert_eq!(
            result["content"].as_str().unwrap().len(),
            TEXT_BYTES as usize - 1
        );
    }
    #[test]
    fn binary_nonregular_and_invalid_arguments_are_rejected() {
        let temp = tempfile::tempdir().unwrap();
        let app = core(temp.path());
        let path = temp.path().join("binary.txt");
        fs::write(&path, b"hello\0world").unwrap();
        assert_eq!(
            preview(&app, &[json!(path)]).unwrap()["kind"],
            "unsupported"
        );
        fs::write(&path, [0xff, 0xfe]).unwrap();
        assert_eq!(
            preview(&app, &[json!(path)]).unwrap()["kind"],
            "unsupported"
        );
        assert!(preview(&app, &[json!(temp.path())]).is_err());
        assert!(preview(&app, &[json!("relative.txt")]).is_err());
        assert!(preview(&app, &[json!("/tmp/a\0b")]).is_err());
        assert!(call(&app, "somethingElse", &[]).is_none());
    }
    #[test]
    fn existing_bounded_image_decoder_is_used() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("preview.png");
        image::RgbImage::new(16, 8).save(&path).unwrap();
        let result = preview(&core(temp.path()), &[json!(path)]).unwrap();
        assert_eq!(result["kind"], "image");
        assert_eq!(result["mime"], "image/jpeg");
        assert!(result["imageBase64"].as_str().unwrap().len() > 32);
    }

    #[test]
    fn oversized_pdf_and_invalid_pages_fail_before_rendering() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("large.pdf");
        File::create(&path).unwrap().set_len(PDF_BYTES + 1).unwrap();
        let app = core(temp.path());
        assert!(preview(&app, &[json!(path)])
            .unwrap_err()
            .contains("64 MiB"));
        fs::write(&path, b"%PDF-1.4\n").unwrap();
        for page in [json!(0), json!(-1), json!(1.5), json!("1")] {
            assert!(preview(&app, &[json!(path), json!({"page":page})])
                .unwrap_err()
                .contains("número de página"));
        }
    }

    #[cfg(unix)]
    #[test]
    fn named_pipes_are_rejected_without_waiting_for_a_writer() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("pipe.txt");
        assert!(std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .unwrap()
            .success());
        let start = std::time::Instant::now();
        let error = preview(&core(temp.path()), &[json!(path)]).unwrap_err();
        assert!(error.contains("archivos regulares"));
        assert!(start.elapsed() < std::time::Duration::from_secs(1));
    }
}
