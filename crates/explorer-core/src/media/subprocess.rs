//! Optional system codecs. Each invocation has a deadline, output cap and one
//! decoder thread. Only an explicitly selected local-file demuxer is permitted.
use super::{check_dimensions, extension, MAX_CACHED_FILE_BYTES};
use serde_json::Value;
use std::{
    fs::File,
    io::Read,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

fn demuxer(path: &Path) -> Result<&'static str, String> {
    match extension(path).as_str() {
        "mp4" | "mov" | "m4v" | "3gp" | "avif" | "heic" | "heif" => Ok("mov"),
        "mkv" | "webm" => Ok("matroska"),
        "avi" => Ok("avi"),
        "wmv" => Ok("asf"),
        "flv" => Ok("flv"),
        "mpeg" | "mpg" => Ok("mpeg"),
        "ts" => Ok("mpegts"),
        _ => Err("El formato de contenedor no es compatible con el códec del sistema".into()),
    }
}

fn command(program: &str, path: &Path) -> Result<Command, String> {
    let mut command = Command::new(program);
    command.args([
        "-v",
        "error",
        "-max_alloc",
        "67108864",
        "-threads",
        "1",
        "-protocol_whitelist",
        "file",
        "-format_whitelist",
        demuxer(path)?,
        "-probesize",
        "8388608",
        "-analyzeduration",
        "2000000",
        "-f",
        demuxer(path)?,
    ]);
    command.stdin(Stdio::null());
    Ok(command)
}

fn run(mut command: Command, timeout: Duration, output_limit: u64) -> Result<Vec<u8>, String> {
    let output = tempfile::tempfile().map_err(|e| e.to_string())?;
    command
        .stderr(Stdio::null())
        .stdout(output.try_clone().map_err(|e| e.to_string())?);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Only async-signal-safe resource-limit syscalls run between fork/exec.
        unsafe {
            command.pre_exec(move || {
                use rustix::process::{setrlimit, Resource, Rlimit};
                for (resource, value) in [
                    (Resource::As, 768 * 1024 * 1024),
                    (Resource::Fsize, output_limit),
                    (Resource::Cpu, 10),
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
    let mut child = command
        .spawn()
        .map_err(|e| format!("El códec opcional del sistema no está disponible: {e}"))?;
    let started = Instant::now();
    let result = loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                break if status.success() {
                    Ok(())
                } else {
                    Err(
                        "El códec del sistema no pudo decodificar este archivo multimedia"
                            .to_string(),
                    )
                }
            }
            Err(error) => break Err(error.to_string()),
            Ok(None) => {}
        }
        if started.elapsed() >= timeout {
            break Err("El códec del sistema superó el límite de tiempo".into());
        }
        if output
            .metadata()
            .map(|m| m.len() > output_limit)
            .unwrap_or(true)
        {
            break Err("El códec del sistema superó el límite de salida".into());
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result?;
    use std::io::{Seek, SeekFrom};
    let mut output = output;
    output.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    let mut bytes = vec![];
    output
        .take(output_limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.is_empty() || bytes.len() as u64 > output_limit {
        return Err("El códec del sistema produjo una salida no válida".into());
    }
    Ok(bytes)
}

fn heif_command(path: &Path) -> Result<Command, String> {
    let mut command = Command::new("magick");
    command.stdin(File::open(path).map_err(|e| e.to_string())?);
    command.args([
        "-limit",
        "thread",
        "1",
        "-limit",
        "memory",
        "256MiB",
        "-limit",
        "map",
        "0",
        "-limit",
        "disk",
        "0",
        "-limit",
        "width",
        "32768",
        "-limit",
        "height",
        "32768",
        "-limit",
        "area",
        "32MP",
        "-limit",
        "time",
        "8",
        "-define",
        "heic:primary-image=true",
    ]);
    Ok(command)
}

fn heif_input() -> &'static str {
    // A fixed descriptor name prevents ImageMagick filename expansion, coder
    // injection, or an extra seekable-file copy for names supplied by the user.
    #[cfg(unix)]
    {
        "HEIC:/dev/stdin[0]"
    }
    #[cfg(not(unix))]
    {
        "HEIC:-[0]"
    }
}

pub(super) fn decode_heif(
    path: &Path,
    side: u32,
) -> Result<(image::DynamicImage, (u32, u32)), String> {
    // FFmpeg exposes HEIF alpha as a separate stream; libheif combines it and
    // applies item rotation/cropping correctly. Its primary image is explicit.
    let mut probe = heif_command(path)?;
    probe.args(["-ping", heif_input(), "-format", "%w %h", "info:"]);
    let bytes = run(probe, Duration::from_secs(4), 64 * 1024)?;
    let dimensions: Vec<u32> = std::str::from_utf8(&bytes)
        .map_err(|e| e.to_string())?
        .split_whitespace()
        .map(str::parse)
        .collect::<Result<_, _>>()
        .map_err(|_| "Las dimensiones HEIF no son válidas")?;
    if dimensions.len() != 2 {
        return Err("La imagen principal HEIF no es válida".into());
    }
    check_dimensions(
        dimensions[0],
        dimensions[1],
        u64::from(dimensions[0]) * u64::from(dimensions[1]) * 4,
    )?;
    let mut decoder = heif_command(path)?;
    decoder
        .arg(heif_input())
        .args(["-auto-orient", "-thumbnail"])
        .arg(format!("{side}x{side}>"))
        .args(["-strip", "-depth", "8", "PNG32:-"]);
    let bytes = run(decoder, Duration::from_secs(8), MAX_CACHED_FILE_BYTES)?;
    let image = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    Ok((image, (dimensions[0], dimensions[1])))
}

pub(super) fn decode(path: &Path, side: u32) -> Result<image::DynamicImage, String> {
    if matches!(extension(path).as_str(), "heic" | "heif" | "avif") {
        return decode_heif(path, side).map(|(image, _)| image);
    }
    let mut probe = command("ffprobe", path)?;
    probe
        .args([
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height",
            "-of",
            "json",
        ])
        .arg(path);
    let bytes = run(probe, Duration::from_secs(4), 64 * 1024)?;
    let info: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    let stream = &info["streams"][0];
    let width = stream["width"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .ok_or("Falta el ancho del contenido multimedia")?;
    let height = stream["height"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .ok_or("Falta la altura del contenido multimedia")?;
    check_dimensions(width, height, u64::from(width) * u64::from(height) * 4)?;
    let mut decoder = command("ffmpeg", path)?;
    decoder
        .arg("-i")
        .arg(path)
        .args([
            "-map",
            "0:v:0",
            "-an",
            "-sn",
            "-dn",
            "-frames:v",
            "1",
            "-threads",
            "1",
            "-filter_threads",
            "1",
            "-vf",
        ])
        .arg(format!(
            "scale=w='min({side},iw)':h='min({side},ih)':force_original_aspect_ratio=decrease"
        ))
        .args([
            "-c:v",
            "png",
            "-pix_fmt",
            "rgba",
            "-f",
            "image2pipe",
            "pipe:1",
        ]);
    let bytes = run(decoder, Duration::from_secs(8), MAX_CACHED_FILE_BYTES)?;
    image::load_from_memory_with_format(&bytes, image::ImageFormat::Png).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn child_deadline_and_output_limit_are_enforced() {
        let mut sleepy = Command::new("sleep");
        sleepy.arg("2");
        let before = Instant::now();
        assert!(run(sleepy, Duration::from_millis(30), 1024)
            .unwrap_err()
            .contains("límite de tiempo"));
        assert!(before.elapsed() < Duration::from_secs(1));
        let mut noisy = Command::new("head");
        noisy.args(["-c", "2000000", "/dev/zero"]);
        assert!(run(noisy, Duration::from_secs(2), 1024).is_err());
    }
    #[test]
    fn playlists_cannot_select_a_network_demuxer() {
        assert!(demuxer(Path::new("/tmp/stream.m3u8")).is_err());
        assert_eq!(
            demuxer(Path::new("/tmp/spaces ; $(echo bad).MP4")).unwrap(),
            "mov"
        );
    }
}
