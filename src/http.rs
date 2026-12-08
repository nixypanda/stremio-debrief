use std::sync::Arc;

use axum::Router;

use crate::backend::DownloadBackend;
use crate::config::Token;
use crate::core::stremio::{ContentRef, PlayDescriptor};
use crate::core::torrent::InfoHash;
use crate::service::Debrief;

#[derive(Clone, Debug)]
pub struct TokenPath(Token);

#[derive(Clone, Debug)]
pub struct ContentPath(ContentRef);

#[derive(Clone, Debug)]
pub struct PlayPath(PlayDescriptor);

#[derive(Clone, Debug)]
pub struct RangeHeader(Option<String>);

#[derive(Clone, Debug)]
pub struct TorrentPath(InfoHash);

pub fn router<B: DownloadBackend + 'static>(debrief: Arc<Debrief<B>>) -> Router {
    todo!()
}
