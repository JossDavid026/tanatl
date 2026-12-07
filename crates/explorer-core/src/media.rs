//! Bounded Rust image decoding, with a content-versioned disk cache. No image
//! data or decoded pixel buffers are retained between requests.
mod subprocess;
mod svg;

use crate::performance::Priority;
use crate::{search, ExplorerCore};
use base64::{engine::general_purpose::STANDARD, Engine};
use chrono::{DateTime, Utc};
use image::{
    codecs::jpeg::JpegEncoder, DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, Rgb,
    RgbImage,
};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashSet, VecDeque},
    fs::{self, File},
    io::{Cursor, Read, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
    time::{Instant, SystemTime, UNIX_EPOCH},
};

pub(crate) const MAX_INPUT_BYTES: u64 = 64 * 1024 * 1024;
const MAX_VIDEO_BYTES: u64 = 64 * 1024 * 1024 * 1024;
const MAX_PIXELS: u64 = 32_000_000;
const MAX_DECODED_BYTES: u64 = 160 * 1024 * 1024;
const MAX_CACHE_BYTES: u64 = 256 * 1024 * 1024;
const MAX_CACHED_FILE_BYTES: u64 = 20 * 1024 * 1024;
const DISPLAY_SIDE: u32 = 2048;
const THUMB_SIDE: u32 = 200;
const MAX_BATCH: usize = 128;
const MAX_SCAN: usize = 100_000;

static BATCH_ID: AtomicU64 = AtomicU64::new(1);
static CACHE_STATS: Mutex<Option<CacheStats>> = Mutex::new(None);
static CPU_SAMPLE: Mutex<Option<(Instant, u64, f64)>> = Mutex::new(None);

struct CacheStats {
    dir: PathBuf,
    bytes: u64,
    files: usize,
}

fn scan_cache(dir: &Path) -> Result<CacheStats, String> {
    let mut stats = CacheStats {
        dir: dir.into(),
        bytes: 0,
        files: 0,
    };
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(stats),
        Err(e) => return Err(e.to_string()),
    };
    for entry in entries.flatten() {
        if extension(&entry.path()) != "jpg" {
            continue;
        }
        if let Ok(meta) = entry.metadata() {
            if meta.is_file() {
                stats.bytes = stats.bytes.saturating_add(meta.len());
                stats.files += 1;
            }
        }
    }
    Ok(stats)
}

fn extension(path: &Path) -> String {
    path.extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase()
}

fn path_arg(args: &[Value]) -> Result<PathBuf, String> {
    let s = args
        .first()
        .and_then(Value::as_str)
        .ok_or("Se esperaba una ruta de archivo")?;
    if s.is_empty() || s.contains('\0') {
        return Err("La ruta del archivo no es válida".into());
    }
    let path = PathBuf::from(s);
    if !path.is_absolute() {
        return Err("Se esperaba una ruta absoluta de archivo".into());
    }
    Ok(path)
}

fn paths_arg(args: &[Value]) -> Result<Vec<&str>, String> {
    let paths = args
        .first()
        .and_then(Value::as_array)
        .ok_or("Se esperaba una lista de rutas de imágenes")?;
    if paths.len() > MAX_BATCH {
        return Err(format!(
            "Sólo se pueden solicitar {MAX_BATCH} imágenes a la vez"
        ));
    }
    paths
        .iter()
        .map(|p| {
            p.as_str()
                .ok_or_else(|| "Las rutas de imágenes deben ser texto".into())
        })
        .collect()
}

fn regular_image(path: &Path) -> Result<(PathBuf, fs::Metadata), String> {
    if !path.is_absolute() {
        return Err("Se esperaba una ruta absoluta de archivo".into());
    }
    let is_video = search::is_video(&extension(path));
    if !search::is_image(&extension(path)) && !is_video {
        return Err("El formato de imagen o video no es compatible".into());
    }
    let canonical = path
        .canonicalize()
        .map_err(|e| format!("No se pudo abrir {}: {e}", path.display()))?;
    let metadata = fs::metadata(&canonical).map_err(|e| e.to_string())?;
    if !metadata.is_file() {
        return Err("La ruta de imagen debe corresponder a un archivo regular".into());
    }
    let max_input = if is_video {
        MAX_VIDEO_BYTES
    } else {
        MAX_INPUT_BYTES
    };
    if metadata.len() == 0 || metadata.len() > max_input {
        return Err(format!(
            "El archivo de imagen debe contener entre 1 y {} bytes",
            max_input
        ));
    }
    Ok((canonical, metadata))
}

fn cache_path(core: &ExplorerCore, path: &Path, metadata: &fs::Metadata, side: u32) -> PathBuf {
    let mut hash = Sha256::new();
    hash.update(b"fluent-image-v2\0");
    hash.update(path.as_os_str().as_encoded_bytes());
    hash.update([0]);
    hash.update(metadata.len().to_le_bytes());
    for timestamp in [metadata.modified().ok(), metadata.created().ok()] {
        let nanos = timestamp
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        hash.update(nanos.to_le_bytes());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        hash.update(metadata.ctime().to_le_bytes());
        hash.update(metadata.ctime_nsec().to_le_bytes());
        hash.update(metadata.ino().to_le_bytes());
    }
    hash.update(side.to_le_bytes());
    core.cache_dir
        .join("media-v1")
        .join(format!("{:x}.jpg", hash.finalize()))
}

fn read_cached(path: &Path) -> Option<Vec<u8>> {
    let file = File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() < 36 || meta.len() > MAX_CACHED_FILE_BYTES {
        return None;
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(MAX_CACHED_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() < 36 || bytes.len() as u64 > MAX_CACHED_FILE_BYTES {
        return None;
    }
    let (digest, jpeg) = bytes.split_at(32);
    if Sha256::digest(jpeg).as_slice() != digest
        || !jpeg.starts_with(&[0xff, 0xd8])
        || !jpeg.ends_with(&[0xff, 0xd9])
    {
        return None;
    }
    Some(jpeg.to_vec())
}

fn check_dimensions(width: u32, height: u32, bytes: u64) -> Result<(), String> {
    if width == 0
        || height == 0
        || width > 32_768
        || height > 32_768
        || u64::from(width) * u64::from(height) > MAX_PIXELS
        || bytes > MAX_DECODED_BYTES
    {
        return Err(format!(
            "La imagen supera los límites de lectura ({MAX_PIXELS} píxeles, {MAX_DECODED_BYTES} bytes decodificados)"
        ));
    }
    Ok(())
}

fn read_input(path: &Path, limit: u64) -> Result<Vec<u8>, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    if !file.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err("La imagen debe ser un archivo regular".into());
    }
    let mut input = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut input)
        .map_err(|e| e.to_string())?;
    if input.is_empty() || input.len() as u64 > limit {
        return Err(format!(
            "El archivo de imagen debe contener entre 1 y {limit} bytes"
        ));
    }
    Ok(input)
}

pub(crate) fn decode_raster(input: Vec<u8>) -> Result<DynamicImage, String> {
    let mut reader = ImageReader::new(Cursor::new(input))
        .with_guessed_format()
        .map_err(|e| e.to_string())?;
    if !matches!(
        reader.format(),
        Some(
            ImageFormat::Jpeg
                | ImageFormat::Png
                | ImageFormat::Gif
                | ImageFormat::WebP
                | ImageFormat::Bmp
                | ImageFormat::Ico
                | ImageFormat::Tiff
        )
    ) {
        return Err("El contenido de imagen no es compatible o no se reconoce".into());
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(32_768);
    limits.max_image_height = Some(32_768);
    limits.max_alloc = Some(MAX_DECODED_BYTES);
    reader.limits(limits);
    let mut decoder = reader
        .into_decoder()
        .map_err(|e| format!("No se pudo leer la cabecera de imagen: {e}"))?;
    let (width, height) = decoder.dimensions();
    check_dimensions(width, height, decoder.total_bytes())?;
    let orientation = decoder
        .orientation()
        .map_err(|e| format!("La orientación de imagen no es válida: {e}"))?;
    let mut image = DynamicImage::from_decoder(decoder)
        .map_err(|e| format!("No se pudo decodificar la imagen: {e}"))?;
    image.apply_orientation(orientation);
    Ok(image)
}

fn decode_jpeg(path: &Path, side: u32) -> Result<Vec<u8>, String> {
    let ext = extension(path);
    let image = if ext == "svg" {
        svg::decode(&read_input(path, 2 * 1024 * 1024)?, side)?
    } else if matches!(ext.as_str(), "avif" | "heic" | "heif") || search::is_video(&ext) {
        subprocess::decode(path, side)?
    } else {
        decode_raster(read_input(path, MAX_INPUT_BYTES)?)?
    };
    let bound = side.min(image.width().max(image.height()));
    let scaled = image.thumbnail(bound, bound);
    drop(image);
    // JPEG has no alpha. Composite transparent PNG/WebP/GIF pixels on white.
    let rgba = scaled.to_rgba8();
    drop(scaled);
    let rgb = RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let p = rgba.get_pixel(x, y).0;
        let a = u16::from(p[3]);
        Rgb([0, 1, 2].map(|i| ((u16::from(p[i]) * a + 255 * (255 - a) + 127) / 255) as u8))
    });
    let mut bytes = Vec::new();
    JpegEncoder::new_with_quality(&mut bytes, if side == THUMB_SIDE { 75 } else { 86 })
        .encode_image(&rgb)
        .map_err(|e| format!("No se pudo codificar la imagen JPEG: {e}"))?;
    Ok(bytes)
}

pub(crate) fn comparison_image(file: &File, extension: &str, side: u32) -> Result<Value, String> {
    use std::os::fd::AsRawFd;
    let side = side.min(1024);
    let (image, dimensions) = if matches!(extension, "avif" | "heic" | "heif") {
        let path = PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()));
        subprocess::decode_heif(&path, side)?
    } else {
        let limit = if extension == "svg" {
            2 * 1024 * 1024
        } else {
            MAX_INPUT_BYTES
        };
        let mut bytes = Vec::new();
        file.take(limit + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        if bytes.len() as u64 > limit || bytes.is_empty() {
            return Err("La imagen está vacía o supera el límite de comparación".into());
        }
        if extension == "svg" {
            (svg::decode(&bytes, side)?, (0, 0))
        } else {
            let image = decode_raster(bytes)?;
            let dimensions = (image.width(), image.height());
            (image, dimensions)
        }
    };
    let bound = side.min(image.width().max(image.height()));
    let pixels = image.thumbnail(bound, bound);
    let mut png = Cursor::new(Vec::new());
    pixels
        .write_to(&mut png, ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    Ok(
        json!({"imageBase64":STANDARD.encode(png.into_inner()),"mime":"image/png",
        "width":(dimensions.0 != 0).then_some(dimensions.0),
        "height":(dimensions.1 != 0).then_some(dimensions.1)}),
    )
}

/// Oldest generated entries are evicted first. This cache owns only .jpg files
/// directly under media-v1, and never deletes original user files.
fn prune_cache(dir: &Path, incoming: u64) -> Result<CacheStats, String> {
    let entries = fs::read_dir(dir).map_err(|e| e.to_string())?;
    let mut files = vec![];
    let mut total = incoming;
    for entry in entries.flatten() {
        if entry.path().extension().is_none_or(|e| e != "jpg") {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        total = total.saturating_add(meta.len());
        files.push((
            meta.modified().unwrap_or(UNIX_EPOCH),
            meta.len(),
            entry.path(),
        ));
    }
    let mut count = files.len();
    files.sort_unstable_by_key(|f| f.0);
    // Evict a chunk so subsequent thumbnail writes are O(1), rather than
    // rescanning a full cache directory on every image once the cap is reached.
    let target = MAX_CACHE_BYTES - 32 * 1024 * 1024;
    for (_, size, path) in files {
        if total <= target {
            break;
        }
        fs::remove_file(path)
            .map_err(|e| format!("No se pudo reducir la caché de imágenes: {e}"))?;
        total = total.saturating_sub(size);
        count -= 1;
    }
    Ok(CacheStats {
        dir: dir.into(),
        bytes: total.saturating_sub(incoming),
        files: count,
    })
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let dir = path
        .parent()
        .ok_or("Falta la carpeta de caché de imágenes")?;
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let mut state = CACHE_STATS
        .lock()
        .map_err(|_| "No se pudo consultar el uso de la caché de imágenes")?;
    if state.as_ref().is_none_or(|s| s.dir != dir) {
        *state = Some(scan_cache(dir)?);
    }
    let stats = state
        .as_mut()
        .ok_or("No se pudo consultar el uso de la caché de imágenes")?;
    if stats.bytes.saturating_add((bytes.len() + 32) as u64) > MAX_CACHE_BYTES {
        *stats = prune_cache(dir, (bytes.len() + 32) as u64)?;
    }
    let previous_size = fs::metadata(path).ok().map(|m| m.len());
    let mut temp = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
    temp.write_all(&Sha256::digest(bytes))
        .and_then(|_| temp.write_all(bytes))
        .map_err(|e| e.to_string())?;
    // The cache is disposable. Atomic replacement suffices here.
    temp.persist(path).map_err(|e| e.error.to_string())?;
    stats.bytes = stats
        .bytes
        .saturating_sub(previous_size.unwrap_or(0))
        .saturating_add((bytes.len() + 32) as u64);
    if previous_size.is_none() {
        stats.files += 1;
    }
    Ok(())
}

fn image_bytes(core: &ExplorerCore, path: &Path, side: u32) -> Result<Vec<u8>, String> {
    image_with_priority(core, path, side, Priority::Interactive)
}
fn image_with_priority(
    core: &ExplorerCore,
    path: &Path,
    side: u32,
    priority: Priority,
) -> Result<Vec<u8>, String> {
    let _permit = core.resources.acquire(priority, &[path], None)?;
    let (canonical, meta) = regular_image(path)?;
    let cached = cache_path(core, &canonical, &meta, side);
    if let Some(bytes) = read_cached(&cached) {
        return Ok(bytes);
    }
    let bytes = decode_jpeg(&canonical, side)?;
    // Do not cache pixels under an obsolete version if another application edited
    // the original while the decoder was working.
    let new_meta = fs::metadata(&canonical).map_err(|e| e.to_string())?;
    if cache_path(core, &canonical, &new_meta, side) != cached {
        return Err("La imagen cambió durante la lectura; vuelve a intentarlo".into());
    }
    write_atomic(&cached, &bytes)?;
    Ok(bytes)
}

// Short-lived ZIP members have no stable cache key.
pub(crate) fn preview_temporary(path: &Path) -> Result<Value, String> {
    Ok(data_url(&decode_jpeg(path, DISPLAY_SIDE)?))
}

fn data_url(bytes: &[u8]) -> Value {
    Value::String(format!("data:image/jpeg;base64,{}", STANDARD.encode(bytes)))
}

/// Animation is an explicit viewer request, never a thumbnail/background job.
/// Return a newly encoded GIF so browser playback has a 25 fps ceiling and a
/// bounded total decoded-frame footprint; large animations keep the still view.
fn image_animation(path: &Path) -> Result<Value, String> {
    use image::{
        codecs::gif::{GifDecoder, GifEncoder, Repeat},
        AnimationDecoder, Delay, Frame,
    };
    const MAX_ANIMATION_BYTES: u64 = 8 * 1024 * 1024;
    const MAX_ANIMATION_PIXELS: u64 = 8_000_000;
    const MAX_FRAMES: u64 = 120;
    if extension(path) != "gif" {
        return Err("La animación requiere un archivo GIF".into());
    }
    let (canonical, metadata) = regular_image(path)?;
    if metadata.len() > MAX_ANIMATION_BYTES {
        return Err("La animación GIF supera el límite de 8 MiB".into());
    }
    let input = read_input(&canonical, MAX_ANIMATION_BYTES)?;
    let mut decoder = GifDecoder::new(Cursor::new(input)).map_err(|e| e.to_string())?;
    let (width, height) = decoder.dimensions();
    if width == 0 || height == 0 || width > 512 || height > 512 {
        return Err(
            "La animación GIF supera los 512 píxeles por lado; usa la vista previa estática".into(),
        );
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(512);
    limits.max_image_height = Some(512);
    limits.max_alloc = Some(8 * 1024 * 1024);
    decoder.set_limits(limits).map_err(|e| e.to_string())?;
    let mut output = vec![];
    let mut count = 0_u64;
    let started = Instant::now();
    {
        let mut encoder = GifEncoder::new(&mut output);
        encoder
            .set_repeat(Repeat::Infinite)
            .map_err(|e| e.to_string())?;
        for frame in decoder.into_frames() {
            count += 1;
            if count > MAX_FRAMES
                || u64::from(width) * u64::from(height) * count > MAX_ANIMATION_PIXELS
                || started.elapsed().as_secs_f32() > 3.0
            {
                return Err(
                    "La animación GIF supera el límite de cuadros o procesamiento; usa la vista previa estática".into(),
                );
            }
            let frame = frame.map_err(|e| format!("La animación GIF no es válida: {e}"))?;
            let (numerator, denominator) = frame.delay().numer_denom_ms();
            let delay = if u64::from(numerator) < 40 * u64::from(denominator) {
                Delay::from_numer_denom_ms(40, 1)
            } else {
                frame.delay()
            };
            encoder
                .encode_frame(Frame::from_parts(frame.into_buffer(), 0, 0, delay))
                .map_err(|e| e.to_string())?;
        }
    }
    if count == 0 || output.len() as u64 > MAX_ANIMATION_BYTES {
        return Err("La animación GIF supera el límite de salida o no contiene cuadros".into());
    }
    Ok(
        json!({"ok":1,"base64":STANDARD.encode(output),"mime":"image/gif","animated":count > 1,
        "frames":count,"width":width,"height":height,"sized":true}),
    )
}

fn natural_compare(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if a.as_bytes()[i].is_ascii_digit() && b.as_bytes()[j].is_ascii_digit() {
            let alen = a.as_bytes()[i..]
                .iter()
                .take_while(|c| c.is_ascii_digit())
                .count();
            let blen = b.as_bytes()[j..]
                .iter()
                .take_while(|c| c.is_ascii_digit())
                .count();
            let anum = a[i..i + alen].trim_start_matches('0');
            let bnum = b[j..j + blen].trim_start_matches('0');
            let order = anum
                .len()
                .cmp(&bnum.len())
                .then_with(|| anum.cmp(bnum))
                .then_with(|| alen.cmp(&blen));
            if order != Ordering::Equal {
                return order;
            }
            i += alen;
            j += blen;
        } else {
            let order = a.as_bytes()[i].cmp(&b.as_bytes()[j]);
            if order != Ordering::Equal {
                return order;
            }
            i += 1;
            j += 1;
        }
    }
    (a.len() - i).cmp(&(b.len() - j))
}

fn list_images(root: &Path, depth_limit: usize) -> Result<Value, String> {
    let meta = fs::symlink_metadata(root).map_err(|e| e.to_string())?;
    if !meta.is_dir() {
        return Err("La carpeta de imágenes debe ser un directorio sin enlace simbólico".into());
    }
    fs::read_dir(root).map_err(|e| e.to_string())?;
    let mut queue = VecDeque::from([(root.to_path_buf(), 0_usize)]);
    let mut images = vec![];
    let mut scanned = 0;
    while let Some((dir, depth)) = queue.pop_front() {
        if !fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            scanned += 1;
            if scanned > MAX_SCAN {
                return Err(format!(
                    "La búsqueda de imágenes supera las {MAX_SCAN} entradas; elige una carpeta más pequeña"
                ));
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                if depth < depth_limit {
                    queue.push_back((entry.path(), depth + 1));
                }
                continue;
            }
            if !kind.is_file() {
                continue;
            }
            let ext = extension(&entry.path());
            if !search::is_image(&ext) {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            let modified: DateTime<Utc> = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH).into();
            images.push(
                json!({"name":name,"path":entry.path(),"ext":ext,"size":meta.len(),
                "modified":modified.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                "modifiedDate":modified.format("%Y-%m-%d").to_string()}),
            );
        }
    }
    let mut keyed: Vec<_> = images
        .into_iter()
        .map(|image| {
            (
                image["name"].as_str().unwrap_or_default().to_lowercase(),
                image,
            )
        })
        .collect();
    keyed.sort_by(|a, b| natural_compare(&a.0, &b.0));
    Ok(Value::Array(
        keyed.into_iter().map(|(_, image)| image).collect(),
    ))
}

fn cached_thumbs(core: &ExplorerCore, paths: &[&str]) -> Result<Value, String> {
    let roots: Vec<_> = paths.iter().map(Path::new).collect();
    let _permit = core.resources.acquire(Priority::Active, &roots, None)?;
    let mut result = Map::new();
    for raw in paths {
        if let Ok((path, meta)) = regular_image(Path::new(raw)) {
            if let Some(bytes) = read_cached(&cache_path(core, &path, &meta, THUMB_SIDE)) {
                result.insert((*raw).into(), data_url(&bytes));
            }
        }
    }
    Ok(Value::Object(result))
}

fn generate_batch(core: &ExplorerCore, args: &[Value]) -> Result<Value, String> {
    let paths = paths_arg(args)?;
    let id = args.get(1).and_then(Value::as_u64).unwrap_or(0);
    let initial_generation = BATCH_ID.load(Ordering::Relaxed);
    let mut result = Map::new();
    for raw in paths {
        if BATCH_ID.load(Ordering::Relaxed) != initial_generation
            || (id != 0 && id != initial_generation)
        {
            break;
        }
        // A failed member is explicitly null so the renderer can show its file
        // icon; a failure never becomes an empty successful JPEG.
        let value = image_with_priority(core, Path::new(raw), THUMB_SIDE, Priority::Active)
            .map(|b| data_url(&b))
            .unwrap_or(Value::Null);
        result.insert(raw.into(), value);
    }
    Ok(Value::Object(result))
}

fn cache_folder(core: &ExplorerCore, folder: &Path, sync_only: bool) -> Result<Value, String> {
    let items = list_images(folder, 0)?;
    let mut count = 0;
    let mut failed = vec![];
    let generation = BATCH_ID.load(Ordering::Relaxed);
    for item in items
        .as_array()
        .ok_or("La lista de imágenes no es válida")?
    {
        if generation != BATCH_ID.load(Ordering::Relaxed) {
            break;
        }
        let path = Path::new(
            item["path"]
                .as_str()
                .ok_or("La ruta de imagen no es válida")?,
        );
        if sync_only {
            if let Ok((canonical, meta)) = regular_image(path) {
                if read_cached(&cache_path(core, &canonical, &meta, THUMB_SIDE)).is_some() {
                    continue;
                }
            }
        }
        match image_with_priority(core, path, THUMB_SIDE, Priority::Background) {
            Ok(_) => count += 1,
            Err(error) => failed.push(json!({"path":path,"error":error})),
        }
    }
    Ok(if sync_only {
        json!({"ok":1,"newFiles":count,"failed":failed})
    } else {
        json!({"ok":1,"cached":count,"failed":failed})
    })
}

fn parse_process_stat(stat: &str) -> Option<(u64, u64)> {
    // The executable name in parentheses can itself contain spaces and ')'.
    let fields: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
    let ticks = [11, 12, 13, 14].into_iter().try_fold(0_u64, |sum, index| {
        // Include waited child CPU time so reaping a renderer does not make the
        // total decrease and erase its CPU work from the next interval.
        Some(sum.saturating_add(fields.get(index)?.parse::<u64>().ok()?))
    })?;
    Some((ticks, fields.get(21)?.parse().ok()?))
}

fn process_tree_usage(root_pid: u32) -> (u64, u64, usize) {
    let mut seen = HashSet::new();
    let mut queue = VecDeque::from([root_pid]);
    let (mut pages, mut ticks, mut count) = (0_u64, 0_u64, 0);
    while let Some(pid) = queue.pop_front() {
        if !seen.insert(pid) || seen.len() > 4096 {
            continue;
        }
        if let Some((cpu_ticks, rss_pages)) = fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|s| parse_process_stat(&s))
        {
            pages = pages.saturating_add(rss_pages);
            ticks = ticks.saturating_add(cpu_ticks);
            count += 1;
        }
        // WebKit can spawn subprocesses from a worker thread. Looking only in
        // /proc/PID/task/PID/children misses those children on Linux.
        if let Ok(tasks) = fs::read_dir(format!("/proc/{pid}/task")) {
            for task in tasks.flatten() {
                if let Ok(children) = fs::read_to_string(task.path().join("children")) {
                    for child in children
                        .split_whitespace()
                        .filter_map(|s| s.parse::<u32>().ok())
                    {
                        if !seen.contains(&child) && queue.len() < 4096 {
                            queue.push_back(child);
                        }
                    }
                }
            }
        }
    }
    (pages, ticks, count)
}

fn cpu_percent(ticks: u64, ticks_per_second: u64) -> f64 {
    let Ok(mut sample) = CPU_SAMPLE.lock() else {
        return 0.0;
    };
    let now = Instant::now();
    let cpu = if let Some((previous_time, previous_ticks, previous_cpu)) = *sample {
        let elapsed = now.duration_since(previous_time).as_secs_f64();
        // Two windows can poll at almost the same instant; reuse the interval
        // sample instead of replacing it with a misleading near-zero interval.
        if elapsed < 0.1 {
            return previous_cpu;
        }
        (ticks.saturating_sub(previous_ticks) as f64 / ticks_per_second.max(1) as f64 / elapsed
            * 100.0)
            .max(0.0)
    } else {
        0.0
    };
    *sample = Some((now, ticks, cpu));
    (cpu * 10.0).round() / 10.0
}

fn resource_usage(core: &ExplorerCore) -> Value {
    let mut recent = core.monitor.lock().unwrap();
    if let Some((at, data)) = recent.as_ref() {
        if at.elapsed().as_secs() < 8 {
            return data.clone();
        }
    }
    let mut total = 0;
    let mut free = 0;
    let (pages, ticks, process_count) = process_tree_usage(std::process::id());
    #[cfg(target_os = "linux")]
    let (rss, cpu) = (
        pages.saturating_mul(rustix::param::page_size() as u64) / 1_048_576,
        cpu_percent(ticks, rustix::param::clock_ticks_per_second()),
    );
    #[cfg(not(target_os = "linux"))]
    let (rss, cpu) = {
        let _ = (pages, ticks);
        (0_u64, 0.0)
    };
    if let Ok(memory) = fs::read_to_string("/proc/meminfo") {
        for line in memory.lines() {
            let value = line
                .split_whitespace()
                .nth(1)
                .and_then(|n| n.parse::<u64>().ok())
                .unwrap_or(0)
                / 1024;
            if line.starts_with("MemTotal:") {
                total = value;
            }
            if line.starts_with("MemAvailable:") {
                free = value;
            }
        }
    }
    let dir = core.cache_dir.join("media-v1");
    let cached = CACHE_STATS
        .lock()
        .ok()
        .and_then(|mut state| {
            if state.as_ref().is_none_or(|s| s.dir != dir) {
                *state = scan_cache(&dir).ok();
            }
            state.as_ref().map(|s| s.files)
        })
        .unwrap_or(0);
    let snapshot = json!({"rssMB":rss,"heapMB":0,"loadPct":cpu,"freeMB":free,"totalMB":total,"cached":cached,
        "ramScope":"process-tree-rss","cpuScope":"process-tree","cpuUnit":"percent-of-one-core","processCount":process_count});
    *recent = Some((Instant::now(), snapshot.clone()));
    snapshot
}

/// Synchronous core RPC. The desktop shell must run this on a blocking worker.
/// Direct decode failures are errors; a batch reports failed members as null.
pub fn call(core: &ExplorerCore, method: &str, args: &[Value]) -> Option<Result<Value, String>> {
    Some(match method {
        "listImages" => path_arg(args).and_then(|p| list_images(&p, 0)),
        "scanImages" => path_arg(args).and_then(|p| {
            list_images(
                &p,
                args.get(1).and_then(Value::as_u64).unwrap_or(4).min(32) as usize,
            )
        }),
        "getThumb" => path_arg(args)
            .and_then(|p| image_bytes(core, &p, THUMB_SIDE))
            .map(|b| data_url(&b)),
        "imageUrl" | "displayImage" => path_arg(args)
            .and_then(|p| image_bytes(core, &p, core.resources.budget().preview_side))
            .map(|b| data_url(&b)),
        "imageBytes" => path_arg(args)
            .and_then(|p| image_bytes(core, &p, core.resources.budget().preview_side))
            .map(|b| json!({"ok":1,"base64":STANDARD.encode(b),"mime":"image/jpeg","sized":true})),
        "getVideoThumb" => path_arg(args)
            .and_then(|p| {
                if search::is_video(&extension(&p)) {
                    image_bytes(core, &p, THUMB_SIDE)
                } else {
                    Err("Se esperaba un archivo de video compatible".into())
                }
            })
            .map(|b| data_url(&b)),
        "imageAnimation" => path_arg(args).and_then(|p| {
            let _permit = core.resources.acquire(Priority::Interactive, &[&p], None)?;
            image_animation(&p)
        }),
        "getCachedThumbs" => paths_arg(args).and_then(|p| cached_thumbs(core, &p)),
        "generateThumbBatch" => generate_batch(core, args),
        "cancelThumbBatch" | "newBatchId" => {
            Ok(json!(BATCH_ID.fetch_add(1, Ordering::Relaxed) + 1))
        }
        "clearThumbQueue" => {
            BATCH_ID.fetch_add(1, Ordering::Relaxed);
            Ok(json!({"cleared":0}))
        }
        "memoryCacheFolder" => path_arg(args).and_then(|p| cache_folder(core, &p, false)),
        "memorySyncFolder" => path_arg(args).and_then(|p| cache_folder(core, &p, true)),
        "getResourceUsage" => Ok(resource_usage(core)),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn core(root: &Path) -> ExplorerCore {
        ExplorerCore::with_dirs(root.join("home"), root.join("config"), root.join("cache")).unwrap()
    }

    fn write_image(path: &Path, width: u32, height: u32, color: [u8; 3]) {
        RgbImage::from_pixel(width, height, Rgb(color))
            .save(path)
            .unwrap();
    }

    #[test]
    fn bounded_jpeg_display_and_corrupt_input() {
        let dir = tempdir().unwrap();
        let core = core(dir.path());
        let input = dir.path().join("large.png");
        write_image(&input, 3000, 1200, [255, 100, 0]);
        let jpeg = image_bytes(&core, &input, DISPLAY_SIDE).unwrap();
        let decoded = image::load_from_memory(&jpeg).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (2048, 819));
        let thumb =
            image::load_from_memory(&image_bytes(&core, &input, THUMB_SIDE).unwrap()).unwrap();
        assert_eq!((thumb.width(), thumb.height()), (200, 80));
        let broken = dir.path().join("broken.jpg");
        fs::write(&broken, b"not an image").unwrap();
        assert!(image_bytes(&core, &broken, THUMB_SIDE).is_err());
        let svg = dir.path().join("active.svg");
        fs::write(&svg, b"<svg onload='alert(1)'/>").unwrap();
        assert!(image_bytes(&core, &svg, THUMB_SIDE).is_err());
    }

    #[test]
    fn cache_invalidation_and_transparent_pixels() {
        let dir = tempdir().unwrap();
        let core = core(dir.path());
        let path = dir.path().join("image.png");
        write_image(&path, 32, 32, [255, 0, 0]);
        let before = image_bytes(&core, &path, THUMB_SIDE).unwrap();
        write_image(&path, 33, 32, [0, 0, 255]);
        let after = image_bytes(&core, &path, THUMB_SIDE).unwrap();
        assert_ne!(before, after);
        image::RgbaImage::from_pixel(1, 1, image::Rgba([0, 0, 0, 0]))
            .save(&path)
            .unwrap();
        let white = image::load_from_memory(&image_bytes(&core, &path, THUMB_SIDE).unwrap())
            .unwrap()
            .to_rgb8();
        assert!(white.get_pixel(0, 0).0.iter().all(|c| *c >= 250));
    }

    #[test]
    fn oversize_regular_file_and_pixel_limits() {
        let dir = tempdir().unwrap();
        let core = core(dir.path());
        let path = dir.path().join("oversize.jpg");
        File::create(&path)
            .unwrap()
            .set_len(MAX_INPUT_BYTES + 1)
            .unwrap();
        assert!(image_bytes(&core, &path, THUMB_SIDE)
            .unwrap_err()
            .contains("bytes"));
        assert!(check_dimensions(8000, 8000, 192_000_000).is_err());
        assert!(check_dimensions(0, 20, 0).is_err());
        let huge_header = dir.path().join("huge-header.gif");
        write_image(&huge_header, 1, 1, [1, 2, 3]);
        let mut gif = fs::read(&huge_header).unwrap();
        gif[6..8].copy_from_slice(&40_000_u16.to_le_bytes());
        gif[8..10].copy_from_slice(&40_000_u16.to_le_bytes());
        fs::write(&huge_header, gif).unwrap();
        assert!(image_bytes(&core, &huge_header, THUMB_SIDE).is_err());
        let directory = dir.path().join("directory.jpg");
        fs::create_dir(&directory).unwrap();
        assert!(image_bytes(&core, &directory, THUMB_SIDE).is_err());
    }

    #[test]
    fn corrupt_cache_is_rebuilt_and_requests_are_bounded() {
        let dir = tempdir().unwrap();
        let core = core(dir.path());
        let path = dir.path().join("image.png");
        write_image(&path, 8, 8, [1, 2, 3]);
        image_bytes(&core, &path, THUMB_SIDE).unwrap();
        let (canonical, meta) = regular_image(&path).unwrap();
        let cache = cache_path(&core, &canonical, &meta, THUMB_SIDE);
        fs::write(&cache, b"partial jpeg").unwrap();
        let bytes = image_bytes(&core, &path, THUMB_SIDE).unwrap();
        assert!(image::load_from_memory(&bytes).is_ok());
        assert!(paths_arg(&[json!(vec!["path"; MAX_BATCH + 1])]).is_err());
        assert!(call(&core, "imageBytes", &[json!(path)]).unwrap().unwrap()["base64"].is_string());
    }

    #[test]
    fn supported_formats_and_exif_orientation() {
        let dir = tempdir().unwrap();
        let core = core(dir.path());
        for ext in ["jpg", "png", "gif", "webp", "bmp", "tif", "tiff"] {
            let path = dir.path().join(format!("image.{ext}"));
            write_image(&path, 32, 16, [80, 120, 160]);
            let bytes = image_bytes(&core, &path, THUMB_SIDE).unwrap();
            let decoded = image::load_from_memory(&bytes).unwrap();
            assert_eq!((decoded.width(), decoded.height()), (32, 16));
        }
        let path = dir.path().join("rotated.jpg");
        write_image(&path, 32, 16, [80, 120, 160]);
        let original = fs::read(&path).unwrap();
        // Minimal little-endian EXIF IFD: orientation=6 (90 degrees clockwise).
        let exif = b"Exif\0\0II\x2a\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";
        let mut rotated = vec![0xff, 0xd8, 0xff, 0xe1];
        rotated.extend_from_slice(&((exif.len() + 2) as u16).to_be_bytes());
        rotated.extend_from_slice(exif);
        rotated.extend_from_slice(&original[2..]);
        fs::write(&path, rotated).unwrap();
        let decoded =
            image::load_from_memory(&image_bytes(&core, &path, DISPLAY_SIDE).unwrap()).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (16, 32));
    }

    #[test]
    fn image_list_filters_hidden_and_sorts_numbers_naturally() {
        let dir = tempdir().unwrap();
        for name in ["Photo10.png", "photo2.png", "photo1.png", ".hidden.png"] {
            write_image(&dir.path().join(name), 1, 1, [1, 2, 3]);
        }
        fs::write(dir.path().join("readme.txt"), b"not an image").unwrap();
        let listing = list_images(dir.path(), 0).unwrap();
        let names: Vec<_> = listing
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["photo1.png", "photo2.png", "Photo10.png"]);
    }

    #[test]
    fn ico_and_safe_svg_decode_but_external_and_expanding_svg_do_not() {
        let dir = tempdir().unwrap();
        let core = core(dir.path());
        let icon = dir.path().join("transparent.ico");
        image::RgbaImage::from_pixel(32, 32, image::Rgba([255, 0, 0, 0]))
            .save(&icon)
            .unwrap();
        let icon_image = image::load_from_memory(&image_bytes(&core, &icon, THUMB_SIDE).unwrap())
            .unwrap()
            .to_rgb8();
        assert!(icon_image.get_pixel(0, 0).0.iter().all(|c| *c >= 250));
        let svg = dir.path().join("safe.svg");
        fs::write(&svg, r#"<svg xmlns="http://www.w3.org/2000/svg" width="400" height="200"><rect width="400" height="200" fill="red"/></svg>"#).unwrap();
        let decoded =
            image::load_from_memory(&image_bytes(&core, &svg, THUMB_SIDE).unwrap()).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (200, 100));
        for body in [
            r#"<image href="file:///etc/passwd"/>"#,
            r#"<image href="https://example.invalid/a.png"/>"#,
            r#"<script>alert(1)</script>"#,
            r##"<use href="#x"/>"##,
            r#"<filter id="a"/>"#,
            r#"<rect onload="alert(1)"/>"#,
        ] {
            fs::write(
                &svg,
                format!(
                    r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10">{body}</svg>"#
                ),
            )
            .unwrap();
            assert!(image_bytes(&core, &svg, THUMB_SIDE).is_err(), "{body}");
        }
        fs::write(
            &svg,
            r#"<!DOCTYPE svg [<!ENTITY a SYSTEM "file:///etc/passwd">]><svg>&a;</svg>"#,
        )
        .unwrap();
        assert!(image_bytes(&core, &svg, THUMB_SIDE).is_err());
    }

    #[test]
    fn gif_animation_is_reencoded_and_rejects_excess_work() {
        use image::{
            codecs::gif::{GifDecoder, GifEncoder},
            AnimationDecoder, Delay, Frame,
        };
        let dir = tempdir().unwrap();
        let path = dir.path().join("animated.gif");
        let mut bytes = vec![];
        {
            let mut encoder = GifEncoder::new(&mut bytes);
            for color in [[255, 0, 0, 255], [0, 0, 255, 255]] {
                encoder
                    .encode_frame(Frame::from_parts(
                        image::RgbaImage::from_pixel(32, 16, image::Rgba(color)),
                        0,
                        0,
                        Delay::from_numer_denom_ms(10, 1),
                    ))
                    .unwrap();
            }
        }
        fs::write(&path, &bytes).unwrap();
        let result = image_animation(&path).unwrap();
        assert_eq!(result["animated"], true);
        assert_eq!(result["frames"], 2);
        let sanitized = STANDARD.decode(result["base64"].as_str().unwrap()).unwrap();
        let frames = GifDecoder::new(Cursor::new(sanitized))
            .unwrap()
            .into_frames()
            .collect_frames()
            .unwrap();
        assert!(frames
            .iter()
            .all(|frame| frame.delay().numer_denom_ms() == (40, 1)));
        image::RgbaImage::new(513, 1).save(&path).unwrap();
        assert!(image_animation(&path).unwrap_err().contains("512"));
        let mut bytes = vec![];
        {
            let mut encoder = GifEncoder::new(&mut bytes);
            for _ in 0..121 {
                encoder
                    .encode_frame(Frame::new(image::RgbaImage::new(1, 1)))
                    .unwrap();
            }
        }
        fs::write(&path, bytes).unwrap();
        assert!(image_animation(&path).unwrap_err().contains("límite"));
    }

    #[test]
    fn cache_digest_detects_corruption_even_with_valid_jpeg_markers() {
        let dir = tempdir().unwrap();
        let core = core(dir.path());
        let path = dir.path().join("image.png");
        write_image(&path, 32, 16, [23, 45, 67]);
        let before = image_bytes(&core, &path, THUMB_SIDE).unwrap();
        let (canonical, meta) = regular_image(&path).unwrap();
        let cache = cache_path(&core, &canonical, &meta, THUMB_SIDE);
        let mut damaged = fs::read(&cache).unwrap();
        damaged[50] ^= 127;
        fs::write(&cache, damaged).unwrap();
        assert!(read_cached(&cache).is_none());
        assert_eq!(image_bytes(&core, &path, THUMB_SIDE).unwrap(), before);
    }

    #[test]
    fn local_system_codecs_video_avif_and_heif() {
        use std::process::{Command, Stdio};
        if Command::new("ffmpeg")
            .arg("-version")
            .stdout(Stdio::null())
            .status()
            .is_err()
        {
            eprintln!("Skipping optional system codec fixtures: ffmpeg unavailable");
            return;
        }
        let dir = tempdir().unwrap();
        let core = core(dir.path());
        let video = dir.path().join("sample ; $(touch injected).mp4");
        assert!(Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=red:s=320x180:r=1",
                "-frames:v",
                "2",
                "-c:v",
                "mpeg4",
                "-threads",
                "1"
            ])
            .arg(&video)
            .status()
            .unwrap()
            .success());
        let first = image_bytes(&core, &video, THUMB_SIDE).unwrap();
        let decoded = image::load_from_memory(&first).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (200, 113));
        assert_eq!(image_bytes(&core, &video, THUMB_SIDE).unwrap(), first);
        assert!(call(&core, "getVideoThumb", &[json!(video)])
            .unwrap()
            .unwrap()
            .is_string());
        let rotated = dir.path().join("rotated.mp4");
        assert!(Command::new("ffmpeg")
            .args(["-v", "error", "-display_rotation:v:0", "90", "-i"])
            .arg(&video)
            .args(["-c", "copy"])
            .arg(&rotated)
            .status()
            .unwrap()
            .success());
        let rotated_image =
            image::load_from_memory(&image_bytes(&core, &rotated, THUMB_SIDE).unwrap()).unwrap();
        assert_eq!((rotated_image.width(), rotated_image.height()), (113, 200));
        let corrupt = dir.path().join("broken.mp4");
        fs::write(&corrupt, b"#EXTM3U\nhttps://example.invalid/stream").unwrap();
        assert!(image_bytes(&core, &corrupt, THUMB_SIDE).is_err());
        if Command::new("magick")
            .arg("-version")
            .stdout(Stdio::null())
            .status()
            .is_err()
        {
            eprintln!("Skipping optional HEIF/AVIF fixtures: ImageMagick unavailable");
            return;
        }
        let png = dir.path().join("source.png");
        write_image(&png, 32, 16, [80, 120, 160]);
        let avif = dir.path().join("source.avif");
        assert!(Command::new("ffmpeg")
            .args(["-v", "error", "-i"])
            .arg(&png)
            .args([
                "-frames:v",
                "1",
                "-c:v",
                "libaom-av1",
                "-cpu-used",
                "8",
                "-threads",
                "1"
            ])
            .arg(&avif)
            .status()
            .unwrap()
            .success());
        let image =
            image::load_from_memory(&image_bytes(&core, &avif, DISPLAY_SIDE).unwrap()).unwrap();
        assert_eq!((image.width(), image.height()), (32, 16));
        if Command::new("heif-enc")
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok()
        {
            let transparent_png = dir.path().join("transparent.png");
            image::RgbaImage::from_pixel(32, 16, image::Rgba([0, 0, 0, 0]))
                .save(&transparent_png)
                .unwrap();
            let transparent_heic = dir.path().join("transparent.heic");
            assert!(Command::new("heif-enc")
                .args([
                    "-q",
                    "50",
                    "-p",
                    "x265:pools=1",
                    "-p",
                    "x265:frame-threads=1",
                    "-o"
                ])
                .arg(&transparent_heic)
                .arg(&transparent_png)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .unwrap()
                .success());
            let white = image::load_from_memory(
                &image_bytes(&core, &transparent_heic, DISPLAY_SIDE).unwrap(),
            )
            .unwrap()
            .to_rgb8();
            assert!(white.get_pixel(0, 0).0.iter().all(|c| *c >= 250));
            let heic = dir.path().join("source.heic");
            assert!(Command::new("heif-enc")
                .args([
                    "-q",
                    "50",
                    "-p",
                    "x265:pools=1",
                    "-p",
                    "x265:frame-threads=1",
                    "-o"
                ])
                .arg(&heic)
                .arg(&png)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .unwrap()
                .success());
            let image =
                image::load_from_memory(&image_bytes(&core, &heic, DISPLAY_SIDE).unwrap()).unwrap();
            assert_eq!((image.width(), image.height()), (32, 16));
        }
    }

    #[test]
    fn process_stat_handles_spaces_and_parentheses_in_names() {
        let fields = [
            "S", "1", "0", "0", "0", "0", "0", "0", "0", "0", "0", "100", "20", "30", "4", "0",
            "0", "1", "0", "1200", "102400", "256",
        ];
        let stat = format!("123 (name with ) spaces) {}", fields.join(" "));
        assert_eq!(parse_process_stat(&stat), Some((154, 256)));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn process_tree_includes_children_spawned_from_worker_threads() {
        use std::{
            process::{Command, Stdio},
            sync::mpsc,
        };
        let (ready_tx, ready_rx) = mpsc::channel();
        let (stop_tx, stop_rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let mut child = Command::new("sleep")
                .arg("30")
                .stdout(Stdio::null())
                .spawn()
                .unwrap();
            ready_tx.send(child.id()).unwrap();
            stop_rx.recv().unwrap();
            let _ = child.kill();
            child.wait().unwrap();
        });
        let child_id = ready_rx.recv().unwrap();
        let (_, _, own_count) = process_tree_usage(std::process::id());
        let (_, _, child_count) = process_tree_usage(child_id);
        stop_tx.send(()).unwrap();
        worker.join().unwrap();
        assert_eq!(child_count, 1);
        assert!(own_count >= 2);
    }

    #[test]
    fn pruning_keeps_disk_budget_and_atomic_write_leaves_no_partial_files() {
        let dir = tempdir().unwrap();
        let cache = dir.path().join("media");
        fs::create_dir(&cache).unwrap();
        File::create(cache.join("old.jpg"))
            .unwrap()
            .set_len(MAX_CACHE_BYTES)
            .unwrap();
        let new = cache.join("new.jpg");
        write_atomic(&new, &[0xff, 0xd8, 0xff, 0xd9]).unwrap();
        assert!(!cache.join("old.jpg").exists());
        assert!(new.exists());
        assert_eq!(fs::read_dir(&cache).unwrap().count(), 1);
    }
}
