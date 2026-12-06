//! Probe only fixed device nodes and encoders, using the same filters and
//! subprocess restrictions as conversion. No user paths are used in a probe.
use super::{
    codecs::{run, Limits},
    program,
};
use serde::Serialize;
use std::{
    fs,
    path::Path,
    process::{Command, Stdio},
    sync::{atomic::AtomicBool, Mutex},
    time::{Duration, Instant},
};

#[derive(Clone, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Api {
    Vaapi,
    Qsv,
    Nvenc,
}

#[derive(Clone, Serialize)]
pub(super) struct Engine {
    pub id: String,
    pub device: String,
    api: Api,
    encoder: String,
    pub codec: String,
    decoders: Vec<String>,
}

impl Engine {
    pub fn can_decode(&self, codec: &str) -> bool {
        self.decoders.iter().any(|s| s == codec)
    }

    pub fn configure_device(&self, cmd: &mut Command, decode: bool) {
        let (device, method) = match self.api {
            Api::Vaapi => (format!("vaapi=tan:{}", self.device), "vaapi"),
            Api::Qsv => {
                cmd.arg("-init_hw_device")
                    .arg(format!("vaapi=display:{}", self.device));
                ("qsv=tan@display".into(), "qsv")
            }
            Api::Nvenc => (
                format!("cuda=tan:{}", self.device.trim_start_matches("cuda:")),
                "cuda",
            ),
        };
        cmd.args(["-init_hw_device", &device, "-filter_hw_device", "tan"]);
        if decode {
            cmd.args([
                "-hwaccel",
                method,
                "-hwaccel_device",
                "tan",
                "-hwaccel_output_format",
                method,
            ]);
        }
    }

    pub fn configure_output(
        &self,
        cmd: &mut Command,
        scale: &str,
        decode: bool,
        quality: u8,
        bitrate: Option<u32>,
    ) {
        let download = if decode {
            "hwdownload,format=nv12,"
        } else {
            ""
        };
        cmd.arg("-vf").arg(format!(
            "{download}{scale},format=nv12,hwupload=extra_hw_frames=8"
        ));
        cmd.args(["-c:v", &self.encoder]);
        if let Some(rate) = bitrate {
            cmd.arg("-b:v").arg(format!("{rate}k"));
        } else {
            let quality = (36 - 20 * u32::from(quality) / 100).to_string();
            match self.api {
                Api::Vaapi => {
                    cmd.args(["-rc_mode", "CQP", "-qp", &quality]);
                }
                Api::Qsv => {
                    cmd.args(["-global_quality", &quality]);
                }
                Api::Nvenc => {
                    cmd.args(["-rc", "constqp", "-qp", &quality]);
                }
            }
        }
    }
}

const TTL: Duration = Duration::from_secs(300);
#[derive(Clone, Serialize, Default)]
pub(super) struct Capabilities {
    pub engines: Vec<Engine>,
    pub cpu: Vec<String>,
}
struct Cached {
    when: Instant,
    memory: usize,
    hardware: bool,
    result: Capabilities,
}
static CACHE: Mutex<Option<Cached>> = Mutex::new(None);

pub(super) fn capabilities(budget: crate::performance::Budget) -> Capabilities {
    let memory = budget.conversion_memory_mib.min(1536);
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(entry) = &*cache {
        if entry.when.elapsed() < TTL
            && entry.memory == memory
            && entry.hardware == budget.hardware_encoding
        {
            return entry.result.clone();
        }
    }
    let limits = Limits {
        memory_mib: memory,
        ..Limits::PROBE
    };
    let result = probe(limits, budget.hardware_encoding).unwrap_or_default();
    *cache = Some(Cached {
        when: Instant::now(),
        memory,
        hardware: budget.hardware_encoding,
        result: result.clone(),
    });
    result
}

pub(super) fn resolve(
    id: &str,
    codec: &str,
    budget: crate::performance::Budget,
) -> Result<Engine, String> {
    capabilities(budget).engines.into_iter().find(|e| e.id == id && e.codec == codec)
        .ok_or_else(|| "El dispositivo o el codificador ya no está disponible para este formato. Revisa el motor de conversión.".into())
}

fn check(cmd: &mut Command, limits: Limits, start: Instant) -> bool {
    let time = Duration::from_secs(12)
        .saturating_sub(start.elapsed())
        .min(Duration::from_secs(3));
    if time.is_zero() {
        return false;
    }
    cmd.stdin(Stdio::null()).stdout(Stdio::null());
    run(cmd, &AtomicBool::new(false), time, 2 << 20, limits, || {}).is_ok()
}

fn ffmpeg(path: &Path) -> Command {
    let mut cmd = Command::new(path);
    cmd.args([
        "-v",
        "error",
        "-nostdin",
        "-n",
        "-xerror",
        "-filter_threads",
        "1",
        "-threads",
        "1",
    ]);
    cmd
}

fn probe(limits: Limits, hardware: bool) -> Option<Capabilities> {
    let start = Instant::now();
    let exe = program("ffmpeg")?;
    let dir = tempfile::tempdir().ok()?;
    let mut caps = Capabilities::default();
    for (codec, encoder) in [("h264", "libx264"), ("vp9", "libvpx-vp9")] {
        let mut cmd = ffmpeg(&exe);
        cmd.args([
            "-f",
            "lavfi",
            "-i",
            "color=s=128x128:r=1",
            "-frames:v",
            "2",
            "-c:v",
            encoder,
            "-threads",
            "1",
        ])
        .arg(dir.path().join(format!("{codec}.mkv")));
        if check(&mut cmd, limits, start) {
            caps.cpu.push(codec.into());
        }
    }
    if !hardware {
        return Some(caps);
    }
    let mut devices = Vec::new();
    for node in 128..136 {
        let device = format!("/dev/dri/renderD{node}");
        if fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&device)
            .is_err()
        {
            continue;
        }
        devices.push((Api::Vaapi, device.clone()));
        if fs::read_to_string(format!("/sys/class/drm/renderD{node}/device/vendor"))
            .is_ok_and(|s| s.trim() == "0x8086")
        {
            devices.push((Api::Qsv, device));
        }
    }
    for node in 0..4 {
        if Path::new(&format!("/dev/nvidia{node}")).exists() {
            devices.push((Api::Nvenc, format!("cuda:{node}")));
        }
    }
    for (api, device) in devices {
        let suffix = match api {
            Api::Vaapi => "vaapi",
            Api::Qsv => "qsv",
            Api::Nvenc => "nvenc",
        };
        let mut compatible = Vec::new();
        for codec in ["h264", "vp9"] {
            if api == Api::Nvenc && codec == "vp9" {
                continue;
            }
            let encoder = format!("{codec}_{suffix}");
            let engine = Engine {
                id: format!("{encoder}@{device}"),
                api: api.clone(),
                device: device.clone(),
                encoder,
                codec: codec.into(),
                decoders: Vec::new(),
            };
            let mut cmd = ffmpeg(&exe);
            engine.configure_device(&mut cmd, false);
            cmd.args(["-f", "lavfi", "-i", "color=s=128x128:r=1", "-frames:v", "2"]);
            engine.configure_output(&mut cmd, "scale=-2:128", false, 80, None);
            cmd.args(["-threads", "1", "-f", "null", "-"]);
            if check(&mut cmd, limits, start) {
                compatible.push(engine);
            }
        }
        if let Some(first) = compatible.first() {
            let mut decoders = Vec::new();
            for codec in &caps.cpu {
                let sample = dir.path().join(format!("{codec}.mkv"));
                let mut decode = ffmpeg(&exe);
                first.configure_device(&mut decode, true);
                decode.arg("-i").arg(&sample).args([
                    "-vf",
                    "hwdownload,format=nv12",
                    "-frames:v",
                    "2",
                    "-threads",
                    "1",
                    "-f",
                    "null",
                    "-",
                ]);
                if check(&mut decode, limits, start) {
                    decoders.push(codec.to_owned());
                }
            }
            for engine in &mut compatible {
                engine.decoders.clone_from(&decoders);
            }
            caps.engines.extend(compatible);
        }
    }
    Some(caps)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversion::{convert_one, Request};
    use serde_json::json;

    #[test]
    fn failed_device_leaves_destination_empty_until_cpu_is_requested() {
        let Some(exe) = program("ffmpeg") else { return };
        let root = tempfile::tempdir().unwrap();
        let output = root.path().join("salida");
        fs::create_dir(&output).unwrap();
        let source = root.path().join("video.mp4");
        let created = ffmpeg(&exe)
            .args([
                "-f",
                "lavfi",
                "-i",
                "color=s=64x64:r=4",
                "-frames:v",
                "2",
                "-threads",
                "1",
                "-c:v",
                "libx264",
            ])
            .arg(&source)
            .status()
            .unwrap();
        assert!(created.success());
        let original = fs::read(&source).unwrap();
        let request:Request=serde_json::from_value(json!({"sources":[source],"destination":output,"format":"mp4","conflict":"keepBoth","quality":80})).unwrap();
        let failed = Engine {
            id: "prueba".into(),
            device: root
                .path()
                .join("dispositivo-ausente")
                .to_string_lossy()
                .into_owned(),
            api: Api::Vaapi,
            encoder: "h264_vaapi".into(),
            codec: "h264".into(),
            decoders: vec![],
        };
        let folder = crate::search::open_directory(&output).unwrap();
        let cancel = AtomicBool::new(false);
        assert!(convert_one(
            &request,
            &exe,
            Limits::PROBE,
            Some(&failed),
            &source,
            &output,
            &folder,
            &cancel,
            |_| {}
        )
        .is_err());
        assert_eq!(fs::read_dir(&output).unwrap().count(), 0);
        assert!(convert_one(
            &request,
            &exe,
            Limits::PROBE,
            None,
            &source,
            &output,
            &folder,
            &cancel,
            |_| {}
        )
        .unwrap()
        .is_some());
        assert_eq!(fs::read(source).unwrap(), original);
    }
}
