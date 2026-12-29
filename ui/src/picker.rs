//! "Choose a file…" through the desktop's own file chooser (the XDG portal, asked with `gdbus`, which ships with
//! GNOME), so no new library is needed; where the portal is missing, `zenity`'s chooser. The person sees their
//! desktop's dialog, and only the path they pick comes back.

use super::State;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};

fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let (mut out, mut i) = (Vec::new(), 0);
    while i < b.len() {
        if let (b'%', true, Some(v)) = (b[i], i + 2 < b.len(), b.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok())) {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The portal's answer to a chooser, as `gdbus monitor` prints it: `Some(Some(path))` picked, `Some(None)` closed, `None` not an answer.
pub fn parse_response(line: &str) -> Option<Option<PathBuf>> {
    let at = line.find("org.freedesktop.portal.Request.Response (uint32 ")?;
    let rest = &line[at + "org.freedesktop.portal.Request.Response (uint32 ".len()..];
    let code: u32 = rest.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()?;
    if code != 0 { return Some(None); }
    let u = rest.find("file://")?;
    let uri = rest[u + "file://".len()..].split('\'').next()?;
    Some(Some(PathBuf::from(unescape(uri))))
}

fn portal(title: &str) -> Option<Option<PathBuf>> {
    let mut mon = Command::new("gdbus").args(["monitor", "--session", "--dest", "org.freedesktop.portal.Desktop"]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    std::thread::sleep(std::time::Duration::from_millis(300)); // listening before asking
    let asked = Command::new("gdbus").args(["call", "--session", "--dest", "org.freedesktop.portal.Desktop", "--object-path", "/org/freedesktop/portal/desktop",
        "--method", "org.freedesktop.portal.FileChooser.OpenFile", "", title, "{'modal': <true>}"]).stdin(Stdio::null()).output().ok().filter(|o| o.status.success());
    let answer = if asked.is_some() {
        mon.stdout.take().and_then(|o| BufReader::new(o).lines().map_while(Result::ok).find_map(|l| parse_response(&l)))
    } else { None };
    let _ = mon.kill();
    let _ = mon.wait();
    answer
}

fn zenity(title: &str) -> Option<PathBuf> {
    let o = Command::new("zenity").args(["--file-selection", "--title", title]).stdin(Stdio::null()).output().ok().filter(|o| o.status.success())?;
    let p = String::from_utf8_lossy(&o.stdout).trim().to_string();
    (!p.is_empty()).then(|| PathBuf::from(p))
}

/// Ask for one file. `None` when nothing was chosen.
pub fn choose(title: &str) -> Option<PathBuf> {
    match portal(title) { Some(answer) => answer, None => zenity(title) }
}

impl State {
    /// "Choose…" next to the game's program: the answer lands in the Program field.
    pub(crate) fn pick_program(&mut self) {
        let inbox = self.pick_inbox.clone();
        self.jobs.start("pick-exe", Some(|s: &mut State| {
            if let Some(p) = s.pick_inbox.lock().unwrap().take() {
                if let (true, Some(n)) = (s.add_name.text.trim().is_empty(), p.file_stem().and_then(|n| n.to_str())) { s.add_name = rune::TextEdit::new(n); }
                s.add_exe = rune::TextEdit::new(p.to_string_lossy().as_ref());
            }
        }), move || {
            *inbox.lock().unwrap() = choose("Choose the game's program");
            Ok(String::new())
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_portal_answer_is_read() {
        let l = "/org/freedesktop/portal/desktop/request/1_42/t1: org.freedesktop.portal.Request.Response (uint32 0, {'uris': <['file:///home/you/Games/My%20Game/run.sh']>, 'current_filter': <('All', [(uint32 0, '*')])>})";
        assert_eq!(parse_response(l), Some(Some(PathBuf::from("/home/you/Games/My Game/run.sh"))));
        assert_eq!(parse_response("/x: org.freedesktop.portal.Request.Response (uint32 1, @a{sv} {})"), Some(None));
        assert_eq!(parse_response("something else"), None);
    }
}
