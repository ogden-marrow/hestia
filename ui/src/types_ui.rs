//! Settings > Files > Suggest a file type. The engine builds the suggestion (`lifestream types suggest`); this
//! shows exactly what would be sent, then opens a prefilled GitHub page. The person presses submit; the app sends nothing.

use super::{field, style, State};
use crate::design::Design;
use rune::tok::type_;
use rune::{col, row, text, El};
use std::sync::{Arc, Mutex};

/// What the engine would send, as it printed it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sends { pub ext: String, pub name: String, pub what: String, pub kind: String }

#[derive(Clone, Debug, PartialEq)]
pub struct Suggestion { pub sends: Sends, pub url: String, pub listed: Option<String> }

#[derive(Clone, Debug, Default)]
pub struct Form {
    pub busy: bool,
    pub result: Option<Result<Suggestion, String>>,
}

pub type Shared = Arc<Mutex<Form>>;

/// One JSON line from `types suggest`: a suggestion, or the engine's own refusal.
pub fn parse(line: &str) -> Option<Result<Suggestion, String>> {
    let v: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
    let s = |x: &serde_json::Value, k: &str| x.get(k).and_then(|y| y.as_str()).unwrap_or("").to_string();
    match v["event"].as_str()? {
        "suggestion" => {
            let t = &v["sends"];
            let listed = v.get("listed").filter(|l| l.is_object()).map(|l| {
                let n = s(l, "name");
                if n.is_empty() { s(l, "ext") } else { n }
            });
            Some(Ok(Suggestion { sends: Sends { ext: s(t, "ext"), name: s(t, "name"), what: s(t, "what"), kind: s(t, "kind") }, url: s(&v, "url"), listed }))
        }
        "failed" => Some(Err(s(&v, "message"))),
        _ => None,
    }
}

/// Only a prefilled GitHub page is ever opened.
pub fn url_ok(u: &str) -> bool { u.starts_with("https://github.com/") }

impl State {
    pub(crate) fn suggest_type(&mut self) {
        let (ext, name, what, kind) = (self.ts_ext.text.trim().to_string(), self.ts_name.text.trim().to_string(), self.ts_what.text.trim().to_string(), self.ts_kind.text.trim().to_string());
        if ext.is_empty() || name.is_empty() || what.is_empty() {
            self.tform.lock().unwrap().result = Some(Err("Fill in the extension, a plain name and what it is.".into()));
            return;
        }
        let (f, wake) = (self.tform.clone(), self.jobs.waker());
        { let mut g = f.lock().unwrap(); g.busy = true; g.result = None; }
        std::thread::spawn(move || {
            let out = std::process::Command::new(crate::engine::bin()).args(["types", "suggest", "--ext", &ext, "--name", &name, "--what", &what, "--kind", if kind.is_empty() { "none" } else { &kind }])
                .stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null()).output();
            let r = out.ok().and_then(|o| String::from_utf8_lossy(&o.stdout).lines().find_map(parse))
                .unwrap_or_else(|| Err("Couldn't prepare the suggestion right now.".into()));
            { let mut g = f.lock().unwrap(); g.busy = false; g.result = Some(r); }
            if let Some(w) = wake { w(); }
        });
    }
}

pub fn new_form() -> Shared { Arc::new(Mutex::new(Form::default())) }

pub fn section(s: &State, d: &Design) -> El {
    let t = d.theme();
    let f = s.tform.lock().unwrap().clone();
    let label = |x: &str| text(x.to_string()).font(style(d, type_::LABEL)).color(t.text_secondary);
    let mut c = col().w_full().gap(d.gap()).py(d.gap() * 1.5)
        .child(text("Suggest a file type".to_string()).font(style(d, type_::BODY)).color(t.text))
        .child(text("Missing a kind of file? Tell the project. You see exactly what would be sent first, and you press submit yourself on GitHub. Hestia sends nothing.".to_string()).font(style(d, type_::LABEL)).color(t.text_secondary).wrap_anywhere().shrink())
        .child(label("Extension, like .flac"))
        .child(field(d, "ts-ext", &s.ts_ext, ".flac", |s: &mut State| &mut s.ts_ext))
        .child(label("Plain name"))
        .child(field(d, "ts-name", &s.ts_name, "FLAC audio", |s: &mut State| &mut s.ts_name))
        .child(label("What it is"))
        .child(field(d, "ts-what", &s.ts_what, "Lossless music files", |s: &mut State| &mut s.ts_what))
        .child(label("Kind it belongs to (leave empty for none)"))
        .child(field(d, "ts-kind", &s.ts_kind, "media/music", |s: &mut State| &mut s.ts_kind))
        .child(row().child(crate::questions::action(d, "ts-go", "Review suggestion", "Preparing…", true, f.busy, |s: &mut State| s.suggest_type())));
    match &f.result {
        Some(Err(m)) => c = c.child(text(m.clone()).font(style(d, type_::LABEL)).color(d.danger()).wrap_anywhere().shrink()),
        Some(Ok(g)) => {
            if let Some(n) = &g.listed {
                c = c.child(text(format!("{n} is already in the list.")).font(style(d, type_::LABEL)).color(d.accent_color()).wrap_anywhere().shrink());
            }
            c = c.child(text("This is exactly what would be sent:".to_string()).font(style(d, type_::LABEL)).color(t.text_secondary));
            for (k, v) in [("Extension", &g.sends.ext), ("Name", &g.sends.name), ("What it is", &g.sends.what), ("Kind", &g.sends.kind)] {
                c = c.child(row().w_full().gap(d.pad()).child(text(k.to_string()).font(style(d, type_::LABEL)).color(t.text_secondary).w(d.size(100.0)))
                    .child(text(v.clone()).font(style(d, type_::LABEL)).color(t.text).grow(1.0).shrink().min_w(0.0).wrap_anywhere()));
            }
            if url_ok(&g.url) {
                let u = g.url.clone();
                c = c.child(row().child(crate::questions::button(d, "ts-open", "Open on GitHub".into(), false, move |_: &mut State| crate::account::open_url(&u))));
            }
        }
        None => {}
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_suggestion_shows_what_it_sends_and_whether_it_is_listed() {
        let l = r#"{"event":"suggestion","sends":{"ext":".flac","name":"FLAC audio","what":"Lossless music","kind":"none"},"repository":"o/r","title":"t","body":"b","url":"https://github.com/o/r/issues/new?x=1","listed":{"ext":".flac","name":"FLAC audio"}}"#;
        let g = parse(l).unwrap().unwrap();
        assert_eq!((g.sends.ext.as_str(), g.sends.kind.as_str()), (".flac", "none"));
        assert_eq!(g.listed.as_deref(), Some("FLAC audio"));
        assert!(url_ok(&g.url) && !url_ok("https://evil.example/x") && !url_ok("file:///etc/passwd"));
        let n = parse(&l.replace(r#""listed":{"ext":".flac","name":"FLAC audio"}"#, r#""listed":null"#)).unwrap().unwrap();
        assert!(n.listed.is_none());
    }
    #[test]
    fn a_refusal_is_the_engines_sentence() {
        assert_eq!(parse(r#"{"event":"failed","kind":"refused","message":"That extension is not allowed."}"#), Some(Err("That extension is not allowed.".into())));
        assert_eq!(parse("junk"), None);
    }
}
