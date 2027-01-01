//! Short-lived folders in the temporary directory. Each is removed when dropped and when the program is interrupted;
//! those a killed run left behind are removed at the next start.

use crate::vault;
use anyhow::Result;
use std::fs;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Mutex, Once};
use std::time::Duration;

const KINDS: &[&str] = &["hestia-look-", "hestia-ignore-"];
/// A folder whose name does not say who made it is from before this one did: old enough, nothing is using it.
const OLD: Duration = Duration::from_secs(60 * 60);

static LIVE: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
static SIGNAL: AtomicI32 = AtomicI32::new(0);
static WATCH: Once = Once::new();

extern "C" fn note(signal: libc::c_int) {
    SIGNAL.store(signal, Ordering::SeqCst);
}

/// A handler may only take note; a thread does the removing.
fn watch() {
    WATCH.call_once(|| {
        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            // SAFETY: the handler only stores to an atomic; a signal that was ignored stays ignored
            unsafe {
                let handler = note as extern "C" fn(libc::c_int) as libc::sighandler_t;
                if libc::signal(signal, handler) == libc::SIG_IGN {
                    libc::signal(signal, libc::SIG_IGN);
                }
            }
        }
        std::thread::spawn(|| loop {
            let signal = SIGNAL.load(Ordering::SeqCst);
            if signal != 0 {
                let live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
                for dir in live.iter() {
                    // what is still writing into it (a git that was not signalled) gets a moment
                    for _ in 0..20 {
                        if fs::remove_dir_all(dir).is_ok() || !dir.exists() {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
                std::process::exit(128 + signal);
            }
            std::thread::sleep(Duration::from_millis(100));
        });
    });
}

/// Remove what a killed run left in `temp`: ours, and made by a program that is no longer running.
fn sweep(temp: &Path) {
    // SAFETY: takes nothing and cannot fail
    let me = unsafe { libc::getuid() };
    for e in fs::read_dir(temp).into_iter().flatten().flatten() {
        let Ok(name) = e.file_name().into_string() else { continue };
        let Some(rest) = KINDS.iter().find_map(|k| name.strip_prefix(k)) else { continue };
        let Ok(meta) = fs::symlink_metadata(e.path()) else { continue };
        if !meta.is_dir() || meta.uid() != me {
            continue;
        }
        let pid = rest.strip_prefix('p').and_then(|r| r.split_once('-')).and_then(|(p, _)| p.parse::<u32>().ok());
        let stale = match pid {
            Some(pid) => !Path::new(&format!("/proc/{pid}")).exists(),
            // our own kind of random name, and nothing else that happens to begin the same way
            None => rest.len() == 24 && rest.bytes().all(|b| b.is_ascii_hexdigit()) && meta.modified().ok().and_then(|t| t.elapsed().ok()).is_some_and(|a| a > OLD),
        };
        if stale {
            let _ = fs::remove_dir_all(e.path());
        }
    }
}

pub(crate) struct Scratch(PathBuf);

impl Scratch {
    /// A new folder, ours alone. `kind` is one of [`KINDS`] without the `hestia-` and the dash.
    pub(crate) fn new(kind: &str) -> Result<Scratch> {
        watch();
        let temp = std::env::temp_dir();
        sweep(&temp);
        let dir = temp.join(format!("hestia-{kind}-p{}-{}", std::process::id(), vault::random_name()?));
        let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
        live.push(dir.clone());
        Ok(Scratch(dir))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
        LIVE.lock().unwrap_or_else(|e| e.into_inner()).retain(|d| *d != self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_killed_run_left_is_removed_and_nothing_else() {
        let temp = std::env::temp_dir().join(format!("scratch-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp);
        let old = std::time::SystemTime::now() - OLD * 2;
        let make = |name: &str, aged: bool| {
            fs::create_dir_all(temp.join(name).join("objects")).unwrap();
            if aged {
                fs::File::open(temp.join(name)).unwrap().set_modified(old).unwrap();
            }
        };
        let running = format!("hestia-look-p{}-aa", std::process::id());
        make(&running, true);
        make("hestia-look-p4294967295-aa", false);
        make("hestia-look-0123456789abcdef01234567", true);
        make("hestia-ignore-0123456789abcdef01234567", false);
        make("hestia-look-notes", true);
        make("hestia-other", true);
        sweep(&temp);
        let mut left: Vec<String> = fs::read_dir(&temp).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        let mut want = vec!["hestia-ignore-0123456789abcdef01234567".to_string(), "hestia-look-notes".to_string(), running, "hestia-other".to_string()];
        want.sort();
        assert_eq!(left, want);
        fs::remove_dir_all(&temp).unwrap();
        let made = Scratch::new("look").unwrap();
        let path = made.path().to_path_buf();
        assert!(path.is_dir());
        drop(made);
        assert!(!path.exists());
    }
}
