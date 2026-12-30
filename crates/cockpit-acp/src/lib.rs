pub mod actor;
pub mod manager;
pub mod process;
pub mod protocol;
pub mod transcript;

pub use actor::{
    AcpCapabilities, AcpConfigUpdate, AcpError, AcpEvent, AcpHandle, AcpNotifyEvent, AcpSnapshot,
    PendingPermissionView, PermissionOptionView, PermissionReply, TokenUsage,
};
pub use manager::{AcpRuntime, AcpSessionLaunch, AcpStartResult, MAX_LIVE_ACP_SESSIONS};
pub use process::{build_acp_command, is_denied_env_key, AcpChildProcess};
pub use protocol::{
    read_bounded_line, redact_sensitive, session_prompt_params, AcpPromptImage, BoundedLine,
    MAX_INCOMING_LINE_BYTES, MAX_PROMPT_IMAGES,
};
pub use transcript::{
    delete_transcript, read_transcript_page, sweep_orphan_transcripts, transcript_path,
    TranscriptEntry, TranscriptPage, TranscriptStore, MAX_TRANSCRIPT_BYTES,
};
