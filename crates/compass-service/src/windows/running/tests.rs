use super::*;

#[test]
fn a_program_running_from_the_executable_is_ended_and_others_are_kept() {
    let dir = std::env::temp_dir().join(format!("compass-running-{}", std::process::id()));
    let other = dir.join("other");
    std::fs::create_dir_all(&other).unwrap();
    let system = std::env::var_os("SystemRoot").unwrap();
    let ping = Path::new(&system).join(r"System32\PING.EXE");
    let exe = dir.join("Compass-Test-Ping.exe");
    // The same file name in another folder is another executable.
    let namesake = other.join("compass-test-ping.exe");
    std::fs::copy(&ping, &exe).unwrap();
    std::fs::copy(&ping, &namesake).unwrap();
    let spawn = |exe: &Path| {
        std::process::Command::new(exe)
            .args(["-n", "60", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap()
    };
    let mut target = spawn(&exe);
    let mut kept = spawn(&namesake);
    let spelled = PathBuf::from(exe.to_string_lossy().to_uppercase());
    let ended = end_running(&spelled).unwrap();
    let target_exit = target.wait().unwrap();
    let kept_running = kept.try_wait().unwrap().is_none();
    let _ = kept.kill();
    let _ = kept.wait();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(
        ended,
        Ended {
            ended: 1,
            failures: Vec::new()
        }
    );
    assert_eq!(target_exit.code(), Some(1));
    assert!(kept_running);
    assert_eq!(end_running(&exe).unwrap(), Ended::default());
}
