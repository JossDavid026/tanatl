use super::{codecs::Limits, *};
use std::{io::Write, process::Command};
use zip::{write::SimpleFileOptions, ZipWriter};

fn job(source: &Path, destination: &Path, format: &str) -> Request {
    serde_json::from_value(json!({"sources":[source],"destination":destination,"format":format,"conflict":"keepBoth","quality":80})).unwrap()
}

fn package(path: &Path, entries: &[(&str, &str)]) {
    let mut zip = ZipWriter::new(File::create_new(path).unwrap());
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for &(name, data) in entries {
        zip.start_file(name, options).unwrap();
        zip.write_all(data.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
}

fn opendocument(path: &Path, kind: &str, body: &str, script: bool) {
    let mime = format!("application/vnd.oasis.opendocument.{kind}");
    let manifest = format!(
        r#"<manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0" manifest:version="1.2"><manifest:file-entry manifest:full-path="/" manifest:media-type="{mime}"/><manifest:file-entry manifest:full-path="content.xml" manifest:media-type="text/xml"/></manifest:manifest>"#
    );
    let content = format!(
        r#"<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" xmlns:draw="urn:oasis:names:tc:opendocument:xmlns:drawing:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" office:version="1.2"><office:body>{body}</office:body></office:document-content>"#
    );
    let mut entries = vec![
        ("mimetype", mime.as_str()),
        ("META-INF/manifest.xml", manifest.as_str()),
        ("content.xml", content.as_str()),
    ];
    if script {
        entries.push(("Basic/Standard/Module1.xml", ""));
    }
    package(path, &entries);
}

fn odt(path: &Path, script: bool) {
    opendocument(
        path,
        "text",
        "<office:text><text:p>Informe de Tanatl</text:p></office:text>",
        script,
    );
}

#[test]
fn document_with_macro_is_rejected_without_publishing() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("prueba.odt");
    odt(&source, true);
    assert!(
        documents::validate_package(&File::open(source).unwrap(), "odt")
            .unwrap_err()
            .contains("macros")
    );
    assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
}

#[test]
fn real_office_converts_pdf_and_roundtrips_writer() {
    if !documents::available() {
        eprintln!("LibreOffice y bubblewrap ausentes");
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("original [1].odt");
    odt(&source, false);
    let original = fs::read(&source).unwrap();
    let convert = |src, fmt| {
        let report = run(
            &job(src, temp.path(), fmt),
            &AtomicBool::new(false),
            |_, _, _| {},
        )
        .unwrap();
        assert!(report.errors.is_empty(), "{}", json!(report.errors));
        report.outputs[0].clone()
    };
    let pdf = convert(&source, "pdf");
    assert!(fs::read(pdf).unwrap().starts_with(b"%PDF-"));
    let docx = convert(&source, "docx");
    assert!(fs::read(convert(&docx, "pdf"))
        .unwrap()
        .starts_with(b"%PDF-"));
    let copy = convert(&docx, "odt");
    assert!(copy.ends_with("original [1] (2).odt"));
    assert_eq!(fs::read(source).unwrap(), original);
}

#[test]
fn concurrent_publication_keeps_both_files_and_preserves_input() {
    if program("magick").is_none() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("nombre.png");
    image::RgbaImage::new(80, 80).save(&source).unwrap();
    let original = fs::read(&source).unwrap();
    let task = job(&source, temp.path(), "png");
    let resources = Resources::default();
    resources.configure(&json!({"performance":"power"}));
    let convert = || run_managed(&task, &resources, &AtomicBool::new(false), |_, _, _| {}).unwrap();
    let (one, two) = std::thread::scope(|s| {
        let first = s.spawn(convert);
        (convert(), first.join().unwrap())
    });
    assert_eq!((one.outputs.len(), two.outputs.len()), (1, 1));
    assert_ne!(one.outputs, two.outputs);
    assert_eq!(fs::read(source).unwrap(), original);
    assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 3);
}

#[test]
fn hardware_plan_requires_verified_codec_and_device() {
    let temp = tempfile::tempdir().unwrap();
    let fake = temp.path().join("archivo.mp4");
    let mut task = job(&fake, temp.path(), "mp4");
    task.engine = Some("dispositivo-inexistente".into());
    assert!(run(&task, &AtomicBool::new(false), |_, _, _| {}).is_err());
    task.video_codec = Some("vp9".into());
    assert!(task.validate().is_err());
    let engines = hardware::capabilities(Resources::default().budget()).engines;
    eprintln!("Motores verificados: {}", json!(engines));
    if engines.is_empty() {
        return;
    }
    let source = temp.path().join("clip.mp4");
    assert!(Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=320x240:r=12:d=1",
            "-c:v",
            "libx264",
            "-threads",
            "1"
        ])
        .arg(&source)
        .status()
        .unwrap()
        .success());
    for engine in engines {
        let format = if engine.codec == "vp9" { "webm" } else { "mp4" };
        let mut task = job(&source, temp.path(), format);
        task.engine = Some(engine.id.clone());
        task.max_dimension = Some(128);
        let report = run(&task, &AtomicBool::new(false), |_, _, _| {}).unwrap();
        assert!(
            report.errors.is_empty(),
            "{}: {}",
            engine.id,
            json!(report.errors)
        );
        let probe = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-show_entries",
                "stream=height,codec_name",
                "-of",
                "json",
            ])
            .arg(&report.outputs[0])
            .output()
            .unwrap();
        let info: Value = serde_json::from_slice(&probe.stdout).unwrap();
        assert_eq!(info["streams"][0]["height"], 128);
        assert_eq!(info["streams"][0]["codec_name"], engine.codec);
    }
}

#[test]
fn real_ffmpeg_can_be_cancelled_while_encoding() {
    let Some(exe) = program("ffmpeg") else {
        return;
    };
    let cancel = AtomicBool::new(false);
    let mut cmd = Command::new(exe);
    cmd.args([
        "-v",
        "error",
        "-re",
        "-f",
        "lavfi",
        "-i",
        "color=s=64x64:r=4",
        "-t",
        "30",
        "-threads",
        "1",
        "-c:v",
        "libx264",
        "-f",
        "null",
        "-",
    ]);
    let start = std::time::Instant::now();
    let err = codecs::run(
        &mut cmd,
        &cancel,
        std::time::Duration::from_secs(10),
        1 << 20,
        Limits::PROBE,
        || {
            if start.elapsed().as_millis() > 200 {
                cancel.store(true, Ordering::Relaxed);
            }
        },
    )
    .unwrap_err();
    assert!(err.contains("cancelada"));
    assert!(start.elapsed().as_secs() < 3);
}

#[test]
fn only_the_affected_office_build_reports_a_spreadsheet_limitation() {
    let temp = tempfile::tempdir().unwrap();
    let program = temp.path().join("program");
    fs::create_dir(&program).unwrap();
    assert!(documents::calc_limitation(temp.path()).is_none());
    let version = program.join("versionrc");
    fs::write(
        &version,
        "[Version]\nbuildid=2c87e51eeaa2b413ff4ae097b2705eea1995d8e5\n",
    )
    .unwrap();
    assert!(documents::calc_limitation(temp.path()).is_some());
    fs::write(version, "[Version]\nbuildid=another-revision\n").unwrap();
    assert!(documents::calc_limitation(temp.path()).is_none());
}

#[test]
fn real_office_exports_calc_and_impress_inputs() {
    if !documents::available() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let ods = root.path().join("tabla.ods");
    opendocument(
        &ods,
        "spreadsheet",
        r#"<office:spreadsheet><table:table table:name="Datos"><table:table-row><table:table-cell office:value-type="string"><text:p>Tanatl</text:p></table:table-cell></table:table-row></table:table></office:spreadsheet>"#,
        false,
    );
    let odp = root.path().join("diapositivas.odp");
    opendocument(
        &odp,
        "presentation",
        r#"<office:presentation><draw:page draw:name="Página 1"><draw:frame><draw:text-box><text:p>Tanatl</text:p></draw:text-box></draw:frame></draw:page></office:presentation>"#,
        false,
    );
    let xlsx = root.path().join("tabla.xlsx");
    let pptx = root.path().join("diapositivas.pptx");
    fs::write(&xlsx, include_bytes!("../../tests/fixtures/tabla.xlsx")).unwrap();
    fs::write(
        &pptx,
        include_bytes!("../../tests/fixtures/diapositivas.pptx"),
    )
    .unwrap();
    for src in [ods, xlsx, odp, pptx] {
        let report = run(
            &job(&src, root.path(), "pdf"),
            &AtomicBool::new(false),
            |_, _, _| {},
        )
        .unwrap();
        if matches!(codecs::extension(&src).as_str(), "ods" | "xlsx") {
            if let Some(reason) = documents::calc_limitation(&documents::installation().unwrap()) {
                assert!(report.outputs.is_empty());
                assert_eq!(report.errors[0].message, reason);
                assert!(!src.with_extension("pdf").exists());
                continue;
            }
        }
        assert!(
            report.errors.is_empty(),
            "{src:?}: {}",
            json!(report.errors)
        );
        assert!(fs::read(&report.outputs[0]).unwrap().starts_with(b"%PDF-"));
    }
}

#[test]
fn missing_optional_converters_are_reported() {
    const TEST: &str = "conversion::verification::missing_optional_converters_are_reported";
    if std::env::var_os("TANATL_TEST_NO_CONVERTERS").is_none() {
        let empty = tempfile::tempdir().unwrap();
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST])
            .env("PATH", empty.path())
            .env("TANATL_TEST_NO_CONVERTERS", "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let caps = capabilities();
    assert_eq!(caps["images"], false);
    assert_eq!(caps["audioVideo"], false);
    assert_eq!(caps["documents"], false);
    let video = video_engines(&Resources::default());
    assert_eq!(video["engines"], json!([]));
    assert_eq!(video["cpu"], json!([]));
}
