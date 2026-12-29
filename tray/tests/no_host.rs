//! #354: with no tray host the tray waits quietly, and registers when one appears. It runs on its own private bus with
//! a fake HOME and an empty environment, so it never touches the real session.

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

struct Kill(Child);
impl Drop for Kill {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The least a tray host is: something that owns the watcher's name and takes registrations.
struct Watcher(mpsc::Sender<String>);

#[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
impl Watcher {
    fn register_status_notifier_item(&self, service: String) {
        let _ = self.0.send(service);
    }
}

#[test]
fn waits_without_a_tray_host_and_appears_when_one_does() {
    let home = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("no-host-{}", std::process::id()));
    std::fs::create_dir_all(home.join(".config/hestia")).unwrap();
    std::fs::write(home.join(".config/hestia/settings"), "notifications=off\n").unwrap();

    let mut bus = Kill(Command::new("dbus-daemon").args(["--session", "--nofork", "--print-address"]).stdout(Stdio::piped()).spawn().expect("this test needs dbus-daemon"));
    let mut address = String::new();
    BufReader::new(bus.0.stdout.take().unwrap()).read_line(&mut address).unwrap();
    let address = address.trim();
    assert!(!address.is_empty(), "the private bus did not start");

    let errors = home.join("stderr");
    let mut tray = Kill(
        Command::new(env!("CARGO_BIN_EXE_hestia-tray"))
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &home)
            .env("DBUS_SESSION_BUS_ADDRESS", address)
            .stderr(std::fs::File::create(&errors).unwrap())
            .spawn()
            .unwrap(),
    );
    std::thread::sleep(Duration::from_secs(3));
    let said = std::fs::read_to_string(&errors).unwrap();
    assert!(tray.0.try_wait().unwrap().is_none(), "the tray stopped with no tray host: {said}");
    assert_eq!(said, "", "waiting for a tray host should be quiet");

    let (tx, rx) = mpsc::channel();
    let _host = zbus::blocking::connection::Builder::address(address)
        .and_then(|b| b.serve_at("/StatusNotifierWatcher", Watcher(tx)))
        .and_then(|b| b.name("org.kde.StatusNotifierWatcher"))
        .and_then(|b| b.build())
        .unwrap();
    let item = rx.recv_timeout(Duration::from_secs(30)).expect("the tray never registered with the host that appeared");
    assert!(item.starts_with(&format!("org.kde.StatusNotifierItem-{}-", tray.0.id())), "registered as {item}");
    let _ = std::fs::remove_dir_all(&home);
}
