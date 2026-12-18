use std::{
    collections::BTreeSet,
    fs,
    io::{BufRead, BufReader},
    path::Path,
    process::{Command, Stdio},
};

fn editbay_bin() -> &'static str {
    env!("CARGO_BIN_EXE_editbay")
}

fn run_ffmpeg(args: &[&str]) {
    let out = Command::new("ffmpeg")
        .arg("-hide_banner")
        .arg("-loglevel")
        .arg("error")
        .arg("-y")
        .args(args)
        .output()
        .expect("ffmpeg must be installed");
    assert!(
        out.status.success(),
        "ffmpeg failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn run_cli(args: &[&str]) -> serde_json::Value {
    let out = Command::new(editbay_bin()).args(args).output().unwrap();
    assert!(
        out.status.success(),
        "editbay {args:?} failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("expected JSON output")
}

fn extract_case_branch(text: &str, needle: &str) -> BTreeSet<String> {
    let line = text
        .lines()
        .find(|l| l.contains(needle))
        .unwrap_or_else(|| panic!("launcher case line containing {needle:?} not found"));
    let start = line.find(needle).unwrap();
    let rest = &line[start..];
    let end = rest.find(')').expect("closing paren in case branch");
    rest[..end].split('|').map(str::to_owned).collect()
}

fn extract_worker_flags_from_rust(text: &str) -> BTreeSet<String> {
    let mut flags = BTreeSet::new();
    for line in text.lines() {
        let mut rest = line;
        while let Some(pos) = rest.find("\"--") {
            let after = &rest[pos + 1..];
            if let Some(end) = after.find('"') {
                let candidate = &after[..end];
                if candidate.ends_with("-worker") {
                    flags.insert(candidate.to_owned());
                }
                rest = &after[end + 1..];
            } else {
                break;
            }
        }
    }
    flags
}

fn extract_cli_subcommands_from_main(text: &str) -> BTreeSet<String> {
    let run_fn = text
        .split("fn run(args: &[OsString])")
        .nth(1)
        .expect("fn run not found in editbay-cli/src/main.rs");
    let match_block = run_fn
        .split("match (command, args.len()) {")
        .nth(1)
        .expect("command match block not found")
        .split("fn main()")
        .next()
        .unwrap();
    let mut cmds = BTreeSet::new();
    for line in match_block.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with("(\"") {
            continue;
        }
        let Some((lhs, _)) = trimmed.split_once("=>") else {
            continue;
        };
        let mut rest = lhs;
        while let Some(start) = rest.find('"') {
            let after = &rest[start + 1..];
            let Some(end) = after.find('"') else {
                break;
            };
            cmds.insert(after[..end].to_owned());
            rest = &after[end + 1..];
        }
    }
    cmds
}

#[test]
fn launcher_case_router_and_cli_help_are_in_lockstep() {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let bin_editbay = repo_root.join("bin/editbay");
    let bin_mcp = repo_root.join("bin/editbay-mcp");
    let bin_script = fs::read_to_string(&bin_editbay).unwrap();
    let install_rs =
        fs::read_to_string(repo_root.join("crates/editbay-cli/src/install.rs")).unwrap();
    let cli_main_rs = fs::read_to_string(repo_root.join("crates/editbay-cli/src/main.rs")).unwrap();
    let app_main_rs = fs::read_to_string(repo_root.join("crates/editbay-app/src/main.rs")).unwrap();

    // Syntax check both source-tree launchers
    for script in [&bin_editbay, &bin_mcp] {
        let syntax = Command::new("bash")
            .arg("-n")
            .arg("--")
            .arg(script)
            .output()
            .unwrap();
        assert!(
            syntax.status.success(),
            "bash -n failed for {}: {}",
            script.display(),
            String::from_utf8_lossy(&syntax.stderr)
        );
    }

    let bin_cmds = extract_case_branch(&bin_script, "new|info|rename|");
    let install_cmds = extract_case_branch(&install_rs, "new|info|rename|");
    let main_cmds = extract_cli_subcommands_from_main(&cli_main_rs);
    assert_eq!(
        bin_cmds, install_cmds,
        "bin/editbay and install.rs launcher case statements diverged"
    );
    assert_eq!(
        bin_cmds, main_cmds,
        "launcher subcommands diverged from crates/editbay-cli/src/main.rs"
    );
    for required in [
        "clip-index",
        "clip-seek",
        "clip-marks",
        "clip-export",
        "help",
        "-V",
        "--version",
        "-h",
        "--help",
    ] {
        assert!(
            bin_cmds.contains(required),
            "launcher missing required command {required}"
        );
    }

    // Worker-flag parity across bin/editbay, install.rs, editbay-app, and editbay-cli
    let mut bin_workers = extract_case_branch(&bin_script, "--sound-device-worker|");
    let mut install_workers = extract_case_branch(&install_rs, "--sound-device-worker|");
    assert!(
        bin_workers.remove("--"),
        "bin/editbay worker/passthrough arm must accept --"
    );
    assert!(
        install_workers.remove("--"),
        "install.rs worker/passthrough arm must accept --"
    );
    let app_workers = extract_worker_flags_from_rust(&app_main_rs);
    let cli_workers = extract_worker_flags_from_rust(&cli_main_rs);
    assert_eq!(bin_workers, install_workers);
    assert_eq!(bin_workers, app_workers);
    assert_eq!(bin_workers, cli_workers);
    assert_eq!(bin_workers.len(), 7);

    // Unknown options must fail closed with exit 2 without invoking Cargo or studio
    let bad_editbay = Command::new(&bin_editbay)
        .arg("--nonexistent-option")
        .output()
        .unwrap();
    assert_eq!(bad_editbay.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&bad_editbay.stderr).contains("unknown option"));

    let mcp_help = Command::new(&bin_mcp).arg("--help").output().unwrap();
    assert!(mcp_help.status.success());
    assert!(String::from_utf8_lossy(&mcp_help.stdout).contains("editbay-mcp"));

    let bad_mcp = Command::new(&bin_mcp)
        .arg("--nonexistent-option")
        .output()
        .unwrap();
    assert_eq!(bad_mcp.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&bad_mcp.stderr).contains("unknown option"));

    // Verify help, -V, and per-subcommand --help exit cleanly
    for args in [
        &["help"][..],
        &["--help"][..],
        &["-V"][..],
        &["clip-index", "--help"][..],
        &["clip-seek", "--help"][..],
        &["clip-marks", "--help"][..],
        &["clip-export", "--help"][..],
    ] {
        let out = Command::new(editbay_bin()).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "editbay {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(!out.stdout.is_empty());
    }
    let help_out = Command::new(editbay_bin()).arg("help").output().unwrap();
    let help_str = String::from_utf8_lossy(&help_out.stdout);
    assert!(help_str.contains("editbay VIDEO_FILE"));
    assert!(help_str.contains("editbay clip-export"));
}

#[test]
fn end_to_end_clip_index_seek_marks_and_kdenlive_export_cli() {
    let dir = tempfile::tempdir().unwrap();
    let video = dir.path().join("stream.mp4");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=320x180:rate=30:duration=5",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=5",
        "-c:v",
        "libx264",
        "-preset",
        "veryfast",
        "-g",
        "30",
        "-keyint_min",
        "30",
        "-sc_threshold",
        "0",
        "-bf",
        "2",
        "-pix_fmt",
        "yuv420p",
        "-c:a",
        "aac",
        "-b:a",
        "128k",
        "-movflags",
        "+faststart",
        video.to_str().unwrap(),
    ]);

    let cache_dir = dir.path().join("cache");
    let project = dir.path().join("session.editbay");

    // 1. clip-index cold then warm cache hit
    let cold = run_cli(&[
        "clip-index",
        video.to_str().unwrap(),
        "--cache-dir",
        cache_dir.to_str().unwrap(),
    ]);
    assert_eq!(cold["cache_hit"].as_bool(), Some(false));
    assert_eq!(cold["stream_copy_supported"].as_bool(), Some(true));
    let tb_num = cold["time_base"]["numerator"].as_u64().unwrap();
    let tb_den = cold["time_base"]["denominator"].as_u64().unwrap();

    let warm = run_cli(&[
        "clip-index",
        video.to_str().unwrap(),
        "--cache-dir",
        cache_dir.to_str().unwrap(),
    ]);
    assert_eq!(warm["cache_hit"].as_bool(), Some(true));

    // 2. clip-seek (keyframe + exact)
    let kf = run_cli(&[
        "clip-seek",
        video.to_str().unwrap(),
        "1500",
        "--cache-dir",
        cache_dir.to_str().unwrap(),
    ]);
    assert_eq!(kf["keyframe_aligned"].as_bool(), Some(true));
    assert_eq!(kf["index_cache_hit"].as_bool(), Some(true));

    let exact = run_cli(&[
        "clip-seek",
        video.to_str().unwrap(),
        "1500",
        "--exact",
        "--cache-dir",
        cache_dir.to_str().unwrap(),
    ]);
    assert_eq!(exact["exact"].as_bool(), Some(true));
    assert!(exact["decoded_ms"].as_i64().unwrap() >= 1400);

    // 3. new project + clip-marks add/list/split/remove
    let _ = run_cli(&["new", project.to_str().unwrap(), "Stream Clips"]);
    let tb_num_s = tb_num.to_string();
    let tb_den_s = tb_den.to_string();
    let one_sec = (tb_den / tb_num) as i64;
    let start_s = "0".to_string();
    let end_s = (one_sec * 4).to_string();

    let added = run_cli(&[
        "clip-marks",
        "add",
        project.to_str().unwrap(),
        video.to_str().unwrap(),
        &start_s,
        &end_s,
        &tb_num_s,
        &tb_den_s,
        "Full Segment",
        "--mode",
        "auto",
        "--color",
        "2",
        "--notes",
        "highlight",
    ]);
    let mark_id = added["mark"]["id"].as_str().unwrap().to_string();

    let split_at = (one_sec * 2).to_string();
    let split = run_cli(&[
        "clip-marks",
        "split",
        project.to_str().unwrap(),
        &mark_id,
        &split_at,
    ]);
    let right_id = split["right"]["id"].as_str().unwrap().to_string();

    let listed = run_cli(&[
        "clip-marks",
        "list",
        project.to_str().unwrap(),
        video.to_str().unwrap(),
    ]);
    assert_eq!(listed["count"].as_u64(), Some(2));

    // Add a temporary mark and remove it
    let tmp_start = (one_sec * 3).to_string();
    let tmp_end = (one_sec * 4).to_string();
    let tmp = run_cli(&[
        "clip-marks",
        "add",
        project.to_str().unwrap(),
        video.to_str().unwrap(),
        &tmp_start,
        &tmp_end,
        &tb_num_s,
        &tb_den_s,
        "Temp",
    ]);
    let tmp_id = tmp["mark"]["id"].as_str().unwrap();
    let _ = run_cli(&["clip-marks", "remove", project.to_str().unwrap(), tmp_id]);
    assert_ne!(right_id, tmp_id);

    // 4. clip-export --kdenlive
    let out_dir = dir.path().join("bundle");
    let export_out = Command::new(editbay_bin())
        .args([
            "clip-export",
            project.to_str().unwrap(),
            out_dir.to_str().unwrap(),
            "--cache-dir",
            cache_dir.to_str().unwrap(),
            "--jobs",
            "2",
            "--kdenlive",
        ])
        .output()
        .unwrap();
    assert!(
        export_out.status.success(),
        "clip-export failed: {}",
        String::from_utf8_lossy(&export_out.stderr)
    );
    let receipt: serde_json::Value = serde_json::from_slice(&export_out.stdout).unwrap();
    assert_eq!(receipt["marker_count"].as_u64(), Some(2));
    assert!(Path::new(receipt["kdenlive_project"].as_str().unwrap()).exists());
    assert!(Path::new(receipt["kdenlive_markers"].as_str().unwrap()).exists());
    assert!(Path::new(receipt["manifest_path"].as_str().unwrap()).exists());
    let stderr = String::from_utf8_lossy(&export_out.stderr);
    assert!(
        stderr.contains("Done"),
        "expected stderr progress, got: {stderr}"
    );

    // Second export to same out_dir refuses overwrite
    let dup = Command::new(editbay_bin())
        .args([
            "clip-export",
            project.to_str().unwrap(),
            out_dir.to_str().unwrap(),
            "--cache-dir",
            cache_dir.to_str().unwrap(),
            "--kdenlive",
        ])
        .output()
        .unwrap();
    assert!(!dup.status.success());

    // 5. --markers-only
    let markers_dir = dir.path().join("markers_only");
    let mo = run_cli(&[
        "clip-export",
        project.to_str().unwrap(),
        markers_dir.to_str().unwrap(),
        "--cache-dir",
        cache_dir.to_str().unwrap(),
        "--markers-only",
    ]);
    assert!(mo["clips_dir"].is_null());
    assert!(Path::new(mo["kdenlive_markers"].as_str().unwrap()).exists());
}

#[test]
fn real_sigint_mid_clip_export_exits_cleanly_with_zero_temp_leftovers() {
    let dir = tempfile::tempdir().unwrap();
    let video = dir.path().join("longish.mp4");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=320x180:rate=30:duration=4",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=4",
        "-c:v",
        "libx264",
        "-preset",
        "veryfast",
        "-g",
        "30",
        "-pix_fmt",
        "yuv420p",
        "-c:a",
        "aac",
        video.to_str().unwrap(),
    ]);

    let cache_dir = dir.path().join("cache");
    let info = run_cli(&[
        "clip-index",
        video.to_str().unwrap(),
        "--cache-dir",
        cache_dir.to_str().unwrap(),
    ]);
    let tb_num = info["time_base"]["numerator"].as_u64().unwrap();
    let tb_den = info["time_base"]["denominator"].as_u64().unwrap();
    let one_sec = (tb_den / tb_num) as i64;

    let project = dir.path().join("sigint.editbay");
    let _ = run_cli(&["new", project.to_str().unwrap(), "Sigint Test"]);
    let tb_num_s = tb_num.to_string();
    let tb_den_s = tb_den.to_string();
    let end_s = (one_sec * 3).to_string();
    for i in 1..=20 {
        let start_s = (i * 100).to_string();
        let name = format!("Clip {i:02}");
        let _ = run_cli(&[
            "clip-marks",
            "add",
            project.to_str().unwrap(),
            video.to_str().unwrap(),
            &start_s,
            &end_s,
            &tb_num_s,
            &tb_den_s,
            &name,
            "--mode",
            "accurate",
        ]);
    }

    let out_dir = dir.path().join("sigint_out");
    let mut child = Command::new(editbay_bin())
        .args([
            "clip-export",
            project.to_str().unwrap(),
            out_dir.to_str().unwrap(),
            "--cache-dir",
            cache_dir.to_str().unwrap(),
            "--jobs",
            "2",
            "--mode",
            "accurate",
            "--kdenlive",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let pid = child.id().to_string();
    let stderr = child.stderr.take().unwrap();
    let mut reader = BufReader::new(stderr);
    let mut line = String::new();
    // Wait until first progress line proves export is actively running, then send real SIGINT!
    while reader.read_line(&mut line).unwrap_or(0) > 0 {
        if line.contains("clip ") {
            let _ = Command::new("kill").args(["-INT", &pid]).status();
            break;
        }
        line.clear();
    }

    let status = child.wait().unwrap();
    assert!(
        !status.success(),
        "expected cancelled non-zero exit after SIGINT"
    );

    // Zero .editbay-stage-* or .editbay-tmp-* files and NO partial .kdenlive / manifest
    if out_dir.exists() {
        for entry in fs::read_dir(&out_dir).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            assert!(
                !name.ends_with(".kdenlive"),
                "partial .kdenlive emitted: {name}"
            );
            assert_ne!(name, "clip-manifest.json", "partial manifest emitted");
            assert!(!name.starts_with(".editbay-"), "temp file leaked: {name}");
        }
        let clips_dir = out_dir.join("clips");
        if clips_dir.exists() {
            for entry in fs::read_dir(&clips_dir).unwrap() {
                let name = entry.unwrap().file_name().to_string_lossy().into_owned();
                assert!(
                    !name.starts_with(".editbay-"),
                    "temp file leaked in clips/: {name}"
                );
            }
        }
    }
}
