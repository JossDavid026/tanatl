use super::*;
use std::{os::unix::fs::symlink, process::Command};

fn open(root: &Path) -> TransferManager {
    TransferManager::open(
        Arc::new(crate::history::History::default()),
        Some(root.join("journal")),
    )
    .unwrap()
}
fn fixture() -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    for child in ["in", "out"] {
        fs::create_dir(temp.path().join(child)).unwrap();
    }
    fs::write(temp.path().join("in/report"), b"the selected original").unwrap();
    temp
}
#[test]
fn crash_child() {
    let Some(root) = std::env::var_os("TANATL_TEST_TX_ROOT") else {
        return;
    };
    let root = PathBuf::from(root);
    let destination = std::env::var_os("TANATL_TEST_DEST")
        .map(PathBuf::from)
        .unwrap();
    let action = std::env::var("TANATL_TEST_ACTION").unwrap();
    if action == "automation" {
        let core = test_core(&root);
        let spec = spec(&root);
        let id = core.call("automationSave", json!([spec])).unwrap()["id"].clone();
        let preview = crate::automation::simulate(
            &core,
            &serde_json::from_value(spec).unwrap(),
            &AtomicBool::new(false),
            |_, _| {},
        )
        .unwrap();
        core.call("automationRun", json!([preview["runToken"], id, 1, false]))
            .unwrap();
        thread::sleep(Duration::from_secs(5));
        panic!("No se interrumpió la regla");
    }
    let manager = open(&root);
    manager
        .start(
            &json!({"action":action,"destination":destination,"sources":[root.join("in/report")]}),
        )
        .unwrap();
    for _ in 0..500 {
        thread::sleep(Duration::from_millis(10));
    }
    panic!("La fase solicitada no se alcanzó");
}
fn crash(root: &Path, dest: &Path, action: &str, phase: &str) {
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "transfers::recovery_tests::crash_child",
            "--nocapture",
        ])
        .env("TANATL_TEST_TX_ROOT", root)
        .env("TANATL_TEST_DEST", dest)
        .env("TANATL_TEST_ACTION", action)
        .env("TANATL_TEST_CRASH_AT", phase)
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(83),
        "{phase} · {}",
        String::from_utf8_lossy(&output.stderr)
    );
}
fn wait(m: &TransferManager, expected: &str) -> Value {
    super::tests::wait_state(m, "transfer-1", expected)
}
fn retry(m: &TransferManager) -> Result<Value, String> {
    m.call("transferRetry", &[json!("transfer-1")]).unwrap()
}
#[test]
fn real_exit_at_publication_is_reconciled_once_even_with_concurrent_windows() {
    for phase in ["PublicationGap", "DestinationPublished"] {
        let temp = fixture();
        let root = temp.path();
        crash(root, &root.join("out"), "copy", phase);
        let manager = open(root);
        let secondary = open(root);
        assert!(secondary.start(&json!({"sources":[root.join("in/report")],"destination":root.join("out"),"action":"copy"})).is_err());
        let (a, b) = thread::scope(|s| {
            let a = s.spawn(|| retry(&manager));
            (retry(&manager), a.join().unwrap())
        });
        assert_ne!(a.is_ok(), b.is_ok());
        assert_eq!(wait(&manager, "completed")["results"][0]["recovered"], true);
        assert!(retry(&manager).is_err());
        assert!(!root.join("journal/transfer-1.json").exists());
        assert_eq!(
            fs::read(root.join("out/report")).unwrap(),
            fs::read(root.join("in/report")).unwrap()
        );
        drop(manager);
        assert!(super::tests::list(&open(root)).is_empty());
    }
}
#[test]
fn changed_entries_mounts_and_symlinks_require_review_after_process_exit() {
    for change in [
        "source",
        "contents",
        "sourceLink",
        "ancestor",
        "dst",
        "mount",
        "foreignPublished",
        "collision",
    ] {
        let temp = fixture();
        let root = temp.path();
        let src = root.join("in/report");
        let dest = root.join("out");
        crash(
            root,
            &dest,
            "copy",
            if change == "foreignPublished" {
                "PublicationGap"
            } else {
                "Prepared"
            },
        );
        match change {
            "source" => {
                fs::rename(&src, root.join("old")).unwrap();
                fs::write(&src, b"the selected original").unwrap();
            }
            "contents" => fs::write(&src, b"the tampered original").unwrap(),
            "sourceLink" => {
                fs::rename(&src, root.join("old")).unwrap();
                symlink(root.join("old"), &src).unwrap();
            }
            "ancestor" => {
                fs::rename(root.join("in"), root.join("old")).unwrap();
                symlink(root.join("old"), root.join("in")).unwrap();
            }
            "dst" => {
                fs::rename(&dest, root.join("old")).unwrap();
                fs::create_dir(&dest).unwrap();
            }
            "mount" => {
                let dir = root.join("journal");
                let mut saved = crate::storage::load(&dir, "transfer-1", Value::Null).unwrap();
                saved["ledger"]["destination"]["mount"] = json!(0);
                crate::storage::save(&dir, "transfer-1", &saved).unwrap();
            }
            "foreignPublished" => {
                fs::rename(dest.join("report"), root.join("old")).unwrap();
                fs::copy(&src, dest.join("report")).unwrap();
            }
            "collision" => fs::write(dest.join("report"), b"already exists").unwrap(),
            _ => unreachable!(),
        }
        let m = open(root);
        retry(&m).unwrap();
        if change == "collision" {
            wait(&m, "conflict");
            assert_eq!(fs::read(dest.join("report")).unwrap(), b"already exists");
        } else {
            wait(&m, "review");
            assert!(retry(&m).is_err());
        }
        assert!(src.exists());
        assert_eq!(
            dest.join("report").exists(),
            matches!(change, "foreignPublished" | "collision")
        );
    }
}
#[test]
fn early_exit_and_legacy_records_never_guess_publication() {
    for phase in [
        "Prepared",
        "Running",
        "TemporaryCreated",
        "ContentVerified",
        "legacy",
    ] {
        let temp = fixture();
        let root = temp.path();
        crash(
            root,
            &root.join("out"),
            "copy",
            if phase == "legacy" { "Prepared" } else { phase },
        );
        if phase == "legacy" {
            let dir = root.join("journal");
            let mut r = crate::storage::load(&dir, "transfer-1", Value::Null).unwrap();
            r.as_object_mut().unwrap().remove("version");
            r.as_object_mut().unwrap().remove("ledger");
            r["action"] = json!("move");
            crate::storage::save(&dir, "transfer-1", &r).unwrap();
        }
        let m = open(root);
        if phase == "legacy" {
            wait(&m, "review");
            assert!(retry(&m).is_err());
        } else {
            retry(&m).unwrap();
            wait(
                &m,
                if matches!(phase, "Prepared" | "Running") {
                    "completed"
                } else {
                    "review"
                },
            );
        }
        assert!(root.join("in/report").exists());
        assert_eq!(
            root.join("out/report").exists(),
            matches!(phase, "Prepared" | "Running")
        );
    }
}
#[test]
fn move_across_distinct_volumes_does_not_delete_after_publication_gap() {
    use std::os::unix::fs::MetadataExt;
    let temp = fixture();
    let root = temp.path();
    let dest = tempfile::tempdir_in("/dev/shm").unwrap();
    assert_ne!(
        fs::metadata(root).unwrap().dev(),
        fs::metadata(dest.path()).unwrap().dev()
    );
    crash(root, dest.path(), "move", "PublicationGap");
    let m = open(root);
    retry(&m).unwrap();
    wait(&m, "review");
    assert_eq!(
        fs::read(root.join("in/report")).unwrap(),
        fs::read(dest.path().join("report")).unwrap()
    );
}
#[test]
fn interrupted_post_rename_cannot_reapply_move() {
    let temp = fixture();
    let root = temp.path();
    crash(root, &root.join("out"), "move", "SourceRemoved");
    let m = open(root);
    retry(&m).unwrap();
    wait(&m, "review");
    assert!(!root.join("in/report").exists());
    assert_eq!(
        fs::read(root.join("out/report")).unwrap(),
        b"the selected original"
    );
}

#[test]
#[ignore = "ejecutar dentro de un espacio de nombres de montaje privado"]
fn replacing_mount_with_bind_of_same_directory_requires_review() {
    assert_eq!(
        std::env::var("TANATL_PRIVATE_MOUNT_TEST").as_deref(),
        Ok("1")
    );
    let root = fixture();
    let dest = root.path().join("out");
    crash(root.path(), &dest, "copy", "Prepared");
    let run = Command::new("mount")
        .arg("--bind")
        .arg(&dest)
        .arg(&dest)
        .status()
        .unwrap();
    assert!(run.success());
    let before = fs::metadata(&dest).unwrap();
    let m = open(root.path());
    let result = retry(&m);
    match result {
        Ok(_) => {
            wait(&m, "review");
        }
        Err(e) => assert!(e.contains("mont")),
    }
    assert!(!dest.join("report").exists() && before.is_dir());
    assert!(Command::new("umount")
        .arg(&dest)
        .status()
        .unwrap()
        .success());
}

fn test_core(root: &Path) -> crate::ExplorerCore {
    crate::ExplorerCore::with_dirs(root.join("home"), root.join("config"), root.join("cache"))
        .unwrap()
}
fn spec(root: &Path) -> Value {
    json!({"version":1,"name":"Informe","description":"","sources":[root.join("in")],"destination":root.join("out"),"kind":"file","any":false,"conditions":[],"excluded":[],"action":"copy","limit":10,"priority":5})
}
#[test]
fn crashed_rule_revalidates_revision_before_acknowledging_the_published_copy() {
    for changed in [true, false] {
        let temp = fixture();
        let root = temp.path();
        fs::File::options()
            .write(true)
            .open(root.join("in/report"))
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(10))
            .unwrap();
        crash(root, &root.join("out"), "automation", "PublicationGap");
        let core = test_core(root);
        if changed {
            let mut edited = spec(root);
            edited["conditions"] = json!([{"type":"minBytes","value":100000}]);
            core.call("automationSave", json!([edited, 1, 1])).unwrap();
        }
        core.call("transferRetry", json!(["transfer-1"])).unwrap();
        let expected = if changed { "review" } else { "completed" };
        super::tests::wait_state(&core.transfers, "transfer-1", expected);
        assert_eq!(
            fs::read(root.join("out/report")).unwrap(),
            fs::read(root.join("in/report")).unwrap()
        );
        assert_eq!(
            core.call("automationList", json!([])).unwrap()["runs"][0]["state"],
            expected
        );
    }
}
