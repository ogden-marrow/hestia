//! Hestia's own, private model runtime (#295). Its models live on 127.0.0.1:11436 (started on demand by
//! `hestia-models.socket`), in their own folder, apart from any other model server on this computer. This module decides
//! where the engine looks, whether the graphics card is free enough to load a model, and what `models pull` may download.
//! Nothing here ever stops, unloads, removes or changes anything that is not Hestia's own.

use crate::semantic::{ensure_local, local_agent};
use anyhow::{bail, Context, Result};
use serde_json::json;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// The front door of Hestia's private runtime (what the engine talks to by default).
pub const DEFAULT_HOST: &str = "http://127.0.0.1:11436";
/// The runtime's own back door behind the front door. Asking it does not wake it up, so status checks use this one.
pub const BACKEND_HOST: &str = "http://127.0.0.1:11437";
pub const DEFAULT_EMBED_MODEL: &str = "nomic-embed-text";
pub const DEFAULT_CHAT_MODELS: [&str; 2] = ["qwen3:4b-instruct-2507-q4_K_M", "qwen3.5:4b"];
/// Below this much free video memory a model is not loaded (about what the chat models need).
pub const MIN_FREE_VRAM_MB: u64 = 3072;
/// Above this graphics-card utilisation (percent) somebody else is using it.
pub const MAX_BUSY_PERCENT: u64 = 50;
const ALLOWLIST: &str = include_str!("../../packaging/models-allowlist.txt");
pub const NO_RUNTIME: &str = "Hestia's on-device models need Ollama installed; slice 2 will bundle it.";
pub const WAITING: &str = "Waiting for the graphics card: another program is using it, so Hestia will try again later.";

/// The model host: `model_host=` in the settings file, else Hestia's own runtime. Callers still pass it through `ensure_local`.
pub fn host_from(settings: Option<&str>) -> String {
    settings.and_then(|t| crate::setting_in(t, "model_host")).filter(|v| !v.is_empty()).unwrap_or_else(|| DEFAULT_HOST.into())
}

/// The embedding model: `embed_model=` in the settings, else the default.
pub fn embed_model_from(settings: Option<&str>) -> String {
    settings.and_then(|t| crate::setting_in(t, "embed_model")).filter(|v| !v.is_empty()).unwrap_or_else(|| DEFAULT_EMBED_MODEL.into())
}

/// The chat models: `model=` in the settings (one name, or several separated by commas), else the two defaults.
pub fn chat_models_from(settings: Option<&str>) -> Vec<String> {
    let set: Vec<String> = settings.and_then(|t| crate::setting_in(t, "model")).unwrap_or_default()
        .split(',').map(|m| m.trim().to_string()).filter(|m| !m.is_empty()).collect();
    if set.is_empty() { DEFAULT_CHAT_MODELS.iter().map(|m| m.to_string()).collect() } else { set }
}

fn settings_text() -> Option<String> {
    std::fs::read_to_string(PathBuf::from(std::env::var_os("HOME")?).join(".config/hestia/settings")).ok()
}
pub fn host() -> String { host_from(settings_text().as_deref()) }
pub fn embed_model() -> String { embed_model_from(settings_text().as_deref()) }
pub fn chat_models() -> Vec<String> { chat_models_from(settings_text().as_deref()) }

/// Where to look to see whether the runtime is up, without starting it: Hestia's own is asked through its back door.
pub fn probe_host(host: &str) -> String {
    if host.trim_end_matches('/') == DEFAULT_HOST { BACKEND_HOST.into() } else { host.into() }
}

/// What `models pull` may fetch: the shipped allowlist plus the models chosen in the settings.
pub fn allowed(name: &str, settings: Option<&str>) -> bool {
    let listed = ALLOWLIST.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).any(|l| l == name);
    listed || name == embed_model_from(settings) || chat_models_from(settings).iter().any(|m| m == name)
}

/// The port of a (loopback) host, if it names one.
fn port_of(host: &str) -> Option<u16> {
    let rest = host.strip_prefix("http://").or_else(|| host.strip_prefix("https://"))?;
    let authority = rest.split(['/', '?', '#']).next()?;
    authority.rsplit_once(':').and_then(|(_, p)| p.parse().ok())
}

// ---- the graphics card ------------------------------------------------------------------------------------------------

#[derive(Debug, PartialEq)]
pub enum Gpu {
    /// No graphics card Hestia can read: nothing to wait for.
    Unknown,
    Free,
    Busy(String),
}

fn judge(free_mb: u64, busy_percent: u64) -> Gpu {
    if free_mb < MIN_FREE_VRAM_MB {
        Gpu::Busy(format!("only {free_mb} MB of graphics memory is free"))
    } else if busy_percent > MAX_BUSY_PERCENT {
        Gpu::Busy(format!("the graphics card is {busy_percent}% busy"))
    } else {
        Gpu::Free
    }
}

fn nvidia() -> Option<Gpu> {
    let o = Command::new("nvidia-smi").args(["--query-gpu=memory.free,utilization.gpu", "--format=csv,noheader,nounits"]).output().ok()?;
    if !o.status.success() { return None; }
    let text = String::from_utf8_lossy(&o.stdout);
    let n: Vec<u64> = text.lines().next()?.split(',').filter_map(|x| x.trim().parse().ok()).collect();
    (n.len() == 2).then(|| judge(n[0], n[1]))
}

/// AMD cards say it in sysfs: `<drm>/card*/device/{mem_info_vram_total,mem_info_vram_used,gpu_busy_percent}`.
fn amd(drm: &Path) -> Option<Gpu> {
    let mut cards: Vec<PathBuf> = std::fs::read_dir(drm).ok()?.flatten().map(|e| e.path().join("device")).filter(|d| d.join("mem_info_vram_total").is_file()).collect();
    cards.sort();
    let d = cards.first()?;
    let num = |f: &str| std::fs::read_to_string(d.join(f)).ok().and_then(|t| t.trim().parse::<u64>().ok());
    let (total, used) = (num("mem_info_vram_total")?, num("mem_info_vram_used")?);
    Some(judge(total.saturating_sub(used) / 1_000_000, num("gpu_busy_percent").unwrap_or(0)))
}

/// Is the graphics card free enough to load a model? Reads only; never touches another process.
pub fn gpu_check(drm: &Path) -> Gpu {
    nvidia().or_else(|| amd(drm)).unwrap_or(Gpu::Unknown)
}

fn wait_file(dir: &Path) -> PathBuf { dir.join("models-wait.json") }

/// The plain sentence for a job that is waiting for the graphics card right now, if one is.
pub fn waiting(dir: &Path) -> Option<String> {
    let t = std::fs::read_to_string(wait_file(dir)).ok()?;
    if let Gpu::Busy(_) = gpu_check(Path::new("/sys/class/drm")) { serde_json::from_str::<serde_json::Value>(&t).ok()?["sentence"].as_str().map(String::from) } else { None }
}

/// A job asks before it loads a model. `Err(Deferred)` means: not now, try again later; nothing was loaded or touched.
#[derive(Debug)]
pub struct Deferred(pub String);
impl std::fmt::Display for Deferred {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f, "{}", self.0) }
}
impl std::error::Error for Deferred {}

fn loaded_any(host: &str) -> bool {
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_millis(800)).redirects(0).build();
    agent.get(&format!("{}/api/ps", probe_host(host).trim_end_matches('/'))).call().ok().and_then(|r| r.into_json::<serde_json::Value>().ok())
        .is_some_and(|v| v["models"].as_array().is_some_and(|m| !m.is_empty()))
}

/// Gate a job on the graphics card (`drm` is `/sys/class/drm`). If the runtime already holds a model, loading the next one is a swap
/// (one model at a time), not new pressure, so the job goes ahead.
pub fn gate(host: &str, dir: &Path, drm: &Path) -> Result<()> {
    ensure_local(host)?;
    if let Gpu::Busy(why) = gpu_check(drm) {
        if !loaded_any(host) {
            let sentence = format!("{WAITING} ({why}.)");
            let _ = std::fs::create_dir_all(dir);
            let _ = std::fs::write(wait_file(dir), json!({"sentence": WAITING, "why": why, "at": chrono::Utc::now().to_rfc3339()}).to_string());
            return Err(Deferred(sentence).into());
        }
    }
    let _ = std::fs::remove_file(wait_file(dir));
    Ok(())
}

pub fn is_deferred(e: &anyhow::Error) -> bool { e.downcast_ref::<Deferred>().is_some() }

// ---- status ----------------------------------------------------------------------------------------------------------

/// Is there an `ollama` Hestia's runtime could start? (the unit finds it the same way: the PATH, plus the usual places)
pub fn runtime_installed() -> bool {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let extra = ["/usr/local/bin", "/usr/bin", "/bin", "/snap/bin"].map(PathBuf::from);
    std::env::split_paths(&path).chain(extra).any(|d| d.join("ollama").is_file())
}

/// One JSON line the app can show: where the models are, whether they are up, and plain sentences for what is wrong.
pub fn status_json(host: &str, dir: &Path) -> serde_json::Value {
    let probe = probe_host(host);
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_millis(800)).redirects(0).build();
    let up = ensure_local(&probe).is_ok() && agent.get(&format!("{}/api/ps", probe.trim_end_matches('/'))).call().is_ok();
    let own = host.trim_end_matches('/') == DEFAULT_HOST;
    json!({
        "host": host, "private": own, "up": up,
        "starts_when_needed": own,
        "runtime_missing": (own && !up && !runtime_installed()).then_some(NO_RUNTIME),
        "waiting": waiting(dir),
    })
}

// ---- pull -------------------------------------------------------------------------------------------------------------

/// `lifestream models pull NAME`: download one allowed model into Hestia's own runtime, printing one JSON line per step.
pub fn pull(name: &str, host: &str, settings: Option<&str>, out: &mut impl Write) -> Result<()> {
    if !name.chars().all(|c| c.is_ascii_alphanumeric() || ".-_:/".contains(c)) || name.is_empty() || name.len() > 100 {
        bail!("'{name}' is not a model name");
    }
    if !allowed(name, settings) {
        bail!("'{name}' is not on Hestia's list of models (packaging/models-allowlist.txt) and is not the model chosen in the settings; nothing was downloaded");
    }
    ensure_local(host)?;
    if port_of(host) == Some(11434) {
        bail!("{host} is the usual port of a system Ollama; Hestia only downloads into its own runtime (model_host={DEFAULT_HOST}); nothing was downloaded");
    }
    let agent = local_agent(Duration::from_secs(3600));
    let resp = agent.post(&format!("{}/api/pull", host.trim_end_matches('/'))).send_json(json!({"model": name, "stream": true}))
        .with_context(|| format!("could not reach the model runtime at {host}: {NO_RUNTIME}"))?;
    for line in std::io::BufReader::new(resp.into_reader()).lines() {
        let v: serde_json::Value = serde_json::from_str(&line?).context("unreadable progress from the model runtime")?;
        if let Some(e) = v["error"].as_str() {
            writeln!(out, "{}", json!({"event": "error", "model": name, "message": e}))?;
            bail!("downloading {name} failed: {e}");
        }
        writeln!(out, "{}", json!({"event": "progress", "model": name, "status": v["status"], "completed": v["completed"], "total": v["total"]}))?;
    }
    writeln!(out, "{}", json!({"event": "done", "model": name}))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_hestias_own_runtime_never_the_system_one() {
        assert_eq!(host_from(None), "http://127.0.0.1:11436");
        assert_eq!(host_from(Some("scheme=dark\n")), "http://127.0.0.1:11436");
        assert_eq!(host_from(Some("model_host=\n")), "http://127.0.0.1:11436");
        assert!(!DEFAULT_HOST.contains("11434") && !BACKEND_HOST.contains("11434"));
        assert_eq!(crate::semantic::DEFAULT_HOST, DEFAULT_HOST);
    }

    #[test]
    fn settings_override_the_host_and_models() {
        let s = "scheme=dark\nmodel_host=http://localhost:9999\nmodel=a:1, b:2\nembed_model=emb\n";
        assert_eq!(host_from(Some(s)), "http://localhost:9999");
        assert_eq!(chat_models_from(Some(s)), vec!["a:1", "b:2"]);
        assert_eq!(embed_model_from(Some(s)), "emb");
        assert_eq!(chat_models_from(None), DEFAULT_CHAT_MODELS.map(String::from).to_vec());
        assert_eq!(embed_model_from(None), DEFAULT_EMBED_MODEL);
    }

    #[test]
    fn a_non_loopback_override_is_still_refused() {
        let h = host_from(Some("model_host=http://203.0.113.9:11434\n"));
        assert!(ensure_local(&h).is_err());
        assert!(gate(&h, Path::new("/nonexistent"), Path::new("/nonexistent")).is_err());
        assert!(pull("nomic-embed-text", &h, None, &mut Vec::new()).is_err());
    }

    #[test]
    fn status_asks_the_back_door_so_it_never_wakes_the_runtime() {
        assert_eq!(probe_host(DEFAULT_HOST), BACKEND_HOST);
        assert_eq!(probe_host("http://127.0.0.1:9999"), "http://127.0.0.1:9999");
    }

    #[test]
    fn pull_allowlist_holds_the_defaults_and_the_chosen_model_only() {
        assert!(allowed(DEFAULT_EMBED_MODEL, None));
        for m in DEFAULT_CHAT_MODELS { assert!(allowed(m, None), "{m}"); }
        assert!(!allowed("llama3.3:70b", None));
        assert!(!allowed("", None));
        assert!(allowed("mine:7b", Some("model=mine:7b\n")));
        assert!(!allowed("mine:7b", Some("model=other\n")));
        let mut out = Vec::new();
        let e = pull("llama3.3:70b", DEFAULT_HOST, None, &mut out).unwrap_err().to_string();
        assert!(e.contains("not on Hestia's list") && out.is_empty());
        assert!(pull("x;rm -rf", DEFAULT_HOST, Some("model=x;rm -rf\n"), &mut out).is_err(), "odd characters are never a model name");
    }

    #[test]
    fn pull_refuses_the_system_ollama_port() {
        let e = pull("nomic-embed-text", "http://127.0.0.1:11434", None, &mut Vec::new()).unwrap_err().to_string();
        assert!(e.contains("own runtime"), "{e}");
    }

    #[test]
    fn busy_means_little_free_memory_or_a_busy_card() {
        assert_eq!(judge(8000, 3), Gpu::Free);
        assert!(matches!(judge(1000, 3), Gpu::Busy(_)));
        assert!(matches!(judge(8000, 51), Gpu::Busy(_)));
        assert_eq!(judge(8000, 50), Gpu::Free);
        assert_eq!(judge(MIN_FREE_VRAM_MB, 0), Gpu::Free);
    }

    #[test]
    fn amd_cards_are_read_from_sysfs() {
        let d = std::env::temp_dir().join(format!("hestia-drm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let dev = d.join("card0/device");
        std::fs::create_dir_all(&dev).unwrap();
        for (f, v) in [("mem_info_vram_total", "8000000000"), ("mem_info_vram_used", "7500000000"), ("gpu_busy_percent", "5")] { std::fs::write(dev.join(f), v).unwrap(); }
        assert!(matches!(amd(&d), Some(Gpu::Busy(_))), "500 MB free is not enough");
        std::fs::write(dev.join("mem_info_vram_used"), "1000000000").unwrap();
        assert_eq!(amd(&d), Some(Gpu::Free));
        std::fs::write(dev.join("gpu_busy_percent"), "90").unwrap();
        assert!(matches!(amd(&d), Some(Gpu::Busy(_))));
        let _ = std::fs::remove_dir_all(&d);
    }
}
