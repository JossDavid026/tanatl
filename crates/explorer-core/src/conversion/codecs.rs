use super::{hardware::Engine, program, Format, Request};
use std::{
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    os::unix::{fs::FileExt, process::CommandExt},
    path::Path,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

pub(super) const OUTPUT: &str = "converted";
const MIB: u64 = 1024 * 1024;

#[derive(Clone, Copy)]
pub(super) struct Limits {
    pub threads: usize,
    pub memory_mib: usize,
    pub nice: i32,
    pub hardware: bool,
}

impl Limits {
    pub const PROBE: Self = Self {
        threads: 1,
        memory_mib: 1536,
        nice: 5,
        hardware: true,
    };
}
impl From<crate::performance::Budget> for Limits {
    fn from(b: crate::performance::Budget) -> Self {
        Self {
            threads: b.encoder_threads,
            memory_mib: b.conversion_memory_mib,
            nice: b.conversion_nice,
            hardware: b.hardware_encoding,
        }
    }
}

pub(super) fn extension(path: &Path) -> String {
    path.extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase()
}

pub(super) fn image(
    request: &Request,
    executable: &Path,
    source: &Path,
    input: &File,
    output: &Path,
    cancel: &AtomicBool,
    limits: Limits,
) -> Result<(), String> {
    let coder = match extension(source).as_str() {
        "png" => "PNG",
        "jpg" | "jpeg" => "JPEG",
        "webp" => "WEBP",
        "avif" | "heic" | "heif" => "HEIC",
        "tif" | "tiff" => "TIFF",
        "gif" => "GIF",
        "bmp" => "BMP",
        "ico" => "ICO",
        _ => return Err("Selecciona una imagen ráster compatible".into()),
    };
    let mut command = Command::new(executable);
    command
        .stdin(input.try_clone().map_err(io)?)
        .stdout(File::create_new(output).map_err(io)?);
    command.args([
        "-limit",
        "thread",
        &limits.threads.to_string(),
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
        "40MP",
        "-define",
        "heic:primary-image=true",
    ]);
    command
        .arg(format!("{coder}:/dev/stdin[0]"))
        .arg("-auto-orient");
    if let Some(side) = request.max_dimension {
        command.arg("-resize").arg(format!("{side}x{side}>"));
    }
    let format = match request.format {
        Format::Png => {
            command.arg("-define").arg(format!(
                "png:compression-level={}",
                (request.quality / 11).min(9)
            ));
            "PNG"
        }
        Format::Jpeg => {
            command.args(["-background", "white", "-alpha", "remove", "-alpha", "off"]);
            "JPEG"
        }
        Format::Webp => "WEBP",
        Format::Avif => "AVIF",
        Format::Tiff => {
            command.args(["-compress", "Zip"]);
            "TIFF"
        }
        _ => return Err("Formato de imagen inválido".into()),
    };
    command
        .args(["-strip", "-quality"])
        .arg(request.quality.to_string());
    command.arg(format!("{format}:/dev/stdout"));
    run(
        &mut command,
        cancel,
        Duration::from_secs(120),
        256 * MIB,
        limits,
        || {},
    )
}

fn media_demuxer(source: &Path) -> Result<&'static str, String> {
    Ok(match extension(source).as_str() {
        "mp4" | "mov" | "m4v" | "m4a" | "3gp" => "mov",
        "mkv" | "webm" | "mka" => "matroska",
        "avi" => "avi",
        "wmv" | "wma" => "asf",
        "flv" => "flv",
        "mpg" | "mpeg" => "mpeg",
        "ts" | "m2ts" => "mpegts",
        "mp3" => "mp3",
        "aac" => "aac",
        "wav" => "wav",
        "flac" => "flac",
        "ogg" | "opus" | "oga" => "ogg",
        _ => return Err("El archivo no es un contenedor de audio o video compatible".into()),
    })
}

fn media_input(command: &mut Command, input: &File, demuxer: &str) -> Result<(), String> {
    command.stdin(input.try_clone().map_err(io)?);
    command.args([
        "-v",
        "error",
        "-max_alloc",
        "134217728",
        "-protocol_whitelist",
        "file",
        "-probesize",
        "8388608",
        "-analyzeduration",
        "3000000",
        "-f",
        demuxer,
    ]);
    if demuxer == "mov" {
        command.args(["-enable_drefs", "0", "-use_absolute_path", "0"]);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn media(
    request: &Request,
    executable: &Path,
    source: &Path,
    input: &File,
    cwd: &Path,
    cancel: &AtomicBool,
    limits: Limits,
    gpu: Option<&Engine>,
    mut progress: impl FnMut(u8),
) -> Result<(), String> {
    let (mut command, duration, muxer) =
        media_command(request, executable, source, input, cancel, limits, gpu)?;
    let progress_file = tempfile::tempfile().map_err(io)?;
    command
        .current_dir(cwd)
        .stdout(progress_file.try_clone().map_err(io)?);
    command.args(["-stats_period", "0.3", "-progress", "pipe:1"]);
    command.args([
        "-threads",
        &limits.threads.to_string(),
        "-threads:a",
        "1",
        "-f",
        muxer,
        OUTPUT,
    ]);
    let mut offset = 0;
    let mut pending = Vec::new();
    let mut last = None;
    run(
        &mut command,
        cancel,
        Duration::from_secs(3600),
        16_u64 << 30,
        limits,
        || {
            if let Some(duration) = duration {
                if let Some(value) =
                    read_progress(&progress_file, &mut offset, &mut pending, duration)
                {
                    if Some(value) != last {
                        last = Some(value);
                        progress(value);
                    }
                }
            }
        },
    )?;
    // The child worked in a private directory; only its one output is expected.
    fs::metadata(cwd.join(OUTPUT)).map_err(io)?;
    Ok(())
}

pub(super) fn check_engine(
    request: &Request,
    source: &Path,
    cancel: &AtomicBool,
    limits: Limits,
    gpu: &Engine,
) -> Result<(), String> {
    let input = crate::analysis::regular_file(source).map_err(io)?;
    let size = input.metadata().map_err(io)?.len();
    if size == 0 || size > 64_u64 << 30 {
        return Err("Origen vacío o demasiado grande".into());
    }
    let exe = program("ffmpeg").ok_or("Falta FFmpeg")?;
    let (mut cmd, _, _) = media_command(request, &exe, source, &input, cancel, limits, Some(gpu))?;
    cmd.stdout(Stdio::null()).args([
        "-an",
        "-frames:v",
        "1",
        "-threads",
        &limits.threads.to_string(),
        "-f",
        "null",
        "-",
    ]);
    run(&mut cmd, cancel, Duration::from_secs(6), MIB, limits, || {})
}

fn media_command(
    request: &Request,
    executable: &Path,
    source: &Path,
    input: &File,
    cancel: &AtomicBool,
    limits: Limits,
    gpu: Option<&Engine>,
) -> Result<(Command, Option<u64>, &'static str), String> {
    let demuxer = media_demuxer(source)?;
    let (duration, input_codec) = stream_info(input, demuxer, cancel, limits);
    let mut command = Command::new(executable);
    command.args(["-nostdin", "-n", "-xerror", "-abort_on", "empty_output"]);
    let decode = gpu.filter(|g| input_codec.as_deref().is_some_and(|c| g.can_decode(c)));
    if let Some(engine) = gpu {
        engine.configure_device(&mut command, decode.is_some());
    }
    media_input(&mut command, input, demuxer)?;
    command.args([
        "-threads",
        "1",
        "-max_pixels",
        "33554432",
        "-i",
        "/proc/self/fd/0",
        "-filter_threads",
        "1",
        "-sn",
        "-dn",
        "-map_metadata",
        "-1",
        "-map_chapters",
        "-1",
    ]);
    let muxer = if request.format.video() {
        select_video(request, &mut command, gpu, decode.is_some())
    } else {
        select_audio(request, &mut command)?
    };
    Ok((command, duration, muxer))
}

fn select_video(
    request: &Request,
    command: &mut Command,
    gpu: Option<&Engine>,
    decode: bool,
) -> &'static str {
    command.args(["-map", "0:v:0", "-map", "0:a:0?"]);
    let height = match request.max_dimension {
        Some(ceiling) => format!("2*trunc(min(ih\\,{ceiling})/2)"),
        None => "2*trunc(ih/2)".into(),
    };
    let scale = format!("scale=-2:{height}");
    if let Some(engine) = gpu {
        engine.configure_output(
            command,
            &scale,
            decode,
            request.quality,
            request.bitrate_kbps,
        );
        let (muxer, audio) = match request.format {
            Format::Webm => ("webm", "libopus"),
            Format::Mp4 => {
                command.args(["-movflags", "+faststart"]);
                ("mp4", "aac")
            }
            _ => ("matroska", "aac"),
        };
        command.args(["-c:a", audio, "-b:a", "160k"]);
        return muxer;
    }
    command.arg("-vf").arg(scale);
    let (muxer, crf) = match request.codec() {
        "vp9" => {
            command.args([
                "-c:v",
                "libvpx-vp9",
                "-b:v",
                "0",
                "-deadline",
                "good",
                "-cpu-used",
                "4",
                "-c:a",
                "libopus",
                "-b:a",
                "128k",
            ]);
            (
                if request.format == Format::Mkv {
                    "matroska"
                } else {
                    "webm"
                },
                45 - 30 * u32::from(request.quality) / 100,
            )
        }
        _ => {
            command.args([
                "-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p", "-c:a", "aac",
                "-b:a", "160k",
            ]);
            if request.format == Format::Mp4 {
                command.args(["-movflags", "+faststart"]);
                ("mp4", 36 - 20 * u32::from(request.quality) / 100)
            } else {
                ("matroska", 36 - 20 * u32::from(request.quality) / 100)
            }
        }
    };
    if let Some(rate) = request.bitrate_kbps {
        command.arg("-b:v").arg(format!("{rate}k"));
    } else {
        command.arg("-crf").arg(crf.to_string());
    }
    muxer
}

fn select_audio(request: &Request, command: &mut Command) -> Result<&'static str, String> {
    command.args(["-map", "0:a:0", "-vn"]);
    let (codec, muxer) = match request.format {
        Format::Mp3 => ("libmp3lame", "mp3"),
        Format::Flac => ("flac", "flac"),
        Format::Wav => ("pcm_s16le", "wav"),
        Format::Ogg => ("libvorbis", "ogg"),
        Format::Opus => ("libopus", "opus"),
        Format::Aac => ("aac", "adts"),
        _ => return Err("Formato de audio inválido".into()),
    };
    command.args(["-c:a", codec]);
    if request.format == Format::Flac {
        command
            .arg("-compression_level")
            .arg((u32::from(request.quality) * 12 / 100).to_string());
    }
    if matches!(
        request.format,
        Format::Mp3 | Format::Ogg | Format::Opus | Format::Aac
    ) {
        let kbps = request
            .bitrate_kbps
            .unwrap_or(64 + (u32::from(request.quality) * 192 / 100));
        command.arg("-b:a").arg(format!("{kbps}k"));
    }
    Ok(muxer)
}

fn probe_fields(
    input: &File,
    demuxer: &str,
    cancel: &AtomicBool,
    limits: Limits,
    fields: &str,
) -> Option<serde_json::Value> {
    let mut command = Command::new(program("ffprobe")?);
    let mut file = tempfile::tempfile().ok()?;
    command.stdout(file.try_clone().ok()?);
    media_input(&mut command, input, demuxer).ok()?;
    command.args([
        "-select_streams",
        "v:0",
        "-show_entries",
        fields,
        "-of",
        "json",
        "/proc/self/fd/0",
    ]);
    run(
        &mut command,
        cancel,
        Duration::from_secs(4),
        MIB,
        limits,
        || {},
    )
    .ok()?;
    file.seek(SeekFrom::Start(0)).ok()?;
    serde_json::from_reader(file.take(8192)).ok()
}

pub(crate) fn audio_tags(source: &Path, cancel: &AtomicBool) -> Option<(String, String)> {
    let input = crate::analysis::regular_file(source).ok()?;
    if input.metadata().ok()?.len() > 64_u64 << 30 {
        return None;
    }
    let data = probe_fields(
        &input,
        media_demuxer(source).ok()?,
        cancel,
        Limits::PROBE,
        "format_tags=artist,album",
    )?;
    let tags = data["format"]["tags"].as_object()?;
    let read = |name: &str| {
        tags.iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .and_then(|(_, value)| value.as_str())
            .filter(|s| s.len() <= 256)
            .unwrap_or("")
            .to_owned()
    };
    Some((read("artist"), read("album")))
}

fn stream_info(
    input: &File,
    demuxer: &str,
    cancel: &AtomicBool,
    limits: Limits,
) -> (Option<u64>, Option<String>) {
    let info = probe_fields(
        input,
        demuxer,
        cancel,
        limits,
        "format=duration:stream=codec_name,pix_fmt",
    )
    .unwrap_or_default();
    let duration = info["format"]["duration"]
        .as_str()
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|s| s.is_finite() && *s > 0.)
        .map(|s| (s * 1_000_000.) as u64)
        .filter(|n| *n != 0);
    let video = &info["streams"][0];
    let codec = video["codec_name"]
        .as_str()
        .filter(|_| video["pix_fmt"] == "yuv420p")
        .map(str::to_owned);
    (duration, codec)
}

fn read_progress(
    file: &File,
    offset: &mut u64,
    pending: &mut Vec<u8>,
    duration: u64,
) -> Option<u8> {
    let mut bytes = [0; 4096];
    let read = file.read_at(&mut bytes, *offset).ok()?;
    *offset += read as u64;
    pending.extend_from_slice(&bytes[..read]);
    let end = pending.iter().rposition(|b| *b == b'\n')?;
    let value = pending[..end]
        .split(|b| *b == b'\n')
        .rev()
        .find_map(|line| {
            std::str::from_utf8(line.strip_prefix(b"out_time_us=")?)
                .ok()?
                .trim()
                .parse::<u64>()
                .ok()
        });
    pending.drain(..=end);
    value.map(|micros| (micros.saturating_mul(100) / duration).min(99) as u8)
}

pub(super) fn run(
    command: &mut Command,
    cancel: &AtomicBool,
    timeout: Duration,
    max_file: u64,
    limits: Limits,
    mut poll: impl FnMut(),
) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("Conversión cancelada".into());
    }
    let error_file = tempfile::tempfile().map_err(io)?;
    command
        .process_group(0)
        .stderr(Stdio::from(error_file.try_clone().map_err(io)?))
        .env("LC_ALL", "C");
    // Only async-signal-safe resource-limit syscalls run after fork.
    unsafe {
        command.pre_exec(move || {
            use rustix::process::{setrlimit, Resource, Rlimit};
            rustix::process::nice(limits.nice)?;
            for (resource, value) in [
                (Resource::As, limits.memory_mib as u64 * MIB),
                (Resource::Fsize, max_file),
                (Resource::Cpu, timeout.as_secs()),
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
    let mut child = command
        .spawn()
        .map_err(|error| format!("No se pudo iniciar el conversor: {error}"))?;
    let start = Instant::now();
    let cause = loop {
        poll();
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => {
                let mut buf = [0; 600];
                let n = error_file.read_at(&mut buf, 0).map_err(io)?;
                let detail: String = String::from_utf8_lossy(&buf[..n])
                    .chars()
                    .filter(|c| !c.is_control() || c.is_whitespace())
                    .collect();
                return Err(format!(
                    "No se pudo convertir el archivo ({status}): {}",
                    detail.trim()
                ));
            }
            Ok(None) => {}
            Err(error) => break error.to_string(),
        }
        if cancel.load(Ordering::Relaxed) {
            break "Conversión cancelada".into();
        }
        if start.elapsed() >= timeout {
            break "La conversión superó el límite de tiempo".into();
        }
        std::thread::sleep(Duration::from_millis(35));
    };
    if let Some(pid) = rustix::process::Pid::from_raw(child.id() as i32) {
        let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
    }
    let _ = child.kill();
    let _ = child.wait();
    Err(cause)
}

fn io(error: std::io::Error) -> String {
    error.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_terminates_the_converter_without_waiting_for_its_timeout() {
        let cancel = AtomicBool::new(false);
        let start = Instant::now();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(150));
                cancel.store(true, Ordering::Relaxed);
            });
            let error = run(
                Command::new("sleep").arg("5"),
                &cancel,
                Duration::from_secs(6),
                MIB,
                Limits::PROBE,
                || {},
            )
            .unwrap_err();
            assert_eq!(error, "Conversión cancelada");
        });
        assert!(start.elapsed() < Duration::from_secs(3));
    }
}
