use axum::extract::FromRef;
use std::sync::Arc;

use crate::{
    blob_store::BlobStore, config::Config, db::DbPool, domains::PyratiteAccess, ids::IdGen,
    realtime::RealtimeHub, worker_client::InboundWorkerFactory,
};

#[derive(Clone)]
pub struct AppState {
    pub db: DbPool,
    pub config: Config,
    pub ids: IdGen,
    pub http: reqwest::Client,
    pub blob_store: Arc<dyn BlobStore>,
    /// Builds a staging client per receiver — each registered receiver has its
    /// own endpoint and credential.
    pub workers: Arc<dyn InboundWorkerFactory>,
    pub realtime: RealtimeHub,
    /// Pyratite session/identity provider (remote — talks to `pyratite-server` over HTTP).
    pub auth: Arc<dyn pyratite::AuthProvider>,
    /// Pyratite directory and domain reads, in whichever mode Pyratite runs.
    pub pyratite: PyratiteAccess,
}

impl AppState {
    pub fn next_id(&self) -> i64 {
        self.ids.next()
    }
}

impl AsRef<Arc<dyn pyratite::AuthProvider>> for AppState {
    fn as_ref(&self) -> &Arc<dyn pyratite::AuthProvider> {
        &self.auth
    }
}

impl FromRef<AppState> for DbPool {
    fn from_ref(s: &AppState) -> Self {
        s.db.clone()
    }
}

impl FromRef<AppState> for Config {
    fn from_ref(s: &AppState) -> Self {
        s.config.clone()
    }
}
