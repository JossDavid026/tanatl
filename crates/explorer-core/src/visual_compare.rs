//! Read-only two-file comparison. Text work and raster sizes are bounded before
//! producing UI data, and no user text is interpreted as markup.
use crate::{analysis::regular_file, media, quick_preview, search};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs::{File, Metadata},
    io::Read,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

const TEXT_BYTES: u64 = 256 * 1024;
const TEXT_LINES: usize = 1600;

struct Source {
    path: PathBuf,
    extension: String,
    file: File,
    metadata: Metadata,
}

impl Source {
    fn open(path: &Path) -> Result<Self, String> {
        if !path.is_absolute() {
            return Err("Selecciona archivos con rutas absolutas".into());
        }
        let canonical = path
            .canonicalize()
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let file = regular_file(&canonical).map_err(|e| format!("{}: {e}", path.display()))?;
        let metadata = file.metadata().map_err(|e| e.to_string())?;
        let extension = path
            .extension()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase();
        Ok(Self {
            path: path.to_owned(),
            extension,
            file,
            metadata,
        })
    }

    fn describe(&self) -> Value {
        let modified = self
            .metadata
            .modified()
            .ok()
            .map(|time| chrono::DateTime::<chrono::Utc>::from(time).timestamp_millis());
        json!({
            "path":self.path, "name":self.path.file_name().unwrap_or_default().to_string_lossy(),
            "extension":self.extension, "bytes":self.metadata.len(), "modifiedMs":modified,
        })
    }

    fn verify(&self) -> Result<(), String> {
        let before = &self.metadata;
        let after = self.file.metadata().map_err(|e| e.to_string())?;
        let reference = std::fs::metadata(&self.path).map_err(|e| e.to_string())?;
        if (before.len(), before.ctime(), before.ctime_nsec())
            != (after.len(), after.ctime(), after.ctime_nsec())
            || (before.dev(), before.ino()) != (reference.dev(), reference.ino())
        {
            return Err("Uno de los archivos cambió durante la comparación".into());
        }
        Ok(())
    }

    fn text(&self) -> Result<String, String> {
        let mut bytes = Vec::new();
        (&self.file)
            .take(TEXT_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        if bytes.len() as u64 > TEXT_BYTES {
            return Err("La comparación de texto admite hasta 256 KiB por archivo".into());
        }
        if bytes
            .iter()
            .any(|&byte| byte < 32 && !matches!(byte, b'\n' | b'\r' | b'\t' | 12))
        {
            return Err("Selecciona dos imágenes, dos PDF o dos archivos de texto UTF-8".into());
        }
        String::from_utf8(bytes).map_err(|_| "El archivo no contiene texto UTF-8".into())
    }

    fn image(&self, side: u32, page: u32) -> Result<Value, String> {
        let content = if self.extension == "pdf" {
            quick_preview::comparison_pdf(
                self.file.try_clone().map_err(|e| e.to_string())?,
                page,
                side,
            )?
        } else {
            media::comparison_image(&self.file, &self.extension, side)?
        };
        let mut value = self.describe();
        for key in ["imageBase64", "mime", "width", "height", "pages", "page"] {
            if let Some(field) = content.get(key) {
                value[key] = field.clone();
            }
        }
        Ok(value)
    }
}

pub fn run(
    left: &Path,
    right: &Path,
    side: u32,
    page: u32,
    cancel: &AtomicBool,
) -> Result<Value, String> {
    check(cancel)?;
    let left = Source::open(left)?;
    let right = Source::open(right)?;
    let result = if left.extension == "pdf" && right.extension == "pdf"
        || search::is_image(&left.extension) && search::is_image(&right.extension)
    {
        let first = left.image(side, page)?;
        check(cancel)?;
        let second = right.image(side, page)?;
        json!({"kind":"image","left":first,"right":second,"pdf":left.extension=="pdf"})
    } else {
        let original = left.text()?;
        check(cancel)?;
        let modified = right.text()?;
        let rows = diff(&original, &modified, cancel)?;
        json!({"kind":"text","left":left.describe(),"right":right.describe(),"rows":rows})
    };
    check(cancel)?;
    left.verify()?;
    right.verify()?;
    Ok(result)
}

#[derive(Serialize)]
struct Line<'a> {
    number: usize,
    text: &'a str,
}

#[derive(Serialize)]
struct Row<'a> {
    left: Option<Line<'a>>,
    right: Option<Line<'a>>,
    kind: &'static str,
}

fn line<'a>(lines: &[&'a str], index: usize) -> Line<'a> {
    Line {
        number: index + 1,
        text: lines[index].trim_end_matches(['\r', '\n']),
    }
}

pub(crate) fn git_text(left: &[u8], right: &[u8]) -> Result<Value, String> {
    fn text(bytes: &[u8]) -> Result<&str, String> {
        if bytes.len() as u64 > TEXT_BYTES
            || bytes
                .iter()
                .any(|b| *b < 32 && !matches!(*b, b'\t' | b'\r' | b'\n' | 12))
        {
            return Err("La comparación requiere texto de hasta 256 KiB".into());
        }
        std::str::from_utf8(bytes).map_err(|e| e.to_string())
    }
    Ok(json!({"ok":1,"rows":diff(text(left)?,text(right)?,&AtomicBool::new(false))?}))
}
fn diff<'a>(left: &'a str, right: &'a str, cancel: &AtomicBool) -> Result<Vec<Row<'a>>, String> {
    let a: Vec<_> = left.split_inclusive('\n').take(TEXT_LINES + 1).collect();
    let b: Vec<_> = right.split_inclusive('\n').take(TEXT_LINES + 1).collect();
    if a.len() > TEXT_LINES || b.len() > TEXT_LINES {
        return Err("La comparación de texto admite hasta 1 600 líneas por archivo".into());
    }
    let mut dictionary = HashMap::new();
    let mut code = |value| {
        let next = dictionary.len();
        *dictionary.entry(value).or_insert(next)
    };
    let a_ids: Vec<usize> = a.iter().copied().map(&mut code).collect();
    let b_ids: Vec<usize> = b.iter().copied().map(&mut code).collect();
    let width = b.len() + 1;
    let mut matches = vec![0_u16; (a.len() + 1) * width];
    for i in (0..a.len()).rev() {
        check(cancel)?;
        for j in (0..b.len()).rev() {
            let cell = i * width + j;
            matches[cell] = if a_ids[i] == b_ids[j] {
                1 + matches[cell + width + 1]
            } else {
                matches[cell + width].max(matches[cell + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut rows = Vec::new();
    while i < a.len() || j < b.len() {
        check(cancel)?;
        if i < a.len() && j < b.len() && a_ids[i] == b_ids[j] {
            rows.push(Row {
                left: Some(line(&a, i)),
                right: Some(line(&b, j)),
                kind: "equal",
            });
            i += 1;
            j += 1;
            continue;
        }
        let (start_i, start_j) = (i, j);
        while i < a.len() || j < b.len() {
            if i < a.len() && j < b.len() && a_ids[i] == b_ids[j] {
                break;
            }
            if j == b.len()
                || i < a.len() && matches[(i + 1) * width + j] >= matches[i * width + j + 1]
            {
                i += 1;
            } else {
                j += 1;
            }
        }
        for offset in 0..(i - start_i).max(j - start_j) {
            let left = (start_i + offset < i).then(|| line(&a, start_i + offset));
            let right = (start_j + offset < j).then(|| line(&b, start_j + offset));
            let kind = match (&left, &right) {
                (Some(_), Some(_)) => "changed",
                (Some(_), None) => "removed",
                _ => "added",
            };
            rows.push(Row { left, right, kind });
        }
    }
    Ok(rows)
}

fn check(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        Err("Comparación cancelada".into())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn aligns_additions_removals_changes_and_literal_markup() {
        let tmp = tempfile::tempdir().unwrap();
        let left = tmp.path().join("antes.txt");
        let right = tmp.path().join("después.txt");
        fs::write(&left, "Uno\nEliminar\nAncla\n<img src=x>\nFinal\n").unwrap();
        fs::write(&right, "Uno\nAncla\n<img src=y>\nFinal\nAñadir\n").unwrap();
        let result = run(&left, &right, 800, 1, &AtomicBool::new(false)).unwrap();
        let rows = result["rows"].as_array().unwrap();
        let kinds: Vec<_> = rows
            .iter()
            .map(|row| row["kind"].as_str().unwrap())
            .collect();
        assert_eq!(
            kinds,
            ["equal", "removed", "equal", "changed", "equal", "added"]
        );
        assert_eq!(rows[3]["left"]["text"], "<img src=x>");
        assert_eq!(rows[3]["right"]["number"], 3);
        assert!(diff(&"x\n".repeat(TEXT_LINES + 1), "", &AtomicBool::new(false)).is_err());
        assert!(run(&left, &right, 800, 1, &AtomicBool::new(true)).is_err());
    }

    #[test]
    fn visual_preview_preserves_alpha_and_reports_original_dimensions() {
        let tmp = tempfile::tempdir().unwrap();
        let left = tmp.path().join("uno.png");
        let right = tmp.path().join("dos.png");
        for (path, color) in [(&left, [225, 55, 30, 130]), (&right, [40, 225, 30, 255])] {
            image::RgbaImage::from_pixel(900, 300, image::Rgba(color))
                .save(path)
                .unwrap();
        }
        let report = run(&left, &right, 800, 1, &AtomicBool::new(false)).unwrap();
        assert_eq!(report["kind"], "image");
        assert_eq!(report["left"]["width"], 900);
        assert_eq!(report["left"]["height"], 300);
        assert_ne!(
            report["left"]["imageBase64"],
            report["right"]["imageBase64"]
        );
        use base64::{prelude::BASE64_STANDARD, Engine};
        let bytes = BASE64_STANDARD
            .decode(report["left"]["imageBase64"].as_str().unwrap())
            .unwrap();
        let decoded = image::load_from_memory(&bytes).unwrap().to_rgba8();
        assert_eq!(decoded.width(), 800);
        assert_eq!(decoded.get_pixel(0, 0)[3], 130);
    }
}
