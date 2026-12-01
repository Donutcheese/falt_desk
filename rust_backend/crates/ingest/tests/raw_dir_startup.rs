//! 在打开链路或控制面之前拒绝不可写的原始录波目录。
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn invalid_raw_dir_exits_before_transport_or_control_startup() {
    let root = std::env::temp_dir().join(format!("raw-dir-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let file = root.join("不是目录");
    std::fs::write(&file, b"preserve").unwrap();
    for mode in [
        vec!["--serial", "COM-INVALID"],
        vec!["--tcp", "127.0.0.1:1"],
        vec!["--runtime", "--control-stdio"],
        vec!["--serve-control"],
    ] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_fault-platform-ingest"))
            .args(mode)
            .arg("--raw-dir")
            .arg(&file)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while child.try_wait().unwrap().is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        if child.try_wait().unwrap().is_none() {
            child.kill().unwrap();
        }
        let output = child.wait_with_output().unwrap();
        assert_eq!(output.status.code(), Some(3), "{:?}", output);
        assert!(String::from_utf8_lossy(&output.stderr).contains("raw_dir_unwritable"));
        assert!(output.stdout.is_empty());
    }
    assert_eq!(std::fs::read(&file).unwrap(), b"preserve");
    std::fs::remove_file(file).unwrap();
    std::fs::remove_dir(root).unwrap();
}
