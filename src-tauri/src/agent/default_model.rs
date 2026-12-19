//! 机器人没指定模型时，读各引擎自己配置的默认模型。
//!
//! Codex、Antigravity 的运行输出里都不带模型名，只能从它们的配置里读：
//! - Codex：`~/.codex/config.toml` 顶层的 `model = "..."`（选了 profile 时取 `[profiles.<名>]` 里的）；
//! - Antigravity：`~/.gemini/antigravity-cli/settings.json` 的 `model`。这里存的是显示名
//!   （如 `Gemini 4 Neon (Medium)`），换成 `agy models` 里的 id 写法（`gemini-4-neon-medium`）。
//! - dsh：配置是多层 patch 组装出来的，自己解析不可靠。用最近一次按 dsh 实际配置列模型时拿到的默认模型
//!   （`提供方/模型`，环境检查、设置页取模型时更新，见 `agent::dsh`）；客户端启动后还没列过就读不到。
//! - Claude 在运行输出（init）里自己报模型，这里不管。
//!
//! 读的是此刻的配置：旧运行记录没存模型时也按它显示（默认模型改过的话会不准）。60 秒缓存。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::store::config::Engine;

const CACHE_TTL: Duration = Duration::from_secs(60);

/// 用户主目录。单测里改到隔离目录，不读真实配置。
fn user_home() -> Option<PathBuf> {
    if cfg!(test) {
        return Some(crate::platform::paths::data_dir().join("user-home"));
    }
    dirs::home_dir()
}

/// 引擎配置里的默认模型；读不到为 None。
pub fn default_model(engine: Engine) -> Option<String> {
    static CACHE: Mutex<Option<HashMap<Engine, (Instant, Option<String>)>>> = Mutex::new(None);
    if !cfg!(test) {
        let g = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, v)) = g.as_ref().and_then(|m| m.get(&engine)) {
            if at.elapsed() < CACHE_TTL {
                return v.clone();
            }
        }
    }
    let v = read(engine);
    if !cfg!(test) {
        CACHE.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(engine, (Instant::now(), v.clone()));
    }
    v
}

fn read(engine: Engine) -> Option<String> {
    let home = user_home()?;
    match engine {
        Engine::Claude => None,
        Engine::Codex => codex_model(&std::fs::read_to_string(home.join(".codex").join("config.toml")).ok()?),
        Engine::Agy => agy_model(&std::fs::read_to_string(home.join(".gemini").join("antigravity-cli").join("settings.json")).ok()?),
        Engine::Dsh => crate::agent::dsh::last_default(),
    }
}

/// `key = "value"` 这一行的值（只认字符串）。
fn toml_str(line: &str, key: &str) -> Option<String> {
    let (k, v) = line.split_once('=')?;
    if k.trim() != key {
        return None;
    }
    let v = v.split('#').next()?.trim();
    let v = v.strip_prefix('"').and_then(|s| s.strip_suffix('"')).or_else(|| v.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))?;
    (!v.trim().is_empty()).then(|| v.trim().to_string())
}

/// Codex 配置里的默认模型：选了 profile 且 profile 里写了模型，用 profile 的；否则用顶层的。
pub fn codex_model(toml: &str) -> Option<String> {
    let mut section = String::new();
    let (mut top, mut profile) = (None, None);
    let mut profiles: HashMap<String, String> = HashMap::new();
    for line in toml.lines().map(str::trim) {
        if line.starts_with('[') {
            section = line.trim_matches(|c| c == '[' || c == ']').trim().to_string();
            continue;
        }
        if section.is_empty() {
            top = top.or_else(|| toml_str(line, "model"));
            profile = profile.or_else(|| toml_str(line, "profile"));
        } else if let Some(name) = section.strip_prefix("profiles.") {
            if let Some(m) = toml_str(line, "model") {
                profiles.insert(name.trim_matches('"').to_string(), m);
            }
        }
    }
    profile.and_then(|p| profiles.get(&p).cloned()).or(top)
}

/// Antigravity 设置里的模型：显示名换成 id 写法；本来就是 id 的原样返回。
pub fn agy_model(json: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let name = v.get("model")?.as_str()?.trim();
    if name.is_empty() {
        return None;
    }
    Some(slug(name))
}

/// `Gemini 4 Neon (Medium)` → `gemini-4-neon-medium`；`Claude Opus 5.5 (Low)` → `claude-opus-5-5-low`。
fn slug(name: &str) -> String {
    let mut out = String::new();
    for ch in name.chars() {
        if ch.is_alphanumeric() {
            out.extend(ch.to_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_top_level_and_profile() {
        let t = "# 注释\nmodel = \"gpt-6-sol\" # 默认\napproval_policy = \"never\"\n\n[mcp_servers.x]\nmodel = \"不算\"\n";
        assert_eq!(codex_model(t).as_deref(), Some("gpt-6-sol"));
        let t = "model = \"gpt-6-sol\"\nprofile = \"fast\"\n[profiles.fast]\nmodel = \"gpt-6-mini\"\n";
        assert_eq!(codex_model(t).as_deref(), Some("gpt-6-mini"));
        let t = "profile = \"none\"\n[profiles.fast]\nmodel = 'gpt-6-mini'\n";
        assert_eq!(codex_model(t), None, "profile 没写模型、顶层也没有");
        assert_eq!(codex_model("modelx = \"a\"\n"), None);
    }

    #[test]
    fn agy_display_name_to_id() {
        assert_eq!(agy_model(r#"{"model":"Gemini 4 Neon (Medium)"}"#).as_deref(), Some("gemini-4-neon-medium"));
        assert_eq!(agy_model(r#"{"model":"Claude Opus 5.5 (Low)"}"#).as_deref(), Some("claude-opus-5-5-low"));
        assert_eq!(agy_model(r#"{"model":"gemini-4-carbon-low"}"#).as_deref(), Some("gemini-4-carbon-low"));
        assert_eq!(agy_model(r#"{"theme":"dark"}"#), None);
        assert_eq!(agy_model(r#"{"model":""}"#), None);
    }

    #[test]
    fn claude_and_missing_files_are_none() {
        let _home = crate::test_support::test_home();
        assert_eq!(default_model(Engine::Claude), None);
        assert_eq!(default_model(Engine::Codex), None);
        assert_eq!(default_model(Engine::Agy), None);
        assert_eq!(default_model(Engine::Dsh), None);
    }
}
