//! End-to-end checks of the `beankey` command-line surface.

use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

fn beankey() -> Command {
    Command::new(env!("CARGO_BIN_EXE_beankey"))
}

fn standard_models_directory(home: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support/beanKey/models")
    } else {
        home.join("data/beankey/models")
    }
}

fn status(home: &Path) -> std::process::Output {
    let mut command = beankey();
    command.arg("status").env("HOME", home);
    #[cfg(target_os = "linux")]
    command.env("XDG_DATA_HOME", home.join("data"));
    command.output().unwrap()
}

#[test]
fn help_prints_usage_and_exits_successfully() {
    for flag in ["--help", "-h"] {
        let output = beankey().arg(flag).output().unwrap();
        assert!(output.status.success(), "{flag} failed: {output:?}");
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(stdout.contains("usage: beankey setup"), "stdout: {stdout}");
        assert!(stdout.contains("beankey status"), "stdout: {stdout}");
    }
}

#[test]
fn invalid_arguments_print_usage_and_fail() {
    for arguments in [
        &[][..],
        &["setup", "both"][..],
        &["status", "extra"][..],
        &["--models-directory", "/tmp/models"][..],
    ] {
        let output = beankey().args(arguments).output().unwrap();
        assert!(!output.status.success(), "accepted {arguments:?}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(
            stderr.contains("usage: beankey setup"),
            "stderr for {arguments:?}: {stderr}"
        );
    }
}

#[test]
fn status_reports_the_standard_models_directory() {
    let home = TempDir::new().unwrap();
    let output = status(home.path());

    assert!(output.status.success(), "status failed: {output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    let expected = standard_models_directory(home.path());
    assert!(
        stdout.contains(&format!("models directory: {}", expected.display())),
        "stdout: {stdout}"
    );
    assert!(stdout.contains("zenzai: not installed"), "stdout: {stdout}");
    assert!(
        stdout.contains("lm-typo: not installed"),
        "stdout: {stdout}"
    );
}

#[test]
fn status_reports_corrupt_and_partial_installs() {
    let home = TempDir::new().unwrap();
    let models = standard_models_directory(home.path());
    std::fs::create_dir_all(models.join("zenzai")).unwrap();
    std::fs::write(models.join("zenzai/model.gguf"), b"not the fixed model").unwrap();
    std::fs::create_dir_all(models.join("lm-typo")).unwrap();
    std::fs::write(models.join("lm-typo/lm_c_abc.marisa"), b"partial").unwrap();

    let output = status(home.path());
    assert!(output.status.success(), "status failed: {output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("zenzai: corrupt"), "stdout: {stdout}");
    assert!(stdout.contains("lm-typo: corrupt"), "stdout: {stdout}");
}
