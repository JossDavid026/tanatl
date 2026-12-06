//! Explicit conversions publish each finished file without overwriting. A
//! batch keeps the outputs it already published if a later item fails.
mod codecs;
pub(crate) use codecs::audio_tags;
mod documents;
mod hardware;
#[cfg(test)]
mod verification;

use crate::performance::Resources;
use codecs::Limits;

use rustix::{
    fs::{renameat_with, RenameFlags},
    io::Errno,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    fs::{self, File},
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Format {
    Png,
    Jpeg,
    Webp,
    Avif,
    Tiff,
    Mp3,
    Flac,
    Wav,
    Ogg,
    Opus,
    Aac,
    Mp4,
    Mkv,
    Webm,
    Pdf,
    Docx,
    Odt,
}

impl Format {
    fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Webp => "webp",
            Self::Avif => "avif",
            Self::Tiff => "tiff",
            Self::Mp3 => "mp3",
            Self::Flac => "flac",
            Self::Wav => "wav",
            Self::Ogg => "ogg",
            Self::Opus => "opus",
            Self::Aac => "aac",
            Self::Mp4 => "mp4",
            Self::Mkv => "mkv",
            Self::Webm => "webm",
            Self::Pdf => "pdf",
            Self::Docx => "docx",
            Self::Odt => "odt",
        }
    }

    fn image(self) -> bool {
        matches!(
            self,
            Self::Png | Self::Jpeg | Self::Webp | Self::Avif | Self::Tiff
        )
    }

    fn document(self) -> bool {
        matches!(self, Self::Pdf | Self::Docx | Self::Odt)
    }

    fn video(self) -> bool {
        matches!(self, Self::Mp4 | Self::Mkv | Self::Webm)
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Conflict {
    KeepBoth,
    Skip,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Request {
    sources: Vec<PathBuf>,
    destination: PathBuf,
    format: Format,
    conflict: Conflict,
    max_dimension: Option<u32>,
    quality: u8,
    bitrate_kbps: Option<u32>,
    engine: Option<String>,
    video_codec: Option<String>,
}

impl Request {
    fn codec(&self) -> &str {
        self.video_codec
            .as_deref()
            .unwrap_or(if self.format == Format::Webm {
                "vp9"
            } else {
                "h264"
            })
    }
    pub fn validate(&self) -> Result<(), String> {
        if self.sources.is_empty() || self.sources.len() > 100 {
            return Err("Selecciona de 1 a 100 archivos para convertir".into());
        }
        if !self.destination.is_absolute()
            || self
                .sources
                .iter()
                .any(|path| !path.is_absolute() || path.file_stem().is_none())
        {
            return Err("La conversión necesita rutas absolutas de archivos y destino".into());
        }
        if !(1..=100).contains(&self.quality)
            || self
                .max_dimension
                .is_some_and(|n| !(64..=8192).contains(&n))
        {
            return Err("Selecciona calidad de 1 a 100 y un límite de 64 a 8192 píxeles".into());
        }
        if self.video_codec.is_some()
            && !matches!(
                (self.format, self.codec()),
                (Format::Mp4 | Format::Mkv, "h264") | (Format::Webm | Format::Mkv, "vp9")
            )
        {
            return Err("Códec incompatible con el contenedor".into());
        }
        if let Some(rate) = self.bitrate_kbps {
            let valid = if self.format.video() {
                (64..=80000).contains(&rate)
            } else {
                matches!(
                    self.format,
                    Format::Mp3 | Format::Ogg | Format::Opus | Format::Aac
                ) && (32..=320).contains(&rate)
            };
            if !valid {
                return Err("Bitrate incompatible con el formato seleccionado".into());
            }
        }
        if self
            .engine
            .as_ref()
            .is_some_and(|id| id != "cpu" && (!self.format.video() || id.len() > 100))
        {
            return Err("Motor incompatible con la salida".into());
        }
        Ok(())
    }

    pub fn paths(&self) -> Vec<&Path> {
        self.sources
            .iter()
            .map(PathBuf::as_path)
            .chain([self.destination.as_path()])
            .collect()
    }

    pub fn destination(&self) -> &Path {
        &self.destination
    }
}

pub fn capabilities() -> Value {
    let office = documents::installation().filter(|_| program("bwrap").is_some());
    json!({"ok":1,"images":program("magick").is_some(),"audioVideo":program("ffmpeg").is_some(),
        "documents":office.is_some(),"spreadsheetLimitation":office.as_deref().and_then(documents::calc_limitation)})
}

pub fn video_engines(resources: &Resources) -> Value {
    let budget = resources.budget();
    let caps = hardware::capabilities(budget);
    json!({"allowed":budget.hardware_encoding,"preferHardware":budget.encoder_threads > 1,"engines":caps.engines,"cpu":caps.cpu})
}

fn program(name: &str) -> Option<PathBuf> {
    gio::glib::find_program_in_path(name)
}

#[derive(Default, Serialize)]
pub struct Report {
    pub outputs: Vec<PathBuf>,
    pub skipped: Vec<PathBuf>,
    pub errors: Vec<ItemError>,
    pub cancelled: bool,
}

#[derive(Serialize)]
pub struct ItemError {
    path: PathBuf,
    pub message: String,
}

pub fn run(
    request: &Request,
    cancel: &AtomicBool,
    progress: impl FnMut(usize, usize, Option<u8>),
) -> Result<Report, String> {
    static RESOURCES: std::sync::OnceLock<Resources> = std::sync::OnceLock::new();
    run_managed(
        request,
        RESOURCES.get_or_init(Resources::default),
        cancel,
        progress,
    )
}

/// Discard the encoded frame. A probe does not create an output or open the destination.
pub fn check_selection(
    request: &Request,
    resources: &Resources,
    cancel: &AtomicBool,
    mut progress: impl FnMut(usize, usize),
) -> Result<Value, String> {
    request.validate()?;
    let budget = resources.budget();
    let id = request.engine.as_deref().ok_or("Falta el codificador")?;
    let gpu = hardware::resolve(id, request.codec(), budget)?;
    let total = request.sources.len();
    for (index, source) in request.sources.iter().enumerate() {
        let permit = resources.acquire_converter(&[source], cancel, Some(gpu.device.clone()))?;
        progress(index, total);
        if !permit.budget.hardware_encoding {
            return Err("El perfil ya no permite usar la GPU".into());
        }
        if let Err(reason) =
            codecs::check_engine(request, source, cancel, Limits::from(permit.budget), &gpu)
        {
            if cancel.load(Ordering::Relaxed) {
                return Err("Comprobación cancelada".into());
            }
            return Ok(json!({"ok":1,"compatible":false,"path":source,"reason":reason}));
        }
        progress(index + 1, total);
    }
    Ok(json!({"ok":1,"compatible":true}))
}
pub fn run_managed(
    request: &Request,
    resources: &Resources,
    cancel: &AtomicBool,
    mut progress: impl FnMut(usize, usize, Option<u8>),
) -> Result<Report, String> {
    request.validate()?;
    if cancel.load(Ordering::Relaxed) {
        return Ok(Report {
            cancelled: true,
            ..Default::default()
        });
    }
    let budget = resources.budget();
    let gpu = match request.engine.as_deref() {
        Some(id) if id != "cpu" && budget.hardware_encoding => {
            Some(hardware::resolve(id, request.codec(), budget)?)
        }
        Some(id) if id != "cpu" => return Err("El perfil de rendimiento deshabilita la GPU".into()),
        _ => None,
    };
    let codec = if request.format.document() {
        "bwrap"
    } else if request.format.image() {
        "magick"
    } else {
        "ffmpeg"
    };
    let executable = program(codec)
        .ok_or_else(|| format!("Falta {codec} para convertir al formato seleccionado"))?;
    let destination = request
        .destination
        .canonicalize()
        .map_err(|error| format!("El destino no está disponible: {error}"))?;
    let folder = crate::search::open_directory(&destination)
        .map_err(|error| format!("No se pudo abrir la carpeta de destino: {error}"))?;
    let mut seen = HashSet::new();
    let sources: Vec<_> = request
        .sources
        .iter()
        .filter(|path| seen.insert(*path))
        .collect();
    let total = sources.len();
    let mut report = Report::default();
    for (done, source) in sources.into_iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            report.cancelled = true;
            break;
        }
        let exclusive = gpu
            .as_ref()
            .map(|engine| engine.device.clone())
            .or_else(|| request.format.document().then(|| "libreoffice".to_owned()));
        let permit = match resources.acquire_converter(&[source, &destination], cancel, exclusive) {
            Ok(permit) => permit,
            Err(_) if cancel.load(Ordering::Relaxed) => {
                report.cancelled = true;
                break;
            }
            Err(message) => {
                report.errors.push(ItemError {
                    path: source.clone(),
                    message,
                });
                break;
            }
        };
        progress(done, total, None);
        let limits = Limits::from(permit.budget);
        let result = convert_one(
            request,
            &executable,
            limits,
            gpu.as_ref(),
            source,
            &destination,
            &folder,
            cancel,
            |percent| progress(done, total, Some(percent)),
        );
        match result {
            Ok(Some(path)) => report.outputs.push(path),
            Ok(None) => report.skipped.push(source.clone()),
            Err(_) if cancel.load(Ordering::Relaxed) => {
                report.cancelled = true;
                break;
            }
            Err(message) => report.errors.push(ItemError {
                path: source.clone(),
                message,
            }),
        }
        progress(done + 1, total, None);
    }
    Ok(report)
}

#[allow(clippy::too_many_arguments)]
fn convert_one(
    request: &Request,
    executable: &Path,
    limits: Limits,
    gpu: Option<&hardware::Engine>,
    source: &Path,
    destination: &Path,
    folder: &File,
    cancel: &AtomicBool,
    progress: impl FnMut(u8),
) -> Result<Option<PathBuf>, String> {
    let first = output_name(source, request.format, 1)?;
    let base = PathBuf::from(format!("/proc/self/fd/{}", folder.as_raw_fd()));
    if matches!(request.conflict, Conflict::Skip) {
        match fs::symlink_metadata(base.join(&first)) {
            Ok(_) => return Ok(None),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    let input = crate::analysis::regular_file(source)
        .map_err(|error| format!("No se pudo abrir el archivo de origen: {error}"))?;
    let before = input.metadata().map_err(|e| e.to_string())?;
    let limit = if request.format.document() {
        64_u64 << 20
    } else if request.format.image() {
        256_u64 << 20
    } else {
        64_u64 << 30
    };
    if before.len() == 0 || before.len() > limit {
        return Err("El archivo está vacío o supera el límite de lectura del conversor".into());
    }
    let stage = tempfile::Builder::new()
        .prefix(".tanatl-conversion-")
        .tempdir_in(&base)
        .map_err(|error| format!("No se pudo crear un temporal en el destino: {error}"))?;
    let temporary = stage.path().join(codecs::OUTPUT);
    if gpu.is_some() && !limits.hardware {
        return Err("El perfil de rendimiento deshabilita la GPU".into());
    }
    if request.format.document() {
        documents::convert(request.format, source, &input, stage.path(), cancel, limits)?;
    } else if request.format.image() {
        codecs::image(
            request, executable, source, &input, &temporary, cancel, limits,
        )?;
    } else {
        // Use the parent PID in cwd. FFmpeg gets a fixed output name, even
        // when the selected destination contains metacharacters.
        let cwd = PathBuf::from(format!(
            "/proc/{}/fd/{}",
            std::process::id(),
            folder.as_raw_fd()
        ))
        .join(
            stage
                .path()
                .file_name()
                .ok_or("Nombre de temporal inválido")?,
        );
        codecs::media(
            request, executable, source, &input, &cwd, cancel, limits, gpu, progress,
        )?;
    }
    let after = input.metadata().map_err(|e| e.to_string())?;
    if (
        before.len(),
        before.mtime(),
        before.mtime_nsec(),
        before.ctime(),
        before.ctime_nsec(),
    ) != (
        after.len(),
        after.mtime(),
        after.mtime_nsec(),
        after.ctime(),
        after.ctime_nsec(),
    ) {
        return Err("El original cambió durante la conversión. Vuelve a intentarlo.".into());
    }
    let output = crate::analysis::regular_file(&temporary)
        .map_err(|_| "El conversor no dejó un archivo válido")?;
    if output.metadata().map_err(|error| error.to_string())?.len() == 0 {
        return Err("El conversor produjo un archivo vacío".into());
    }
    output
        .sync_all()
        .map_err(|error| format!("No se pudo guardar la salida: {error}"))?;
    let stage_fd = crate::search::open_directory(stage.path()).map_err(|e| e.to_string())?;
    let current = fs::metadata(destination).map_err(|error| error.to_string())?;
    let original = folder.metadata().map_err(|error| error.to_string())?;
    if (current.dev(), current.ino()) != (original.dev(), original.ino()) {
        return Err("La carpeta de destino cambió de ubicación".into());
    }
    for attempt in 1..=1000 {
        if cancel.load(Ordering::Relaxed) {
            return Err("Conversión cancelada".into());
        }
        let name = output_name(source, request.format, attempt)?;
        match renameat_with(
            &stage_fd,
            codecs::OUTPUT,
            folder,
            name.as_str(),
            RenameFlags::NOREPLACE,
        ) {
            Ok(()) => return Ok(Some(destination.join(name))),
            Err(Errno::EXIST) if matches!(request.conflict, Conflict::Skip) => return Ok(None),
            Err(Errno::EXIST) => {}
            Err(error) => {
                return Err(format!(
                    "No se pudo publicar el resultado sin reemplazar archivos: {error}"
                ))
            }
        }
    }
    Err("No se encontró un nombre disponible para el resultado".into())
}

fn output_name(source: &Path, format: Format, attempt: usize) -> Result<String, String> {
    let name = source
        .file_stem()
        .and_then(|name| name.to_str())
        .ok_or("El nombre del original no es UTF-8")?;
    let mut end = name.len().min(225);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    let suffix = if attempt == 1 {
        String::new()
    } else {
        format!(" ({attempt})")
    };
    Ok(format!("{}{suffix}.{}", &name[..end], format.extension()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageFormat, Rgba, RgbaImage};
    use std::{ffi::OsStr, process::Command};

    fn request(paths: &[&Path], destination: &Path, format: &str, conflict: &str) -> Request {
        serde_json::from_value(json!({
            "sources":paths,"destination":destination,"format":format,"conflict":conflict,
            "maxDimension":64,"quality":80,
        }))
        .unwrap()
    }

    #[test]
    fn real_image_codecs_preserve_original_and_publish_new_names() {
        if program("magick").is_none() {
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let output = root.path().join("carpeta [x] % fotos");
        fs::create_dir(&output).unwrap();
        let source = root.path().join("Imagen [1] % prueba.png");
        RgbaImage::from_pixel(128, 80, Rgba([255, 70, 20, 180]))
            .save_with_format(&source, ImageFormat::Png)
            .unwrap();
        let original = fs::read(&source).unwrap();
        let collision = output.join("Imagen [1] % prueba.png");
        fs::write(&collision, "ocupado").unwrap();
        let cancel = AtomicBool::new(false);
        let skipped = run(
            &request(&[&source], &output, "png", "skip"),
            &cancel,
            |_, _, _| {},
        )
        .unwrap();
        assert_eq!(skipped.skipped.as_slice(), std::slice::from_ref(&source));
        let mut files = Vec::new();
        for format in ["png", "jpeg", "webp", "avif", "tiff"] {
            let converted = run(
                &request(&[&source], &output, format, "keepBoth"),
                &cancel,
                |_, _, _| {},
            )
            .unwrap();
            assert!(
                converted.errors.is_empty(),
                "{format}: {}",
                json!(converted.errors)
            );
            assert_eq!(converted.outputs.len(), 1, "{format}");
            files.push(converted.outputs[0].clone());
        }
        assert_eq!(files[0].file_name().unwrap(), "Imagen [1] % prueba (2).png");
        assert_eq!(image::image_dimensions(&files[0]).unwrap(), (64, 40));
        assert_eq!(fs::read(&collision).unwrap(), b"ocupado");
        assert_eq!(fs::read(&source).unwrap(), original);
        cancel.store(true, Ordering::Relaxed);
        assert!(
            run(
                &request(&[&source], &output, "png", "keepBoth"),
                &cancel,
                |_, _, _| {}
            )
            .unwrap()
            .cancelled
        );
        assert_eq!(fs::read_dir(&output).unwrap().count(), 6);
    }

    #[test]
    fn real_media_conversion_covers_formats_and_audio_extraction() {
        let (Some(ffmpeg), Some(ffprobe)) = (program("ffmpeg"), program("ffprobe")) else {
            return;
        };
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("clip [de prueba].mp4");
        let output = root.path().join("salidas # [prueba]");
        fs::create_dir(&output).unwrap();
        let created = Command::new(ffmpeg)
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=red:s=96x80:r=5:d=1",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=1",
                "-threads",
                "1",
                "-c:v",
                "libx264",
                "-c:a",
                "aac",
                "-shortest",
            ])
            .arg(&source)
            .status()
            .unwrap();
        assert!(created.success());
        for (format, expected) in [
            ("mp3", "mp3"),
            ("flac", "flac"),
            ("wav", "pcm_s16le"),
            ("ogg", "vorbis"),
            ("opus", "opus"),
            ("aac", "aac"),
            ("mp4", "h264"),
            ("mkv", "h264"),
            ("webm", "vp9"),
        ] {
            let report = run(
                &request(&[&source], &output, format, "keepBoth"),
                &AtomicBool::new(false),
                |_, _, _| {},
            )
            .unwrap();
            assert!(
                report.errors.is_empty(),
                "{format}: {}",
                json!(report.errors)
            );
            let converted = &report.outputs[0];
            let probe = Command::new(&ffprobe)
                .args([
                    "-v",
                    "error",
                    "-show_entries",
                    "stream=codec_name,height",
                    "-of",
                    "json",
                ])
                .arg(converted)
                .output()
                .unwrap();
            assert!(probe.status.success());
            let streams: Value = serde_json::from_slice(&probe.stdout).unwrap();
            assert_eq!(streams["streams"][0]["codec_name"], expected);
            if ["mp4", "mkv", "webm"].contains(&format) {
                assert_eq!(streams["streams"][0]["height"], 64);
                assert_eq!(streams["streams"].as_array().unwrap().len(), 2);
            }
            assert!(converted
                .extension()
                .is_some_and(|ext| ext == OsStr::new(format)));
        }
        assert_eq!(fs::read_dir(&output).unwrap().count(), 9);
        assert!(source.exists());
    }
}
