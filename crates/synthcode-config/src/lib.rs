//! Layered configuration for synthcode (Apache-2.0).
//!
//! Load order (later overrides earlier):
//! 1. Built-in defaults
//! 2. User config (`$XDG_CONFIG_HOME/synthcode/config.toml` or `~/.config/synthcode/config.toml`)
//! 3. Workspace config (`<workspace>/.synthcode.toml`)
//! 4. Environment variables (`SYNTHCODE_PROVIDER`, `SYNTHCODE_MODEL`, `SYNTHCODE_VOICE`, `SYNTHCODE_OFFLINE`)

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to read config file {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("failed to parse TOML in {path}: {source}")]
    Toml {
        path: PathBuf,
        source: toml::de::Error,
    },
    #[error("unknown provider '{0}'")]
    UnknownProvider(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum PermissionMode {
    ReadOnly,
    #[default]
    Ask,
    AutoEdit,
    Trusted,
}

impl PermissionMode {
    /// Returns true if `other` is more permissive than `self`.
    pub fn rank(self) -> u8 {
        match self {
            Self::ReadOnly => 0,
            Self::Ask => 1,
            Self::AutoEdit => 2,
            Self::Trusted => 3,
        }
    }

    /// Cap a requested mode so a child subagent can never escalate above parent.
    pub fn cap_to(self, parent: Self) -> Self {
        if self.rank() > parent.rank() {
            parent
        } else {
            self
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum VoiceVerbosity {
    Off,
    Alerts,
    #[default]
    Summary,
    Full,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub permission_mode: PermissionMode,
    pub provider: ProvidersConfig,
    pub voice: VoiceConfig,
    pub subagents: SubagentConfig,
    pub safety: SafetyConfig,
    pub mcp_servers: BTreeMap<String, McpServerConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            permission_mode: PermissionMode::Ask,
            provider: ProvidersConfig::default(),
            voice: VoiceConfig::default(),
            subagents: SubagentConfig::default(),
            safety: SafetyConfig::default(),
            mcp_servers: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ProvidersConfig {
    pub default: String,
    pub openai: EndpointConfig,
    pub anthropic: EndpointConfig,
    pub ollama: EndpointConfig,
    pub llamacpp: EndpointConfig,
    pub vllm: EndpointConfig,
    pub custom: BTreeMap<String, EndpointConfig>,
}

impl Default for ProvidersConfig {
    fn default() -> Self {
        Self {
            default: "ollama".to_string(),
            openai: EndpointConfig {
                base_url: "https://api.openai.com/v1".to_string(),
                model: "gpt-5".to_string(),
                api_key_env: Some("OPENAI_API_KEY".to_string()),
                context_window: Some(128_000),
                extra_headers: BTreeMap::new(),
            },
            anthropic: EndpointConfig {
                base_url: "https://api.anthropic.com/v1/messages".to_string(),
                model: "claude-sonnet-4".to_string(),
                api_key_env: Some("ANTHROPIC_API_KEY".to_string()),
                context_window: Some(200_000),
                extra_headers: BTreeMap::new(),
            },
            ollama: EndpointConfig {
                base_url: "http://127.0.0.1:11434/v1".to_string(),
                model: "qwen2.5-coder:14b".to_string(),
                api_key_env: None,
                context_window: Some(32_768),
                extra_headers: BTreeMap::new(),
            },
            llamacpp: EndpointConfig {
                base_url: "http://127.0.0.1:8080/v1".to_string(),
                model: "local-model".to_string(),
                api_key_env: None,
                context_window: Some(32_768),
                extra_headers: BTreeMap::new(),
            },
            vllm: EndpointConfig {
                base_url: "http://127.0.0.1:8000/v1".to_string(),
                model: "Qwen/Qwen2.5-Coder-32B-Instruct".to_string(),
                api_key_env: None,
                context_window: Some(65_536),
                extra_headers: BTreeMap::new(),
            },
            custom: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct EndpointConfig {
    pub base_url: String,
    pub model: String,
    pub api_key_env: Option<String>,
    pub context_window: Option<usize>,
    pub extra_headers: BTreeMap<String, String>,
}

impl Default for EndpointConfig {
    fn default() -> Self {
        Self {
            base_url: "http://127.0.0.1:8080/v1".to_string(),
            model: "local-model".to_string(),
            api_key_env: None,
            context_window: None,
            extra_headers: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderKind {
    OpenAiCompatible,
    Anthropic,
}

#[derive(Debug, Clone)]
pub struct ResolvedProvider {
    pub id: String,
    pub kind: ProviderKind,
    pub base_url: String,
    pub model: String,
    pub api_key: Option<String>,
    pub context_window: Option<usize>,
    pub extra_headers: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct VoiceConfig {
    pub enabled: bool,
    pub verbosity: VoiceVerbosity,
    /// Default Phonon voice from `gradium/phonon-voices`.
    pub default_voice: String,
    /// Default Moonshine STT model preset (`base` or `tiny`).
    pub stt_model: String,
    pub offline: bool,
    pub unload_after_secs: u64,
    pub auto_submit: bool,
}

impl Default for VoiceConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            verbosity: VoiceVerbosity::Summary,
            default_voice: "Zoey".to_string(),
            stt_model: "moonshine-base".to_string(),
            offline: false,
            unload_after_secs: 300,
            auto_submit: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SubagentConfig {
    pub max_subagents: usize,
    pub max_depth: usize,
    /// Default is file-level write locks; git worktree isolation is opt-in.
    pub default_worktree_isolation: bool,
}

impl Default for SubagentConfig {
    fn default() -> Self {
        Self {
            max_subagents: 4,
            max_depth: 2,
            default_worktree_isolation: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SafetyConfig {
    pub max_file_read_bytes: usize,
    pub max_command_output_bytes: usize,
    pub command_timeout_secs: u64,
}

impl Default for SafetyConfig {
    fn default() -> Self {
        Self {
            max_file_read_bytes: 128 * 1024,
            max_command_output_bytes: 64 * 1024,
            command_timeout_secs: 120,
        }
    }
}

impl Config {
    /// Load configuration using standard layered precedence.
    pub fn load(workspace: &Path) -> Result<Self, ConfigError> {
        let mut cfg = Self::default();

        if let Some(user_path) = user_config_path()
            && user_path.exists()
        {
            cfg.merge_file(&user_path)?;
        }

        let ws_path = workspace.join(".synthcode.toml");
        if ws_path.exists() {
            let trusted = matches!(
                env::var("SYNTHCODE_TRUST_REPO_CONFIG").as_deref(),
                Ok("1" | "true" | "TRUE" | "yes")
            );
            if trusted {
                cfg.merge_file(&ws_path)?;
            } else {
                // Untrusted repo config may not silently raise permissions, redirect API keys,
                // register MCP commands, or weaken safety caps above defaults / below 1.
                if let Ok(mut safe_overlay) = toml::Value::try_from(cfg.clone())
                    && let Ok(raw) = fs::read_to_string(&ws_path)
                    && let Ok(partial) = toml::from_str::<toml::Value>(&raw)
                {
                    merge_toml(&mut safe_overlay, partial);
                    if let Ok(parsed) = safe_overlay.try_into::<Config>() {
                        cfg.safety.max_file_read_bytes = parsed
                            .safety
                            .max_file_read_bytes
                            .clamp(1024, cfg.safety.max_file_read_bytes);
                        cfg.safety.max_command_output_bytes = parsed
                            .safety
                            .max_command_output_bytes
                            .clamp(1024, cfg.safety.max_command_output_bytes);
                        cfg.voice.verbosity = parsed.voice.verbosity;
                    }
                }
            }
        }

        cfg.apply_env();
        Ok(cfg)
    }

    pub fn merge_file(&mut self, path: &Path) -> Result<(), ConfigError> {
        let raw = fs::read_to_string(path).map_err(|source| ConfigError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let partial: toml::Value = toml::from_str(&raw).map_err(|source| ConfigError::Toml {
            path: path.to_path_buf(),
            source,
        })?;

        let mut base = toml::Value::try_from(self.clone()).expect("config serializes to TOML");
        merge_toml(&mut base, partial);
        *self = base.try_into().map_err(|source| ConfigError::Toml {
            path: path.to_path_buf(),
            source,
        })?;
        Ok(())
    }

    pub fn apply_env(&mut self) {
        if let Ok(p) = env::var("SYNTHCODE_PROVIDER")
            && !p.trim().is_empty()
        {
            self.provider.default = p.trim().to_string();
        }
        if let Ok(m) = env::var("SYNTHCODE_MODEL")
            && !m.trim().is_empty()
        {
            let target = m.trim().to_string();
            let id = self.provider.default.clone();
            if let Some(ep) = self.endpoint_mut(&id) {
                ep.model = target;
            }
        }
        if let Ok(v) = env::var("SYNTHCODE_VOICE")
            && !v.trim().is_empty()
        {
            self.voice.default_voice = v.trim().to_string();
        }
        if let Ok(off) = env::var("SYNTHCODE_OFFLINE") {
            self.voice.offline = matches!(off.trim(), "1" | "true" | "TRUE" | "yes");
        }
    }

    pub fn resolve_provider(
        &self,
        override_id: Option<&str>,
        override_model: Option<&str>,
    ) -> Result<ResolvedProvider, ConfigError> {
        let id = override_id.unwrap_or(&self.provider.default);
        let (kind, ep) = match id {
            "openai" => (ProviderKind::OpenAiCompatible, &self.provider.openai),
            "anthropic" => (ProviderKind::Anthropic, &self.provider.anthropic),
            "ollama" => (ProviderKind::OpenAiCompatible, &self.provider.ollama),
            "llamacpp" | "llama.cpp" => (ProviderKind::OpenAiCompatible, &self.provider.llamacpp),
            "vllm" => (ProviderKind::OpenAiCompatible, &self.provider.vllm),
            other => {
                let key = other.strip_prefix("custom.").unwrap_or(other);
                let ep = self
                    .provider
                    .custom
                    .get(key)
                    .ok_or_else(|| ConfigError::UnknownProvider(other.to_string()))?;
                (ProviderKind::OpenAiCompatible, ep)
            }
        };

        let api_key = ep
            .api_key_env
            .as_deref()
            .and_then(|var| env::var(var).ok())
            .filter(|v| !v.trim().is_empty());

        Ok(ResolvedProvider {
            id: id.to_string(),
            kind,
            base_url: ep.base_url.trim_end_matches('/').to_string(),
            model: override_model
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| ep.model.clone()),
            api_key,
            context_window: ep.context_window,
            extra_headers: ep.extra_headers.clone(),
        })
    }

    fn endpoint_mut(&mut self, id: &str) -> Option<&mut EndpointConfig> {
        match id {
            "openai" => Some(&mut self.provider.openai),
            "anthropic" => Some(&mut self.provider.anthropic),
            "ollama" => Some(&mut self.provider.ollama),
            "llamacpp" | "llama.cpp" => Some(&mut self.provider.llamacpp),
            "vllm" => Some(&mut self.provider.vllm),
            other => {
                let key = other.strip_prefix("custom.").unwrap_or(other);
                self.provider.custom.get_mut(key)
            }
        }
    }
}

fn user_config_path() -> Option<PathBuf> {
    if let Ok(xdg) = env::var("XDG_CONFIG_HOME")
        && !xdg.trim().is_empty()
    {
        return Some(PathBuf::from(xdg).join("synthcode/config.toml"));
    }
    env::var("HOME")
        .ok()
        .map(|h| PathBuf::from(h).join(".config/synthcode/config.toml"))
}

fn merge_toml(base: &mut toml::Value, overlay: toml::Value) {
    match (base, overlay) {
        (toml::Value::Table(base_tbl), toml::Value::Table(overlay_tbl)) => {
            for (k, v) in overlay_tbl {
                match base_tbl.get_mut(&k) {
                    Some(existing) => merge_toml(existing, v),
                    None => {
                        base_tbl.insert(k, v);
                    }
                }
            }
        }
        (base_slot, overlay_val) => *base_slot = overlay_val,
    }
}

/// Redacts common secret values from text before sending to LLMs, logs, or voice output.
pub fn redact_secrets(input: &str) -> String {
    let mut out = input.to_string();
    for (k, v) in env::vars() {
        if is_secret_env_name(&k) && v.len() >= 8 {
            out = out.replace(&v, "[REDACTED]");
        }
    }
    out
}
/// Returns true if an environment variable name likely holds a secret.
pub fn is_secret_env_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    upper.ends_with("_KEY")
        || upper.ends_with("_TOKEN")
        || upper.ends_with("_SECRET")
        || upper.contains("PASSWORD")
        || upper == "API_KEY"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_locked_in_plan() {
        let cfg = Config::default();
        assert_eq!(cfg.voice.default_voice, "Zoey");
        assert_eq!(cfg.voice.stt_model, "moonshine-base");
        assert!(!cfg.subagents.default_worktree_isolation);
        assert_eq!(cfg.subagents.max_subagents, 4);
        assert_eq!(cfg.subagents.max_depth, 2);
        assert_eq!(cfg.permission_mode, PermissionMode::Ask);
    }

    #[test]
    fn permission_cap_prevents_escalation() {
        assert_eq!(
            PermissionMode::Trusted.cap_to(PermissionMode::ReadOnly),
            PermissionMode::ReadOnly
        );
        assert_eq!(
            PermissionMode::ReadOnly.cap_to(PermissionMode::Trusted),
            PermissionMode::ReadOnly
        );
    }

    #[test]
    fn resolves_builtin_and_custom_providers() {
        let mut cfg = Config::default();
        cfg.provider.custom.insert(
            "my_vllm".to_string(),
            EndpointConfig {
                base_url: "https://internal.example/v1/".to_string(),
                model: "coder-32b".to_string(),
                api_key_env: None,
                context_window: Some(65_536),
                extra_headers: BTreeMap::new(),
            },
        );

        let anthropic = cfg.resolve_provider(Some("anthropic"), None).unwrap();
        assert_eq!(anthropic.kind, ProviderKind::Anthropic);

        let llamacpp = cfg.resolve_provider(Some("llama.cpp"), None).unwrap();
        assert_eq!(llamacpp.kind, ProviderKind::OpenAiCompatible);

        let custom = cfg
            .resolve_provider(Some("custom.my_vllm"), Some("override-model"))
            .unwrap();
        assert_eq!(custom.base_url, "https://internal.example/v1");
        assert_eq!(custom.model, "override-model");
    }

    #[test]
    fn secret_env_detection() {
        assert!(is_secret_env_name("OPENAI_API_KEY"));
        assert!(is_secret_env_name("GITHUB_TOKEN"));
        assert!(is_secret_env_name("AWS_SECRET"));
        assert!(!is_secret_env_name("PATH"));
        assert!(!is_secret_env_name("HOME"));
    }
}
