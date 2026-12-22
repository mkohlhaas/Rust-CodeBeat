use std::path::PathBuf;
use std::process::Command;

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn codebeat() -> Command {
    Command::new(env!("CARGO_BIN_EXE_codebeat"))
}

#[test]
fn validate_accepts_a_valid_project() {
    let output = codebeat()
        .arg("validate")
        .arg(fixture("valid.cbeat"))
        .output()
        .expect("run codebeat validate");

    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("valid.cbeat: ok"));
    assert!(output.stderr.is_empty());
}

#[test]
fn validate_rejects_invalid_references_with_spans() {
    let output = codebeat()
        .arg("validate")
        .arg(fixture("invalid_references.cbeat"))
        .output()
        .expect("run codebeat validate");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("invalid_references.cbeat:"), "{stderr}");
    assert!(stderr.contains("unknown scene `missing_intro`"), "{stderr}");
    assert!(stderr.contains("unknown track `missing_track`"), "{stderr}");
    assert!(stderr.contains("unknown clip `missing_clip`"), "{stderr}");
    assert!(stderr.contains("unknown scene `missing_next`"), "{stderr}");
    assert!(stderr.contains("error:"), "{stderr}");
    assert!(stderr.contains('^'), "{stderr}");
}

#[test]
fn validate_rejects_duplicate_names() {
    let output = codebeat()
        .arg("validate")
        .arg(fixture("duplicate_names.cbeat"))
        .output()
        .expect("run codebeat validate");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("duplicate mapping key `drums`"), "{stderr}");
    assert!(stderr.contains("duplicate_names.cbeat:8:"), "{stderr}");
}

#[test]
fn validate_rejects_missing_required_fields() {
    let output = codebeat()
        .arg("validate")
        .arg(fixture("missing_required.cbeat"))
        .output()
        .expect("run codebeat validate");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("missing required field `plugin`"),
        "{stderr}"
    );
    assert!(stderr.contains("missing_required.cbeat:"), "{stderr}");
}

#[test]
fn validate_reports_io_errors() {
    let output = codebeat()
        .arg("validate")
        .arg(fixture("does_not_exist.cbeat"))
        .output()
        .expect("run codebeat validate");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("cannot read project file"), "{stderr}");
}
