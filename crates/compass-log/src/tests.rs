use super::*;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        Self(std::env::temp_dir().join(format!("compass-log-{tag}-{nonce}")))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn log_rotates_at_the_size_cap_and_keeps_one_old_copy() {
    let dir = TempDir::new("rotate");
    let log = Log::open(&dir.0, "service.log", 300, false).unwrap();
    for index in 0..40 {
        log.write(Severity::Warning, None, &format!("message number {index}"));
    }
    let current = std::fs::read_to_string(dir.0.join("service.log")).unwrap();
    let rotated = std::fs::read_to_string(dir.0.join("service.log.1")).unwrap();
    assert!(current.len() <= 300, "{} bytes", current.len());
    assert!(rotated.len() <= 300, "{} bytes", rotated.len());
    assert!(current.contains("message number 39"));
    assert!(current
        .lines()
        .all(|line| line.contains(" WARN  message number ")));
    assert!(!rotated.contains("message number 39"));
}

#[test]
fn lines_carry_the_level_and_any_code() {
    let dir = TempDir::new("lines");
    let log = Log::open(&dir.0, "compass-ui.log", MAX_LOG_BYTES, false).unwrap();
    log.write(Severity::Info, None, "started");
    log.write(Severity::Fatal, Some("host.pipe"), "cannot create the pipe");
    log.write(
        Severity::Warning,
        Some("scan.access_denied"),
        "cannot read C:\\x: Access is denied",
    );
    let text = std::fs::read_to_string(dir.0.join("compass-ui.log")).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(&lines[0][24..], "INFO  started");
    assert_eq!(&lines[1][24..], "FATAL host.pipe cannot create the pipe");
    assert_eq!(
        &lines[2][24..],
        "WARN  scan.access_denied cannot read C:\\x: Access is denied"
    );
}

#[test]
fn a_recurring_failure_is_told_when_new_or_changed_and_again_after_a_recovery() {
    let mut recurring = Recurring::new();
    assert!(!recurring.recovered());
    assert!(recurring.failed("denied"));
    assert!(!recurring.failed("denied"));
    assert!(recurring.failed("in use"));
    assert!(!recurring.failed("in use"));
    assert!(recurring.recovered());
    assert!(!recurring.recovered());
    assert!(recurring.failed("in use"));
}
