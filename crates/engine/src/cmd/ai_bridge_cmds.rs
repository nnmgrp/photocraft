//! The AI bridge registry's commands: list connected bridges and their presets, refresh the
//! capabilities, and unload the resident LaMa helper (Unload VRAM).

use serde_json::{Value, json};

use crate::commands::CommandSpec;
use crate::{Result, Session};

use photocraft_ml::backend::{AiBackend, BridgeConfig};
use photocraft_ml::http_bridge::HttpBridge;

/// The configured bridges, in preference order.
pub(crate) fn bridge_configs(s: &Session) -> Vec<BridgeConfig> {
    s.prefs().plug_ins.ai_bridges.iter().map(|b| BridgeConfig { id: b.id.clone(), name: b.name.clone(), url: b.url.clone(), enabled: b.enabled }).collect()
}

fn bridge_json(config: &BridgeConfig, connected: &std::result::Result<HttpBridge, photocraft_ml::MlError>) -> Value {
    match connected {
        Ok(bridge) => {
            let caps = bridge.capabilities();
            json!({
                "id": config.id,
                "name": if caps.name.is_empty() { &config.name } else { &caps.name },
                "url": config.url,
                "enabled": config.enabled,
                "configureUrl": caps.configure_url,
                "transport": caps.transport,
                "presets": caps.presets,
            })
        }
        Err(error) => json!({
            "id": config.id,
            "name": config.name,
            "url": config.url,
            "enabled": config.enabled,
            "error": error.to_string(),
            "presets": [],
        }),
    }
}

fn list(s: &Session) -> Value {
    let lama = &s.prefs().plug_ins;
    let resolved = photocraft_ml::lama_serve::LamaServeClient::resolve(&lama.ai_lama_binary, &lama.ai_lama_model);
    let bridges: Vec<Value> = bridge_configs(s).iter().map(|config| bridge_json(config, &HttpBridge::connect(config.clone()))).collect();
    json!({
        "lama": {
            "binary": lama.ai_lama_binary,
            "model": lama.ai_lama_model,
            "available": resolved.is_ok(),
            "error": resolved.err().map(|e| e.to_string()),
            "resident": photocraft_ml::lama_serve::resident_loaded(),
        },
        "bridges": bridges,
    })
}

fn list_cmd(s: &mut Session, _p: &Value) -> Result<Value> {
    Ok(list(s))
}

fn refresh(s: &mut Session, _p: &Value) -> Result<Value> {
    Ok(list(s))
}

fn unload(s: &mut Session, _p: &Value) -> Result<Value> {
    photocraft_ml::lama_serve::unload();
    let mut released = 0usize;
    for config in bridge_configs(s).into_iter().filter(|b| b.enabled) {
        if let Ok(mut bridge) = HttpBridge::connect(config)
            && bridge.unload().is_ok()
        {
            released += 1;
        }
    }
    Ok(json!({ "unloaded": true, "bridges": released }))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            id: "ai.bridges.list",
            label: "List AI Bridges",
            menu: &[],
            shortcut: None,
            params: "{} -> {lama,bridges}",
            enabled: crate::commands::always,
            run: list_cmd,
            journal: false,
        },
        CommandSpec {
            id: "ai.bridges.refresh",
            label: "Refresh AI Bridges",
            menu: &[],
            shortcut: None,
            params: "{} -> {lama,bridges}",
            enabled: crate::commands::always,
            run: refresh,
            journal: false,
        },
        CommandSpec {
            id: "ai.bridges.unload",
            label: "Unload AI Models",
            menu: &[],
            shortcut: None,
            params: "{} -> {unloaded,bridges}",
            enabled: crate::commands::always,
            run: unload,
            journal: true,
        },
    ]
}
