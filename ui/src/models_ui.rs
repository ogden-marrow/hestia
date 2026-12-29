//! Which models Hestia uses, where they come from, whether each is on this computer, and the one way to get
//! them: a Download button per model (never automatic). Also the model setting (`model=`, `embed_model=`).

use super::{field, style, State};
use crate::design::Design;
use rune::tok::type_;
use rune::{col, el, row, text, El};
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

pub const SOURCE: &str = "Ollama's public library, run privately on this computer. Nothing you own is sent anywhere; only the model is downloaded.";

/// A download, as the engine reports it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pull {
    pub status: String,
    pub done: u64,
    pub total: u64,
    pub error: Option<String>,
    pub running: bool,
}

pub type Pulls = Arc<Mutex<HashMap<String, Pull>>>;

/// One line of `lifestream models pull`.
pub fn parse_pull(line: &str, p: &mut Pull) {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) else { return };
    match v["event"].as_str() {
        Some("progress") => {
            p.status = v["status"].as_str().unwrap_or("").to_string();
            if let Some(t) = v["total"].as_u64() { p.total = t; p.done = v["completed"].as_u64().unwrap_or(0); }
        }
        Some("done") => { p.status = "done".into(); p.error = None; }
        Some("error") => p.error = Some(v["message"].as_str().unwrap_or("The download did not finish.").to_string()),
        _ => {}
    }
}

/// What a person reads for a download in progress.
pub fn progress_line(p: &Pull) -> String {
    match (p.done * 100).checked_div(p.total) {
        Some(pct) => format!("Downloading… {pct}%  ({} of {})", lifestream::human(p.done), lifestream::human(p.total)),
        None => "Starting the download…".into(),
    }
}

/// Names the engine will accept: letters, digits and `: . _ - /`, no spaces.
pub fn name_ok(n: &str) -> bool {
    !n.is_empty() && n.len() <= 80 && n.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '.' | '_' | '-' | '/'))
}

/// A comma list of one or two chat models; `None` if it is not one.
pub fn chat_list(v: &str) -> Option<Vec<String>> {
    let l: Vec<String> = v.split(',').map(|m| m.trim().to_string()).filter(|m| !m.is_empty()).collect();
    ((1..=2).contains(&l.len()) && l.iter().all(|m| name_ok(m))).then_some(l)
}

pub struct Want { pub name: String, pub what: &'static str }

/// The models in use right now: the search model, then the folder-suggestion models.
pub fn wanted(model: &str, embed: &str) -> Vec<Want> {
    let embed = if embed.is_empty() { lifestream::models::DEFAULT_EMBED_MODEL.to_string() } else { embed.to_string() };
    let chat = if model.is_empty() { lifestream::models::DEFAULT_CHAT_MODELS.iter().map(|m| m.to_string()).collect() } else { chat_list(model).unwrap_or_default() };
    let mut v = vec![Want { name: embed, what: "Search by meaning" }];
    v.extend(chat.into_iter().enumerate().map(|(i, name)| Want { name, what: if i == 0 { "Folder suggestions (first opinion)" } else { "Folder suggestions (second opinion)" } }));
    v
}

/// On this computer? Ollama lists a bare name as `name:latest`.
pub fn size_of(installed: &[(String, f64)], name: &str) -> Option<f64> {
    installed.iter().find(|(n, _)| n == name || *n == format!("{name}:latest")).map(|(_, gb)| *gb)
}

impl State {
    /// Download one model into Hestia's own runtime. Only ever from a button.
    pub(crate) fn pull_model(&mut self, name: String) {
        if self.pulls.lock().unwrap().get(&name).is_some_and(|p| p.running) { return; }
        self.pulls.lock().unwrap().insert(name.clone(), Pull { running: true, ..Default::default() });
        let (pulls, wake) = (self.pulls.clone(), self.jobs.waker());
        std::thread::spawn(move || {
            let mut p = Pull { running: true, ..Default::default() };
            let child = Command::new(crate::engine::bin()).args(["models", "pull", &name]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn();
            match child {
                Ok(mut c) => {
                    if let Some(out) = c.stdout.take() {
                        for line in BufReader::new(out).lines().map_while(Result::ok) {
                            parse_pull(&line, &mut p);
                            pulls.lock().unwrap().insert(name.clone(), p.clone());
                            if let Some(w) = &wake { w(); }
                        }
                    }
                    let ok = c.wait().map(|s| s.success()).unwrap_or(false);
                    if !ok && p.error.is_none() { p.error = Some("The download did not finish. Nothing was changed.".into()); }
                }
                Err(e) => p.error = Some(format!("Couldn't start the download: {e}")),
            }
            p.running = false;
            pulls.lock().unwrap().insert(name, p);
            if let Some(w) = wake { w(); }
        });
    }

    /// Save the model setting from the two fields; an empty field means the built-in choice.
    pub(crate) fn apply_models(&mut self) {
        let (m, e) = (self.model_ed.text.trim().to_string(), self.embed_ed.text.trim().to_string());
        if !m.is_empty() && chat_list(&m).is_none() { self.msg = "Folder-suggestion models: give one or two names separated by a comma, like qwen3:4b-instruct-2507-q4_K_M.".into(); return; }
        if !e.is_empty() && !name_ok(&e) { self.msg = "The search model name can only have letters, digits and : . _ - /".into(); return; }
        self.settings.model = m.split(',').map(str::trim).collect::<Vec<_>>().join(",");
        self.settings.embed_model = e;
        self.settings.save();
        self.msg = "Saved. Any model you have not downloaded yet needs its Download button.".into();
    }

    pub(crate) fn reset_models(&mut self) {
        self.model_ed = rune::TextEdit::new("");
        self.embed_ed = rune::TextEdit::new("");
        self.settings.model.clear();
        self.settings.embed_model.clear();
        self.settings.save();
        self.msg = "Back to the models Hestia ships with.".into();
    }
}

/// The whole section, for System and Settings.
pub fn section(s: &State, d: &Design) -> El {
    let t = d.theme();
    let acc = d.accent_color();
    let pulls = s.pulls.lock().unwrap().clone();
    let mut c = col().w_full().gap(d.gap())
        .child(text(format!("Hestia reads your folders with small AI models that run on this computer. They come from {SOURCE}")).font(style(d, type_::LABEL)).color(t.text_secondary).wrap_anywhere().shrink())
        .child(text("Hestia never downloads a model by itself. Press Download when you want one.".to_string()).font(style(d, type_::LABEL)).color(t.text_secondary).wrap_anywhere().shrink());
    for (i, w) in wanted(&s.settings.model, &s.settings.embed_model).into_iter().enumerate() {
        let size = size_of(&s.status.installed, &w.name);
        let p = pulls.get(&w.name).cloned().unwrap_or_default();
        let (line, line_color) = if p.running { (progress_line(&p), acc) }
            else if let Some(e) = &p.error { (e.clone(), d.danger()) }
            else if let Some(gb) = size { (format!("Downloaded · {gb:.1} GB"), t.text_secondary) }
            else { ("Not downloaded yet. Press Download to get it.".to_string(), t.text_secondary) };
        let key = format!("model-dl-{i}");
        let name = w.name.clone();
        let button = if size.is_some() && !p.running { el().size(0.0, 0.0) } else {
            crate::questions::action(d, &key, "Download", "Downloading…", true, p.running, move |s: &mut State| s.pull_model(name.clone()))
        };
        let pct = if p.running && p.total > 0 { (p.done as f32 / p.total as f32).clamp(0.0, 1.0) } else { 0.0 };
        c = c.child(col().w_full().gap(4.0).py(d.gap() * 0.5)
            .child(row().w_full().gap(d.pad()).center_y()
                .child(col().grow(1.0).shrink().min_w(0.0).gap(2.0)
                    .child(text(w.name.clone()).font(style(d, type_::BODY)).color(t.text).wrap_anywhere().shrink())
                    .child(text(format!("{} · {line}", w.what)).font(style(d, type_::LABEL)).color(line_color).wrap_anywhere().shrink()))
                .child(button))
            .children((p.running && p.total > 0).then(|| el().w(d.size(300.0)).h(4.0).radius(2.0).fill(t.control_track).child(el().w(d.size(300.0) * pct).h(4.0).radius(2.0).fill(acc)))));
    }
    c
}

/// The model setting: which models to use. Empty means the ones Hestia ships with.
pub fn setting_fields(s: &State, d: &Design) -> El {
    let t = d.theme();
    col().w_full().gap(d.gap())
        .child(text("Folder-suggestion models (one or two, separated by a comma)".to_string()).font(style(d, type_::LABEL)).color(t.text_secondary))
        .child(field(d, "set-model", &s.model_ed, &lifestream::models::DEFAULT_CHAT_MODELS.join(", "), |s: &mut State| &mut s.model_ed))
        .child(text("Search model".to_string()).font(style(d, type_::LABEL)).color(t.text_secondary))
        .child(field(d, "set-embed", &s.embed_ed, lifestream::models::DEFAULT_EMBED_MODEL, |s: &mut State| &mut s.embed_ed))
        .child(row().gap(d.gap())
            .child(crate::questions::button(d, "set-models-save", "Save".into(), true, |s: &mut State| s.apply_models()))
            .child(crate::questions::quiet(d, "set-models-reset", "Use the built-in models", |s: &mut State| s.reset_models())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_lines_become_a_percentage() {
        let mut p = Pull::default();
        parse_pull(r#"{"event":"progress","model":"m","status":"pulling","completed":50,"total":200}"#, &mut p);
        assert_eq!(progress_line(&p), "Downloading… 25%  (50 B of 200 B)");
        parse_pull(r#"{"event":"error","model":"m","message":"no such model"}"#, &mut p);
        assert_eq!(p.error.as_deref(), Some("no such model"));
        parse_pull(r#"{"event":"done","model":"m"}"#, &mut p);
        assert!(p.error.is_none());
    }

    #[test]
    fn the_three_default_models_are_named_and_a_bare_name_matches_latest() {
        let w: Vec<String> = wanted("", "").into_iter().map(|w| w.name).collect();
        assert_eq!(w, ["nomic-embed-text", "qwen3:4b-instruct-2507-q4_K_M", "qwen3.5:4b"]);
        assert_eq!(size_of(&[("nomic-embed-text:latest".into(), 0.3)], "nomic-embed-text"), Some(0.3));
        assert_eq!(size_of(&[], "qwen3.5:4b"), None);
    }

    #[test]
    fn model_names_are_checked() {
        assert!(chat_list("a:1, b:2").is_some());
        assert!(chat_list("a, b, c").is_none());
        assert!(chat_list("bad name").is_none());
        assert!(chat_list("").is_none());
        assert!(!name_ok("x; rm"));
    }
}
