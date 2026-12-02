#[cfg(windows)]
mod windows_tests {
    use std::path::{Path, PathBuf};
    use std::process::Command;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> TempDir {
            let dir = std::env::temp_dir().join(format!("oe-cli-launcher-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn missing_openexplorer_exits_one() {
        let launcher = Path::new(env!("CARGO_BIN_EXE_openexplorer-cli"));
        let tmp = TempDir::new("missing");
        let isolated = tmp.path().join("openexplorer-cli.exe");
        std::fs::copy(launcher, &isolated).unwrap();

        let out = Command::new(&isolated).arg("version").output().unwrap();
        assert_eq!(out.status.code(), Some(1));
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("openexplorer.exe"), "expected missing exe message, got: {stderr}");
    }

    /// Runs the built launcher against the sibling `openexplorer.exe`.
    /// Build `openexplorer` first, then run:
    /// `mbx test -p openexplorer-cli -- --ignored windows_tests::forwards_version_and_bad_command`
    #[test]
    #[ignore]
    fn forwards_version_and_bad_command() {
        let launcher = Path::new(env!("CARGO_BIN_EXE_openexplorer-cli"));
        let app = launcher.with_file_name("openexplorer.exe");
        assert!(app.is_file(), "sibling {} not found; run `mbx build -p openexplorer` first", app.display());

        let ok = Command::new(launcher).arg("version").output().unwrap();
        assert_eq!(ok.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&ok.stderr));
        let stdout = String::from_utf8_lossy(&ok.stdout);
        assert!(stdout.trim().starts_with("openexplorer "), "unexpected version output: {stdout}");

        let bad = Command::new(launcher).args(["copy", "--not-a-flag", "a", "b"]).output().unwrap();
        assert_eq!(bad.status.code(), Some(2), "stderr: {}", String::from_utf8_lossy(&bad.stderr));
    }
}
