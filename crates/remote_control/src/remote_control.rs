mod hub;
mod pairing;
mod server;

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

pub use hub::{ConversationResponse, EntriesUpdate, Hub, IndexedEntry, ListResponse};
pub use pairing::{Pairing, PairingError};
pub use server::RemoteControlServer;

pub const DEFAULT_PORT: u16 = 47321;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ConversationSummary {
    pub id: String,
    pub title: String,
    pub project: String,
    pub status: ConversationStatus,
    pub permission: Option<PermissionPrompt>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConversationStatus {
    Idle,
    Working,
    WaitingForPermission,
    Error,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PermissionPrompt {
    pub request_id: String,
    pub title: String,
    /// The desktop blocks "allow" until the user reviews suspicious Unicode in the command;
    /// the phone must not bypass that review.
    pub allow_blocked: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct EntrySnapshot {
    pub kind: EntryKind,
    pub text: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub thought: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool: Option<ToolSnapshot>,
}

impl EntrySnapshot {
    pub fn placeholder() -> Self {
        Self {
            kind: EntryKind::Other,
            text: String::new(),
            thought: false,
            tool: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    User,
    Assistant,
    Tool,
    Other,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ToolSnapshot {
    pub status: ToolStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<ToolGroup>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    Pending,
    Running,
    WaitingForPermission,
    Completed,
    Failed,
    Rejected,
    Canceled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolGroup {
    Command,
    Read,
    Search,
    Edit,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteAction {
    SendMessage {
        conversation_id: String,
        text: String,
    },
    ResolvePermission {
        conversation_id: String,
        permission_request_id: String,
        allow: bool,
    },
    Stop {
        conversation_id: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActionError {
    NotFound,
    Conflict(String),
    Failed(String),
}

pub type ActionReply = std::result::Result<(), ActionError>;

pub struct ActionRequest {
    pub action: RemoteAction,
    pub reply: std::sync::mpsc::SyncSender<ActionReply>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    pub enabled: bool,
    pub port: u16,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: false,
            port: DEFAULT_PORT,
        }
    }
}

impl Config {
    pub fn path(directory: &Path) -> PathBuf {
        directory.join("config.json")
    }

    pub fn load(directory: &Path) -> Result<Self> {
        let path = Self::path(directory);
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("invalid remote control config at {}", path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error)
                .with_context(|| format!("failed to read remote control config {}", path.display())),
        }
    }

    pub fn save(&self, directory: &Path) -> Result<()> {
        write_atomically(&Self::path(directory), &serde_json::to_vec_pretty(self)?)
    }
}

pub(crate) fn write_atomically(path: &Path, contents: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }
    let temporary_path = path.with_extension("tmp");
    std::fs::write(&temporary_path, contents)
        .with_context(|| format!("failed to write {}", temporary_path.display()))?;
    std::fs::rename(&temporary_path, path)
        .with_context(|| format!("failed to replace {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_round_trips_and_defaults_when_missing() -> Result<()> {
        let directory = std::env::temp_dir().join(format!(
            "remote_control_config_test_{}",
            std::process::id()
        ));
        std::fs::remove_dir_all(&directory).ok();
        assert_eq!(Config::load(&directory)?, Config::default());
        let config = Config {
            enabled: true,
            port: 50000,
        };
        config.save(&directory)?;
        assert_eq!(Config::load(&directory)?, config);
        std::fs::remove_dir_all(&directory).ok();
        Ok(())
    }
}
