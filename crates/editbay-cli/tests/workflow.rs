use serde_json::Value;
use std::{
    ffi::OsStr,
    fs,
    process::{Command, Output},
};
use tempfile::tempdir;

fn run(args: &[&OsStr]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_editbay"))
        .args(args)
        .output()
        .unwrap()
}

fn json(output: Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn project_edit_checkpoint_and_source_loss_recovery_work_through_the_binary() {
    let directory = tempdir().unwrap();
    let source = directory.path().join("Client Project/cut.editbay");
    let root = directory.path().join("Recovery Library");
    let destination = directory.path().join("Recovered/copy.editbay");
    let created = json(run(&[
        "new".as_ref(),
        source.as_os_str(),
        "Client spot".as_ref(),
    ]));
    assert_eq!(created["name"], "Client spot");
    assert_eq!(created["revision"], 0);
    assert_eq!(json(run(&["info".as_ref(), source.as_os_str()])), created);
    let edited = json(run(&[
        "rename".as_ref(),
        source.as_os_str(),
        "Revised spot".as_ref(),
    ]));
    assert_eq!(edited["id"], created["id"]);
    assert_eq!(edited["revision"], 1);
    let snapshot = json(run(&[
        "checkpoint".as_ref(),
        source.as_os_str(),
        root.as_os_str(),
    ]));
    let checkpoint = OsStr::new(snapshot["checkpoint"].as_str().unwrap());
    let catalog = json(run(&["recoveries".as_ref(), root.as_os_str()]));
    assert_eq!(catalog["valid"].as_array().unwrap().len(), 1);
    assert!(catalog["invalid"].as_array().unwrap().is_empty());
    fs::remove_file(&source).unwrap();
    assert!(
        !run(&["recover".as_ref(), checkpoint, source.as_os_str()])
            .status
            .success()
    );
    assert!(!source.exists());
    let recovered = json(run(&[
        "recover".as_ref(),
        checkpoint,
        destination.as_os_str(),
    ]));
    assert_eq!(recovered["name"], "Revised spot");
    assert_ne!(recovered["id"], edited["id"]);
    assert_eq!(recovered["recovered_from"], edited["id"]);
    let preserved = fs::read(&destination).unwrap();
    assert!(
        !run(&["recover".as_ref(), checkpoint, destination.as_os_str()])
            .status
            .success()
    );
    assert!(
        !run(&["new".as_ref(), destination.as_os_str(), "Other".as_ref()])
            .status
            .success()
    );
    assert_eq!(fs::read(&destination).unwrap(), preserved);
}

#[test]
fn invalid_commands_and_names_report_failure_without_creating_work() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("cut.editbay");
    let output = run(&["new".as_ref(), path.as_os_str(), "   ".as_ref()]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("nonempty name"));
    assert!(!path.exists());
    let output = run(&["render".as_ref()]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("invalid command"));
    let output = run(&["--version".as_ref()]);
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("editbay {}\n", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn killing_a_real_save_process_keeps_the_published_project_and_checkpoint_valid() {
    use editbay_core::{Project, checkpoint, load, recovery_catalog, save_new};
    use std::{
        process::Stdio,
        time::{Duration, Instant},
    };
    let directory = tempdir().unwrap();
    let path = directory.path().join("large project.editbay");
    let root = directory.path().join("recovery");
    let mut project = Project::new("Before interruption").unwrap();
    let template = project.sequences[0].clone();
    for _ in 0..20_000 {
        let mut sequence = template.clone();
        sequence.id = uuid::Uuid::new_v4();
        project.sequences.push(sequence);
    }
    save_new(&project, &path).unwrap();
    let previous = checkpoint(&project, Some(&path), &root).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_editbay"))
        .arg("rename")
        .arg(&path)
        .arg("After interruption")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut observed_temporary = false;
    while Instant::now() < deadline {
        observed_temporary = fs::read_dir(directory.path())
            .unwrap()
            .filter_map(Result::ok)
            .any(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".editbay-write-")
            });
        if observed_temporary || child.try_wait().unwrap().is_some() {
            break;
        }
        std::thread::sleep(Duration::from_micros(100));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(
        observed_temporary,
        "did not reach the actual save publication window"
    );
    let saved = load(&path).unwrap();
    assert_eq!(saved.id, project.id);
    assert!(saved == project || (saved.name == "After interruption" && saved.revision == 1));
    let catalog = recovery_catalog(&root).unwrap();
    assert_eq!(catalog.valid.len(), 1);
    assert_eq!(catalog.valid[0].path, previous);
    assert!(catalog.invalid.is_empty());
    let output = run(&[
        "rename".as_ref(),
        path.as_os_str(),
        "After restart".as_ref(),
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(load(&path).unwrap().name, "After restart");
}

#[test]
fn editbay_install_help_and_version_exit_cleanly_without_side_effects() {
    let installer = env!("CARGO_BIN_EXE_editbay-install");
    let directory = tempfile::tempdir().unwrap();
    for flag in ["--help", "-h"] {
        let output = Command::new(installer)
            .current_dir(directory.path())
            .arg(flag)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "editbay-install {flag} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.starts_with("Usage: editbay-install "));
        assert!(!stdout.starts_with("EditBay "));
        assert!(output.stderr.is_empty());
    }
    for flag in ["--version", "-V"] {
        let output = Command::new(installer)
            .current_dir(directory.path())
            .arg(flag)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "editbay-install {flag} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            format!("editbay-install {}\n", env!("CARGO_PKG_VERSION"))
        );
        assert!(output.stderr.is_empty());
    }
    let bad = Command::new(installer)
        .current_dir(directory.path())
        .args(["--help", "extra"])
        .output()
        .unwrap();
    assert!(!bad.status.success());
    assert!(!directory.path().join(".install.lock").exists());
}

#[test]
fn delivery_formats_and_lossless_solid_export_work_end_to_end_without_overwrite() {
    use editbay_core::{Composition, Project, save_new};

    let capabilities = json(run(&["delivery-formats".as_ref()]));
    assert_eq!(capabilities["schema"], "editbay.delivery-capabilities.v1");
    assert!(capabilities["native_runtime"].is_string());
    let profiles = capabilities["profiles"].as_array().unwrap();
    for expected in ["lossless_mov", "h264_mp4", "prores_mov"] {
        assert!(
            profiles.iter().any(|row| row["format"] == expected),
            "missing profile {expected} in delivery-formats output"
        );
    }

    let directory = tempdir().unwrap();
    let project_path = directory.path().join("delivery.editbay");
    let mut project = Project::new("Delivery Smoke").unwrap();
    let composition: Composition = serde_json::from_value(serde_json::json!({
        "id": "00000000-0000-0000-0000-000000000090",
        "name": "Two-frame solid",
        "width": 32,
        "height": 32,
        "frame_rate": { "numerator": 24, "denominator": 1 },
        "duration": 2,
        "tracks": [],
        "nodes": [{
            "id": "00000000-0000-0000-0000-000000000091",
            "range": { "start": 0, "end": 2 },
            "operation": { "kind": "solid", "rgba": [0.25, 0.5, 0.75, 1.0] },
            "animation": []
        }],
        "picture": "00000000-0000-0000-0000-000000000091",
        "audio": null
    }))
    .unwrap();
    let comp_id = composition.id.to_string();
    project.compositions.push(composition);
    save_new(&project, &project_path).unwrap();

    let output_mov = directory.path().join("solid.mov");
    let receipt = json(run(&[
        "export-profile".as_ref(),
        project_path.as_os_str(),
        comp_id.as_ref(),
        output_mov.as_os_str(),
        "lossless_mov".as_ref(),
    ]));
    assert_eq!(receipt["format"], "lossless_mov");
    assert_eq!(receipt["profile"]["frames"], 2);
    assert_eq!(receipt["profile"]["width"], 32);
    assert_eq!(receipt["profile"]["height"], 32);
    assert_eq!(receipt["pixel_sha256"], receipt["decoded_pixel_sha256"]);
    assert_eq!(receipt["pcm_sha256"], receipt["decoded_pcm_sha256"]);
    assert_eq!(receipt["clipped_picture_values"], 0);
    assert!(output_mov.is_file());
    let preserved = fs::read(&output_mov).unwrap();
    assert!(!preserved.is_empty());
    assert_eq!(receipt["file_bytes"].as_u64(), Some(preserved.len() as u64));

    let dup = run(&[
        "export-profile".as_ref(),
        project_path.as_os_str(),
        comp_id.as_ref(),
        output_mov.as_os_str(),
        "lossless_mov".as_ref(),
    ]);
    assert!(!dup.status.success());
    assert_eq!(fs::read(&output_mov).unwrap(), preserved);
}
