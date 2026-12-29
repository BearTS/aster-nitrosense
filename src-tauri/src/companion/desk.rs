//! All a phone can see and ask for. The server only knows this trait, so what is not here can't be reached from a phone.

use serde::Serialize;
use std::future::Future;
use std::sync::Arc;

/// A game as a phone sees it. `Game` itself holds folders and launch commands and never leaves the PC.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PhoneGame {
    pub id: String,
    pub name: String,
    pub source: String,
    pub installed: bool,
    pub can_install: bool,
    pub size_bytes: Option<u64>,
    pub playtime_minutes: u64,
}

#[derive(Clone, Serialize)]
pub(super) struct PhoneGamePage {
    #[serde(flatten)]
    pub game: PhoneGame,
    pub description: Option<String>,
}

/// One row of Aster's own transfers, without its error text: that can name folders.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Transfer {
    pub id: String,
    pub state: String,
    pub percent: f32,
    pub downloaded: u64,
    pub total: u64,
    pub error_code: Option<&'static str>,
    pub update: bool,
    pub queue_position: Option<usize>,
    pub phase: Option<&'static str>,
    pub steam_controls: bool,
    pub steam_cancelable: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PhoneInstall {
    pub id: String,
    /// None when the transfer is not one of the library's games.
    pub name: Option<String>,
    pub state: String,
    pub percent: f32,
    pub downloaded: u64,
    pub total: u64,
    pub update: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queue_position: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<&'static str>,
    pub can_pause: bool,
    pub can_resume: bool,
    pub can_cancel: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step { Pause, Resume, Cancel }

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Refused {
    Missing,
    NotAllowed,
    /// Aster tried and could not; the reason stays in its log.
    Failed,
}

pub(super) trait Desk: Clone + Send + Sync + 'static {
    fn library(&self) -> impl Future<Output = Arc<Vec<PhoneGame>>> + Send;
    fn catalog(&self, genre: Option<String>) -> impl Future<Output = Arc<Vec<PhoneGame>>> + Send;
    fn game(&self, id: String) -> impl Future<Output = Option<PhoneGamePage>> + Send;
    fn art(&self, id: String) -> impl Future<Output = Option<(Vec<u8>, &'static str)>> + Send;
    fn installs(&self) -> impl Future<Output = Vec<PhoneInstall>> + Send;
    /// None for a transfer the phone must not see.
    fn row(&self, transfer: Transfer) -> impl Future<Output = Option<PhoneInstall>> + Send;
    fn install(&self, id: String) -> impl Future<Output = Result<(), Refused>> + Send;
    fn step(&self, id: String, step: Step) -> impl Future<Output = Result<(), Refused>> + Send;
    /// Tells the pairing dialog that its digits changed, or that a phone is in.
    fn pairing_changed(&self, code: Option<String>);
}
