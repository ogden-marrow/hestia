//! `lifestream files setup` takes a passphrase from a terminal and from nowhere else.

use std::io::Write;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};

#[test]
fn without_a_terminal_there_is_no_passphrase() {
    let home = std::env::temp_dir().join(format!("hestia-setup-cli-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    let run = |args: &[&str]| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_lifestream"));
        c.args(args)
            .env("HOME", &home)
            .env_remove("XDG_DATA_HOME")
            .env("XDG_RUNTIME_DIR", &home)
            .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent")
            .env("HESTIA_PASSPHRASE", "kettle-orbit-nine-wool")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // SAFETY: setsid is safe between fork and exec; it leaves the process without a controlling terminal
        unsafe { c.pre_exec(|| if libc::setsid() < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }) };
        let mut child = c.spawn().unwrap();
        // what is piped in is not read
        let _ = child.stdin.take().unwrap().write_all(b"kettle-orbit-nine-wool\nkettle-orbit-nine-wool\n");
        child.wait_with_output().unwrap()
    };
    let out = run(&["files", "setup"]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(!out.status.success() && said.contains("only be typed at a terminal"), "{said}");
    // there is no way to hand it over either
    for args in [&["files", "setup", "--passphrase", "kettle-orbit-nine-wool"][..], &["files", "restore", "--passphrase", "x"], &["files", "setup", "--passphrase-file", "x"]] {
        let out = run(args);
        assert!(!out.status.success() && String::from_utf8_lossy(&out.stderr).contains("unexpected argument"), "{args:?}");
    }
    assert!(std::fs::read_dir(&home).unwrap().next().is_none(), "something was created");
    std::fs::remove_dir_all(home).unwrap();
}
