//! Shared command/event protocol between `synthcode-core` and all frontends
//! (CLI, TUI, WebUI, GPUI desktop GUI). Apache-2.0.

use serde::{Deserialize, Serialize};
use std::sync::mpsc::{self, Receiver, Sender};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    ReadOnly,
    Ask,
    AutoEdit,
    Trusted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum ApprovalDecision {
    AllowOnce,
    AllowSession,
    Deny { reason: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UndoScope {
    LastEdit,
    LastTurn,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum HarnessCommand {
    SubmitPrompt {
        text: String,
        #[serde(default)]
        attachments: Vec<String>,
        mode: Option<Mode>,
    },
    ApproveToolCall {
        call_id: String,
        decision: ApprovalDecision,
    },
    CancelTurn,
    Undo {
        scope: UndoScope,
    },
    SetMode {
        mode: Mode,
    },
    SetProvider {
        provider_id: String,
        model: Option<String>,
        /// Optional inline API key. When set, takes precedence over env vars for this session.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        api_key: Option<String>,
    },
    StopSubagent {
        subagent_id: String,
    },
    SetVoice {
        enabled: bool,
        voice_id: Option<String>,
        muted: bool,
        rate: Option<f32>,
    },
    SelectVoice {
        voice_id: String,
    },
    DownloadVoice {
        voice_id: String,
    },
    SpeakText {
        text: String,
    },
    StopSpeech,
    StartListening,
    StopListening,
    LoadSession {
        session_id: String,
    },
    NewSession,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VoiceStatus {
    Idle,
    Downloading,
    Synthesizing,
    Speaking,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SttStatus {
    Idle,
    Downloading,
    Listening,
    Transcribing,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TurnStats {
    pub prompt_tokens: usize,
    pub completion_tokens: usize,
    pub tool_calls: usize,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionEntryPayload {
    pub timestamp_secs: u64,
    pub kind: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum HarnessEvent {
    TurnStarted {
        turn_id: u64,
    },
    TokenDelta {
        turn_id: u64,
        text: String,
    },
    ToolRequested {
        call_id: String,
        tool: String,
        summary: String,
        diff_preview: Option<String>,
    },
    ToolCompleted {
        call_id: String,
        ok: bool,
        output_summary: String,
        changed_files: Vec<String>,
    },
    SubagentEvent {
        subagent_id: String,
        role: String,
        status: String,
        summary: String,
        touched_files: Vec<String>,
    },
    DiffUpdated {
        path: String,
        unified_diff: String,
    },
    ApprovalRequired {
        call_id: String,
        reason: String,
        preview: String,
    },
    VoiceState {
        status: VoiceStatus,
        voice_id: Option<String>,
        progress: Option<f32>,
    },
    SttState {
        status: SttStatus,
        partial_text: Option<String>,
        final_text: Option<String>,
    },
    AudioChunk {
        seq: u64,
        sample_rate: u32,
        pcm_i16: Vec<i16>,
    },
    TurnFinished {
        turn_id: u64,
        summary: String,
        stats: TurnStats,
    },
    SessionLoaded {
        session_id: String,
        entries: Vec<SessionEntryPayload>,
    },
    ModeChanged {
        mode: Mode,
    },
    ProviderChanged {
        provider_id: String,
        model: String,
        /// Whether an API key is present for this provider (never exposes the key itself).
        /// `Some(true)` = key present, `Some(false)` = no key, `None` = unknown (local provider).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        has_api_key: Option<bool>,
    },
    Error {
        code: String,
        message: String,
        recoverable: bool,
    },
}

/// Bidirectional in-process channel pair connecting core and a frontend shell.
pub struct FrontendHandle {
    pub cmd_tx: Sender<HarnessCommand>,
    pub event_rx: Receiver<HarnessEvent>,
}

pub struct CoreHandle {
    pub cmd_rx: Receiver<HarnessCommand>,
    pub event_tx: Sender<HarnessEvent>,
}

pub fn in_proc_channel() -> (FrontendHandle, CoreHandle) {
    let (cmd_tx, cmd_rx) = mpsc::channel();
    let (event_tx, event_rx) = mpsc::channel();
    (
        FrontendHandle { cmd_tx, event_rx },
        CoreHandle { cmd_rx, event_tx },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_and_event_json_roundtrip() {
        let cmd = HarnessCommand::SubmitPrompt {
            text: "fix bug".into(),
            attachments: vec!["src/lib.rs".into()],
            mode: Some(Mode::AutoEdit),
        };
        let raw = serde_json::to_string(&cmd).unwrap();
        let parsed: HarnessCommand = serde_json::from_str(&raw).unwrap();
        assert!(matches!(parsed, HarnessCommand::SubmitPrompt { .. }));

        let evt = HarnessEvent::SubagentEvent {
            subagent_id: "sub-1".into(),
            role: "explorer".into(),
            status: "running".into(),
            summary: "scanning src/".into(),
            touched_files: vec![],
        };
        let raw_evt = serde_json::to_string(&evt).unwrap();
        let parsed_evt: HarnessEvent = serde_json::from_str(&raw_evt).unwrap();
        assert!(matches!(parsed_evt, HarnessEvent::SubagentEvent { .. }));
    }

    #[test]
    fn session_loaded_event_json_roundtrip() {
        let evt = HarnessEvent::SessionLoaded {
            session_id: "session-123".into(),
            entries: vec![SessionEntryPayload {
                timestamp_secs: 1_700_000_000,
                kind: "user".into(),
                text: "hello".into(),
            }],
        };
        let raw = serde_json::to_string(&evt).unwrap();
        let parsed: HarnessEvent = serde_json::from_str(&raw).unwrap();
        match parsed {
            HarnessEvent::SessionLoaded { session_id, entries } => {
                assert_eq!(session_id, "session-123");
                assert_eq!(
                    entries,
                    vec![SessionEntryPayload {
                        timestamp_secs: 1_700_000_000,
                        kind: "user".into(),
                        text: "hello".into(),
                    }]
                );
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[test]
    fn mode_changed_event_json_roundtrip() {
        let evt = HarnessEvent::ModeChanged {
            mode: Mode::AutoEdit,
        };
        let raw = serde_json::to_string(&evt).unwrap();
        let parsed: HarnessEvent = serde_json::from_str(&raw).unwrap();
        match parsed {
            HarnessEvent::ModeChanged { mode } => assert_eq!(mode, Mode::AutoEdit),
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[test]
    fn provider_changed_event_json_roundtrip() {
        let evt = HarnessEvent::ProviderChanged {
            provider_id: "openai".into(),
            model: "gpt-5".into(),
            has_api_key: Some(true),
        };
        let raw = serde_json::to_string(&evt).unwrap();
        let parsed: HarnessEvent = serde_json::from_str(&raw).unwrap();
        match parsed {
            HarnessEvent::ProviderChanged { provider_id, model, has_api_key } => {
                assert_eq!(provider_id, "openai");
                assert_eq!(model, "gpt-5");
                assert_eq!(has_api_key, Some(true));
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[test]
    fn set_provider_command_json_roundtrip() {
        let cmd = HarnessCommand::SetProvider {
            provider_id: "openai".into(),
            model: Some("gpt-5".into()),
            api_key: Some("sk-test".into()),
        };
        let raw = serde_json::to_string(&cmd).unwrap();
        let parsed: HarnessCommand = serde_json::from_str(&raw).unwrap();
        match parsed {
            HarnessCommand::SetProvider { provider_id, model, api_key } => {
                assert_eq!(provider_id, "openai");
                assert_eq!(model.as_deref(), Some("gpt-5"));
                assert_eq!(api_key.as_deref(), Some("sk-test"));
            }
            other => panic!("unexpected cmd: {other:?}"),
        }

        // backward-compat: missing api_key/has_api_key defaults
        let legacy = r#"{"type":"set_provider","provider_id":"ollama","model":null}"#;
        let parsed: HarnessCommand = serde_json::from_str(legacy).unwrap();
        match parsed {
            HarnessCommand::SetProvider { provider_id, model, api_key } => {
                assert_eq!(provider_id, "ollama");
                assert_eq!(model, None);
                assert_eq!(api_key, None);
            }
            other => panic!("unexpected cmd: {other:?}"),
        }
    }

    #[test]
    fn channel_delivers_messages() {
        let (fe, core) = in_proc_channel();
        fe.cmd_tx.send(HarnessCommand::CancelTurn).unwrap();
        assert!(matches!(
            core.cmd_rx.recv().unwrap(),
            HarnessCommand::CancelTurn
        ));
        core.event_tx
            .send(HarnessEvent::TurnStarted { turn_id: 1 })
            .unwrap();
        assert!(matches!(
            fe.event_rx.recv().unwrap(),
            HarnessEvent::TurnStarted { turn_id: 1 }
        ));
    }
}
