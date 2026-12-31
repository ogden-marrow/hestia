//! The passphrase that locks the recovery key of `files save`, and the only way it is ever asked for.
//!
//! Rules enforced here:
//!  * Typed at the terminal (`/dev/tty`) with nothing shown. Without a terminal there is no passphrase: it is never taken
//!    from an argument, an environment variable, a file or a pipe.
//!  * It is held in memory only as long as it is needed, and never written, logged or sent.
//!  * A trivially weak one is refused: the locked key is in the repository, so the passphrase is all that protects it
//!    from whoever gets a copy.

use age::secrecy::{ExposeSecret, SecretString};
use anyhow::{anyhow, bail, Context, Result};
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;

pub const NO_TERMINAL: &str = "a passphrase can only be typed at a terminal, and there is none here; run this command yourself in a terminal window";
/// The work of one guess (2^18, about a second and 256 MB), the same on every computer.
pub const WORK_FACTOR: u8 = 18;
/// The most work a locked key from the repository may ask for.
const MAX_WORK_FACTOR: u8 = 22;
const LONGEST: usize = 1024;

/// Where passphrases come from. Tests answer for the person; the program only ever asks the terminal.
pub trait Ask {
    fn ask(&self, prompt: &str) -> Result<SecretString>;
    /// Fail now rather than after other work, when nothing could be typed.
    fn there(&self) -> Result<()> {
        Ok(())
    }
}

pub struct Terminal;

impl Terminal {
    fn open() -> Result<File> {
        let tty = File::options().read(true).write(true).open("/dev/tty").map_err(|_| anyhow!(NO_TERMINAL))?;
        // SAFETY: asks about a file descriptor that is open
        if unsafe { libc::isatty(tty.as_raw_fd()) } != 1 {
            bail!(NO_TERMINAL);
        }
        Ok(tty)
    }
}

impl Ask for Terminal {
    fn ask(&self, prompt: &str) -> Result<SecretString> {
        read_hidden(&Terminal::open()?, prompt)
    }
    fn there(&self) -> Result<()> {
        Terminal::open().map(|_| ())
    }
}

/// The terminal as it was, put back however the reading ends.
struct Restore(i32, libc::termios);

impl Drop for Restore {
    fn drop(&mut self) {
        // SAFETY: the descriptor is open for as long as this lives, and the settings are the ones it gave
        unsafe { libc::tcsetattr(self.0, libc::TCSAFLUSH, &self.1) };
    }
}

/// One line typed at `tty`, shown nowhere. Ctrl-C and Ctrl-D give up, and the terminal is put back first.
fn read_hidden(mut tty: &File, prompt: &str) -> Result<SecretString> {
    let fd = tty.as_raw_fd();
    // SAFETY: a zeroed termios is only a place for tcgetattr to write into
    let mut old: libc::termios = unsafe { std::mem::zeroed() };
    // SAFETY: `fd` is open and `old` is a termios
    if unsafe { libc::tcgetattr(fd, &mut old) } != 0 {
        bail!(NO_TERMINAL);
    }
    let restore = Restore(fd, old);
    let mut hidden = old;
    // nothing shown, byte by byte, and the control keys come as bytes so the terminal is never left silent
    hidden.c_lflag &= !(libc::ECHO | libc::ECHONL | libc::ICANON | libc::ISIG | libc::IEXTEN);
    hidden.c_cc[libc::VMIN] = 1;
    hidden.c_cc[libc::VTIME] = 0;
    // SAFETY: as above
    if unsafe { libc::tcsetattr(fd, libc::TCSAFLUSH, &hidden) } != 0 {
        bail!("the terminal would not stop showing what is typed, so nothing was asked");
    }
    tty.write_all(prompt.as_bytes())?;
    tty.flush()?;
    let mut typed: Vec<u8> = Vec::with_capacity(LONGEST);
    let mut byte = [0u8];
    let done = loop {
        if tty.read(&mut byte).context("the terminal could not be read")? == 0 {
            break false;
        }
        match byte[0] {
            b'\n' | b'\r' => break true,
            3 => break false,
            4 if typed.is_empty() => break false,
            8 | 127 => {
                // one whole letter, however many bytes it is
                while typed.pop().is_some_and(|b| b & 0xC0 == 0x80) {}
            }
            21 => typed.clear(),
            b if b >= 32 && typed.len() < LONGEST => typed.push(b),
            _ => {}
        }
    };
    drop(restore);
    let _ = tty.write_all(b"\n");
    let text = std::str::from_utf8(&typed).map(|s| SecretString::from(s.to_owned()));
    typed.iter_mut().for_each(|b| *b = 0);
    if !done {
        bail!("no passphrase was typed");
    }
    text.context("that is not text")
}

/// Why a passphrase is too easy to guess, or None. A few unrelated words passes; the obvious does not.
pub fn weak(passphrase: &str) -> Option<&'static str> {
    const COMMON: &[&str] = &[
        "password", "passphrase", "mypassword", "mypassphrase", "secret", "qwerty", "letmein", "iloveyou", "welcome", "admin",
        "changeme", "monkey", "dragon", "sunshine", "football", "baseball", "trustno", "hestia", "recoverykey",
        "correcthorsebatterystaple",
    ];
    // the alphabet, the digits and the rows of a keyboard: a run along one of them is one guess
    const RUNS: &[&str] = &["abcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyz", "012345678901234567890123456789", "qwertyuiopasdfghjklzxcvbnm", "1234567890qwertyuiop", "1qaz2wsx3edc4rfv5tgb6yhn7ujm8ik9ol0p"];
    let lower = passphrase.trim().to_lowercase();
    if lower.chars().count() < 12 {
        return Some("it is shorter than 12 characters");
    }
    if lower.chars().collect::<std::collections::HashSet<_>>().len() < 6 {
        return Some("it repeats the same few characters");
    }
    if lower.chars().all(|c| c.is_ascii_digit() || c.is_whitespace()) {
        return Some("it is only numbers");
    }
    let letters: String = lower.chars().filter(|c| c.is_alphabetic()).collect();
    let common = |s: &str| COMMON.iter().any(|w| !s.is_empty() && s.len().is_multiple_of(w.len()) && s == w.repeat(s.len() / w.len()));
    if letters.is_empty() || common(&letters) || common(&lower) {
        return Some("it is a very common password");
    }
    let plain: String = lower.chars().filter(|c| c.is_alphanumeric()).collect();
    let back: String = plain.chars().rev().collect();
    // digits stuck on the end of a run do not make it less of one
    let start = plain.trim_end_matches(|c: char| c.is_ascii_digit());
    if RUNS.iter().any(|r| r.contains(&plain) || r.contains(&back) || (start.len() >= 8 && r.contains(start))) {
        return Some("it is a run along the keyboard or the alphabet");
    }
    None
}

/// The recovery key, locked with the passphrase (`age`'s own passphrase encryption).
pub fn lock(key: &str, passphrase: &SecretString, work_factor: u8) -> Result<Vec<u8>> {
    let mut with = age::scrypt::Recipient::new(passphrase.clone());
    with.set_work_factor(work_factor);
    age::encrypt(&with, key.as_bytes()).map_err(|e| anyhow!("cannot lock the recovery key: {e}"))
}

/// The recovery key back. None: that is not the passphrase.
pub fn unlock(locked: &[u8], passphrase: &SecretString) -> Result<Option<SecretString>> {
    let mut with = age::scrypt::Identity::new(passphrase.clone());
    with.set_max_work_factor(MAX_WORK_FACTOR);
    match age::decrypt(&with, locked) {
        Ok(key) => Ok(Some(SecretString::from(String::from_utf8(key).context("the locked recovery key is damaged")?))),
        Err(age::DecryptError::DecryptionFailed | age::DecryptError::NoMatchingKeys | age::DecryptError::KeyDecryptionFailed) => Ok(None),
        Err(e) => Err(anyhow!("the locked recovery key in the repository cannot be read: {e}")),
    }
}

/// The text of a secret string, for comparing what was typed twice.
pub fn same(a: &SecretString, b: &SecretString) -> bool {
    a.expose_secret() == b.expose_secret()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::FromRawFd;

    #[test]
    fn trivially_weak_passphrases_are_refused() {
        for p in ["", "short one", "aaaaaaaaaaaaaaaa", "abababababab", "123456789012", "20260101 1234 5678", "password1234", "Password!!!!!!", "passwordpassword", "qwertyuiop12", "abcdefghijklm", "mlkjihgfedcba", "correct horse battery staple", "1qaz2wsx3edc"] {
            assert!(weak(p).is_some(), "{p:?} was accepted");
        }
        for p in ["four unrelated words here", "Tr0ub4dor&3 and more", "kettle-Orbit-nine-wool", "ein kleiner grüner Frosch"] {
            assert!(weak(p).is_none(), "{p:?}: {:?}", weak(p));
        }
    }

    #[test]
    fn a_locked_key_opens_with_its_passphrase_only() {
        let right = SecretString::from("kettle-orbit-nine-wool".to_string());
        let locked = lock("the key itself", &right, 2).unwrap();
        assert!(locked.starts_with(b"age-encryption.org/v1\n") && !locked.windows(14).any(|w| w == b"the key itself"));
        assert_eq!(unlock(&locked, &right).unwrap().unwrap().expose_secret(), "the key itself");
        assert!(unlock(&locked, &SecretString::from("kettle-orbit-nine-wooL".to_string())).unwrap().is_none());
        assert!(unlock(b"not a locked key", &right).is_err());
    }

    /// The real reading, at a pseudo-terminal: the typed text is read and never shown.
    #[test]
    fn what_is_typed_at_a_terminal_is_not_shown() {
        let (mut master, mut slave) = (0, 0);
        // SAFETY: openpty fills two descriptors; no name, settings or size are asked for
        let ok = unsafe { libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null(), std::ptr::null()) };
        assert_eq!(ok, 0, "no pseudo-terminal");
        // SAFETY: both descriptors are ours and used by nothing else
        let (mut master, slave) = unsafe { (File::from_raw_fd(master), File::from_raw_fd(slave)) };
        let person = std::thread::spawn(move || {
            let mut seen = Vec::new();
            let mut byte = [0u8];
            while !seen.ends_with(b"Passphrase: ") {
                master.read_exact(&mut byte).unwrap();
                seen.push(byte[0]);
            }
            // a mistake taken back, and a two-byte letter taken back whole
            master.write_all("kettle-orbx\x7ft-é\x7fnine\n".as_bytes()).unwrap();
            while !seen.ends_with(b"\n") {
                master.read_exact(&mut byte).unwrap();
                seen.push(byte[0]);
            }
            (seen, master)
        });
        let typed = read_hidden(&slave, "Passphrase: ").unwrap();
        assert_eq!(typed.expose_secret(), "kettle-orbt-nine");
        let (seen, _master) = person.join().unwrap();
        let seen = String::from_utf8_lossy(&seen);
        assert!(!seen.contains("kettle") && !seen.contains("nine"), "the passphrase was shown: {seen:?}");
        // the terminal shows typing again afterwards
        // SAFETY: a zeroed termios for tcgetattr to fill, on an open descriptor
        let mut after: libc::termios = unsafe { std::mem::zeroed() };
        assert_eq!(unsafe { libc::tcgetattr(slave.as_raw_fd(), &mut after) }, 0);
        assert!(after.c_lflag & libc::ECHO != 0 && after.c_lflag & libc::ICANON != 0);
    }
}
