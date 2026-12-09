//! The AI bridge registry's commands: list the connected bridges and their cached presets,
//! refresh the capabilities in the background, and unload the resident models (Unload VRAM).
//!
//! `ai.bridges.list` never talks to a bridge: the UI calls it while drawing, so it only reads a
//! cache kept fresh by `ai.bridges.refresh` (and by the first `list` after the configured list
//! changes). The cache's revision lets the UI rebuild its preset menus when a background refresh
//! finishes; the draft `bridges` of `refresh` lets Preferences ask about edits it has not applied.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use serde_json::{Value, json};

use crate::commands::CommandSpec;
use crate::prefs::AiBridgePref;
use crate::{EngineError, Result, Session};

use photocraft_ml::backend::{AiBackend, BridgeCapabilities, BridgeConfig, PresetInfo};
use photocraft_ml::http_bridge::{HttpBridge, default_manifest_dir, is_safe_http_url, load_manifests};

/// How long asking one bridge for its capabilities may take in the background. The listing stays
/// instant even when a bridge hangs; its presets simply arrive with the next revision.
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(2);
/// A capabilities reply is small; more than this is not a capabilities document.
const MAX_CAPABILITIES: u64 = 4 << 20;
/// How often the background poll looks at a bridge's job (the capabilities call has no job).
const DISCOVERY_POLL: Duration = Duration::from_millis(50);

fn bad(msg: impl Into<String>) -> EngineError {
    EngineError::BadParams { cmd: "ai.bridges.refresh".into(), msg: msg.into() }
}

/// Manifests merged with the preferences; a preference with the same id wins (its URL, name and
/// enabled flag replace the manifest's).
fn merge_bridges(manifests: Vec<BridgeConfig>, prefs: &[AiBridgePref]) -> Vec<BridgeConfig> {
    let mut out = manifests;
    for pref in prefs {
        let config = BridgeConfig { id: pref.id.clone(), name: pref.name.clone(), url: pref.url.clone(), enabled: pref.enabled };
        if let Some(slot) = out.iter_mut().find(|b| b.id == config.id) {
            *slot = config;
        } else {
            out.push(config);
        }
    }
    out
}

/// Enabled bridges that have a URL, in preference order.
fn enabled_only(bridges: Vec<BridgeConfig>) -> Vec<BridgeConfig> {
    bridges.into_iter().filter(|b| b.enabled && !b.url.trim().is_empty()).collect()
}

/// Every bridge the engine knows: the `plugins/ai-bridges/*.json` manifests beside the app and
/// the Preferences › Plug-ins list, which wins by id.
pub(crate) fn effective_bridges(s: &Session) -> Vec<BridgeConfig> {
    let manifests = default_manifest_dir().map(|dir| load_manifests(&dir)).unwrap_or_default();
    merge_bridges(manifests, &s.prefs().plug_ins.ai_bridges)
}

/// The bridges an AI fill may use: enabled, with a URL.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn enabled_bridges(s: &Session) -> Vec<BridgeConfig> {
    enabled_only(effective_bridges(s))
}

/// One bridge's last capabilities answer, or why it has none.
#[derive(Clone, Debug)]
struct CachedBridge {
    capabilities: Option<BridgeCapabilities>,
    error: Option<String>,
}

/// The capabilities cache shared by every session (the bridges belong to the app, not a document).
#[derive(Default)]
struct BridgeCache {
    /// The enabled bridge list (`id`, URL) the entries were fetched for.
    fingerprint: String,
    entries: HashMap<String, CachedBridge>,
    /// Bumped when the configured list changes and when a background refresh finishes.
    revision: u64,
    /// A background refresh is running; the UI polls `list` until it ends.
    refreshing: bool,
}

fn cache() -> &'static Mutex<BridgeCache> {
    static CACHE: OnceLock<Mutex<BridgeCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(BridgeCache::default()))
}

fn locked() -> MutexGuard<'static, BridgeCache> {
    cache().lock().unwrap_or_else(PoisonError::into_inner)
}

/// A bridge's identity in the cache: its id and URL (a changed URL is a different answer).
fn key(config: &BridgeConfig) -> String {
    format!("{}\u{1f}{}", config.id, config.url.trim())
}

fn fingerprint(configs: &[BridgeConfig]) -> String {
    let mut out = String::new();
    for config in configs {
        out.push_str(&key(config));
        out.push('\u{1e}');
    }
    out
}

/// Ask every bridge for its capabilities on a worker thread, then publish the answers.
fn start_discovery(configs: Vec<BridgeConfig>) {
    let spawned = std::thread::Builder::new().name("photocraft-ai-bridges".into()).spawn(move || {
        let answers: Vec<(String, CachedBridge)> = configs
            .into_iter()
            .map(|config| {
                let key = key(&config);
                let answer = match HttpBridge::connect_with(config, DISCOVERY_TIMEOUT, MAX_CAPABILITIES, DISCOVERY_POLL) {
                    Ok(bridge) => CachedBridge { capabilities: Some(bridge.capabilities().clone()), error: None },
                    Err(error) => CachedBridge { capabilities: None, error: Some(error.to_string()) },
                };
                (key, answer)
            })
            .collect();
        let mut cache = locked();
        for (key, answer) in answers {
            cache.entries.insert(key, answer);
        }
        cache.refreshing = false;
        cache.revision = cache.revision.wrapping_add(1);
    });
    if let Err(error) = spawned {
        log::warn!("couldn't start the AI bridge refresh: {error}");
        let mut cache = locked();
        cache.refreshing = false;
        cache.revision = cache.revision.wrapping_add(1);
    }
}

/// Mark the cache stale for `configs` and start a background refresh when one is not running.
/// `force` asks again even when the configured list is unchanged (the Refresh button).
fn request_refresh(configs: Vec<BridgeConfig>, force: bool) {
    let mut cache = locked();
    let wanted = fingerprint(&configs);
    let changed = cache.fingerprint != wanted;
    if changed {
        cache.fingerprint = wanted;
        cache.entries.retain(|entry_key, _| configs.iter().any(|config| key(config) == *entry_key));
        cache.revision = cache.revision.wrapping_add(1);
    }
    let missing = configs.iter().any(|config| !cache.entries.contains_key(&key(config)));
    let start = !cache.refreshing && (force || changed || missing);
    if start {
        cache.refreshing = true;
    }
    drop(cache);
    if start {
        start_discovery(configs);
    }
}

/// One bridge's JSON as the UI reads it: from the cache only, with an unsafe configure URL dropped.
fn bridge_json(config: &BridgeConfig, cached: Option<&CachedBridge>) -> Value {
    let name = cached.and_then(|c| c.capabilities.as_ref()).map(|caps| if caps.name.is_empty() { &config.name } else { &caps.name }).unwrap_or(&config.name);
    let configure_url = cached.and_then(|c| c.capabilities.as_ref()).and_then(|caps| caps.configure_url.as_deref()).filter(|url| is_safe_http_url(url));
    let presets: &[PresetInfo] = cached.and_then(|c| c.capabilities.as_ref()).map_or(&[], |caps| caps.presets.as_slice());
    let transport = cached.and_then(|c| c.capabilities.as_ref()).map_or("files", |caps| caps.transport.as_str());
    let mut value = json!({
        "id": config.id,
        "name": name,
        "url": config.url,
        "enabled": config.enabled,
        "configureUrl": configure_url,
        "transport": transport,
        "presets": presets,
    });
    if let Some(error) = cached.and_then(|c| c.error.as_deref()) {
        value["error"] = json!(error);
    } else if cached.and_then(|c| c.capabilities.as_ref()).is_none() {
        value["pending"] = json!(true);
    }
    value
}

/// The cached listing for `configs`; never connects.
fn cached_listing(s: &Session, configs: &[BridgeConfig]) -> Value {
    let lama = &s.prefs().plug_ins;
    let resolved = photocraft_ml::lama_serve::LamaServeClient::resolve(&lama.ai_lama_binary, &lama.ai_lama_model);
    let cache = locked();
    let bridges: Vec<Value> = configs.iter().map(|config| bridge_json(config, cache.entries.get(&key(config)))).collect();
    json!({
        "lama": {
            "binary": lama.ai_lama_binary,
            "model": lama.ai_lama_model,
            "available": resolved.is_ok(),
            "error": resolved.err().map(|e| e.to_string()),
            "resident": photocraft_ml::lama_serve::resident_loaded(),
        },
        "bridges": bridges,
        "revision": cache.revision,
        "refreshing": cache.refreshing,
    })
}

fn list(s: &Session) -> Value {
    let configs = enabled_bridges(s);
    request_refresh(configs.clone(), false);
    cached_listing(s, &configs)
}

fn list_cmd(s: &mut Session, _p: &Value) -> Result<Value> {
    Ok(list(s))
}

/// The draft Bridges list of the Preferences dialog, or the saved one.
fn requested_bridges(s: &Session, p: &Value) -> Result<Vec<BridgeConfig>> {
    let Some(value) = p.get("bridges") else { return Ok(enabled_bridges(s)) };
    let list = value.as_array().ok_or_else(|| bad("`bridges` must be an array"))?;
    let mut out = Vec::with_capacity(list.len());
    for entry in list {
        let config: BridgeConfig = serde_json::from_value(entry.clone()).map_err(|e| bad(format!("bad bridge entry: {e}")))?;
        out.push(config);
    }
    Ok(enabled_only(out))
}

fn refresh(s: &mut Session, p: &Value) -> Result<Value> {
    let configs = requested_bridges(s, p)?;
    request_refresh(configs.clone(), true);
    Ok(cached_listing(s, &configs))
}

fn unload(s: &mut Session, _p: &Value) -> Result<Value> {
    let configs = enabled_bridges(s);
    let count = configs.len();
    let spawned = std::thread::Builder::new().name("photocraft-ai-unload".into()).spawn(move || {
        photocraft_ml::lama_serve::unload();
        for config in configs {
            if let Ok(mut bridge) = HttpBridge::connect_with(config, DISCOVERY_TIMEOUT, MAX_CAPABILITIES, DISCOVERY_POLL) {
                let _ = bridge.unload();
            }
        }
    });
    if let Err(error) = spawned {
        log::warn!("couldn't start the AI unload in the background ({error}); unloading LaMa now");
        photocraft_ml::lama_serve::unload();
    }
    Ok(json!({ "unloaded": true, "bridges": count, "background": true }))
}

/// Release the resident LaMa helper when the app exits. The engine owns the helper, so the app
/// shell calls this without depending on `photocraft-ml`.
pub fn unload_local() {
    photocraft_ml::lama_serve::unload();
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            id: "ai.bridges.list",
            label: "List AI Bridges",
            menu: &[],
            shortcut: None,
            params: "{} -> {lama,bridges,revision,refreshing}",
            enabled: crate::commands::always,
            run: list_cmd,
            journal: false,
        },
        CommandSpec {
            id: "ai.bridges.refresh",
            label: "Refresh AI Bridges",
            menu: &[],
            shortcut: None,
            params: r#"{"bridges":[{"id":str,"name":str,"url":str,"enabled":bool}]?} -> {lama,bridges,revision,refreshing}"#,
            enabled: crate::commands::always,
            run: refresh,
            journal: false,
        },
        CommandSpec {
            id: "ai.bridges.unload",
            label: "Unload AI Models",
            menu: &[],
            shortcut: None,
            params: "{} -> {unloaded,bridges,background}",
            enabled: crate::commands::always,
            run: unload,
            journal: true,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(id: &str, url: &str, enabled: bool) -> BridgeConfig {
        BridgeConfig { id: id.into(), name: format!("manifest {id}"), url: url.into(), enabled }
    }

    fn pref(id: &str, url: &str, enabled: bool) -> AiBridgePref {
        AiBridgePref { id: id.into(), name: format!("pref {id}"), url: url.into(), enabled }
    }

    #[test]
    fn preferences_replace_a_manifest_bridge_with_the_same_id() {
        let merged = merge_bridges(
            vec![manifest("a", "http://127.0.0.1:1", true), manifest("b", "http://127.0.0.1:2", true)],
            &[pref("a", "http://127.0.0.1:3", false), pref("c", "http://127.0.0.1:4", true)],
        );
        assert_eq!(merged.iter().map(|b| b.id.as_str()).collect::<Vec<_>>(), ["a", "b", "c"]);
        let a = merged.iter().find(|b| b.id == "a").unwrap_or_else(|| panic!("no bridge a"));
        assert_eq!((a.name.as_str(), a.url.as_str(), a.enabled), ("pref a", "http://127.0.0.1:3", false));
        assert!(merged.iter().any(|b| b.id == "b" && b.name == "manifest b"));
    }

    #[test]
    fn only_enabled_bridges_with_a_url_are_offered() {
        let bridges = enabled_only(vec![manifest("on", "http://127.0.0.1:1", true), manifest("off", "http://127.0.0.1:2", false), manifest("empty", "", true)]);
        assert_eq!(bridges.iter().map(|b| b.id.as_str()).collect::<Vec<_>>(), ["on"]);
    }

    #[test]
    fn refresh_accepts_a_draft_bridge_list_and_rejects_a_malformed_one() {
        let mut s = Session::new();
        assert!(s.execute("ai.bridges.refresh", json!({"bridges": "draft"})).is_err());
        assert!(s.execute("ai.bridges.refresh", json!({"bridges": [{"id": 1}]})).is_err());
        // Disabled and empty-URL drafts are asked about by nobody.
        let value = s
            .execute(
                "ai.bridges.refresh",
                json!({"bridges": [
                    {"id": "off", "name": "Off", "url": "http://127.0.0.1:9", "enabled": false},
                    {"id": "blank", "name": "Blank", "url": "", "enabled": true},
                ]}),
            )
            .unwrap();
        assert_eq!(value["bridges"].as_array().map(Vec::len), Some(0));
    }
}
