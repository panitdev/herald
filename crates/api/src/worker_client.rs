use async_trait::async_trait;
use bytes::Bytes;
use serde::Deserialize;
#[cfg(test)]
use std::{collections::HashMap, sync::Mutex};
use std::{collections::HashSet, sync::Arc};

use crate::error::AppError;

#[derive(Debug, Clone, Deserialize)]
pub struct UnprocessedItem {
    pub key: String,
    #[serde(default)]
    pub metadata: StagedMetadata,
}

impl UnprocessedItem {
    /// The envelope recipient the worker recorded when it staged this object,
    /// if any.
    pub fn envelope_to(&self) -> Option<&str> {
        self.metadata.to.as_deref()
    }
}

/// The object's R2 custom metadata, as the worker stages it.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct StagedMetadata {
    /// The SMTP envelope recipient (`message.to`) the worker received the
    /// message for.
    #[serde(default)]
    pub to: Option<String>,
    /// The hex SHA-256 of the token of the worker that staged the object: the
    /// staging receiver's `inbound_token_hash`. Absent on objects staged
    /// before workers marked them.
    #[serde(default)]
    pub receiver: Option<String>,
}

/// Drop staged objects that another receiver's worker staged.
///
/// Each receiver's worker must stage into its own bucket. If two ever share
/// one, a receiver would otherwise replay the other's mail as its own and fail
/// it (no address in its directory). `foreign` holds the current token hashes
/// of every *other* receiver. Unmarked objects, and objects marked with a
/// token no receiver holds now (e.g. rotated away), are kept: as far as Herald
/// can tell they are this worker's. Returns the kept items and the number
/// dropped.
pub fn retain_own(
    items: Vec<UnprocessedItem>,
    foreign: &HashSet<&str>,
) -> (Vec<UnprocessedItem>, usize) {
    let total = items.len();
    let own: Vec<_> = items
        .into_iter()
        .filter(|item| {
            item.metadata
                .receiver
                .as_deref()
                .is_none_or(|marker| !foreign.contains(marker))
        })
        .collect();
    let dropped = total - own.len();
    (own, dropped)
}

#[async_trait]
pub trait InboundWorkerClient: Send + Sync {
    async fn list_unprocessed(&self) -> Result<Vec<UnprocessedItem>, AppError>;
    async fn get_unprocessed(&self, key: &str) -> Result<Bytes, AppError>;
    async fn delete_unprocessed(&self, key: &str) -> Result<(), AppError>;
}

/// Where a receiver stages mail it could not hand to herald directly, and the
/// credential herald uses to drain that staging area.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WorkerEndpoint {
    pub url: String,
    pub token: String,
}

/// Builds a staging client per receiver. Receivers are registrable units now,
/// so there is no single worker to hold in `AppState` any more.
pub trait InboundWorkerFactory: Send + Sync {
    fn client_for(&self, endpoint: &WorkerEndpoint) -> Arc<dyn InboundWorkerClient>;
}

pub struct HttpWorkerFactory {
    http: reqwest::Client,
}

impl HttpWorkerFactory {
    pub fn new(http: reqwest::Client) -> Self {
        Self { http }
    }
}

impl InboundWorkerFactory for HttpWorkerFactory {
    fn client_for(&self, endpoint: &WorkerEndpoint) -> Arc<dyn InboundWorkerClient> {
        Arc::new(HttpWorkerClient::new(
            self.http.clone(),
            endpoint.url.clone(),
            endpoint.token.clone(),
        ))
    }
}

pub struct HttpWorkerClient {
    http: reqwest::Client,
    worker_url: String,
    token: String,
}

impl HttpWorkerClient {
    pub fn new(http: reqwest::Client, worker_url: String, token: String) -> Self {
        Self {
            http,
            worker_url,
            token,
        }
    }
}

#[async_trait]
impl InboundWorkerClient for HttpWorkerClient {
    async fn list_unprocessed(&self) -> Result<Vec<UnprocessedItem>, AppError> {
        let items = self
            .http
            .get(format!("{}/internal/unprocessed", self.worker_url))
            .bearer_auth(&self.token)
            .send()
            .await?
            .error_for_status()?
            .json::<Vec<UnprocessedItem>>()
            .await?;
        Ok(items)
    }

    async fn get_unprocessed(&self, key: &str) -> Result<Bytes, AppError> {
        let bytes = self
            .http
            .get(format!("{}/internal/unprocessed/{}", self.worker_url, key))
            .bearer_auth(&self.token)
            .send()
            .await?
            .error_for_status()?
            .bytes()
            .await?;
        Ok(bytes)
    }

    async fn delete_unprocessed(&self, key: &str) -> Result<(), AppError> {
        self.http
            .delete(format!("{}/internal/unprocessed/{}", self.worker_url, key))
            .bearer_auth(&self.token)
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }
}

#[cfg(test)]
type StagedObject = (Bytes, StagedMetadata);

/// In-memory mock for use in tests.
#[cfg(test)]
pub struct MockWorkerClient {
    /// Staged objects by key: raw bytes and R2 custom metadata.
    items: Mutex<HashMap<String, StagedObject>>,
}

#[cfg(test)]
impl MockWorkerClient {
    pub fn new() -> Self {
        Self {
            items: Mutex::new(HashMap::new()),
        }
    }

    /// Stage an object without metadata, as an object with no recorded
    /// envelope recipient.
    pub fn seed(&self, key: impl Into<String>, raw: impl Into<Bytes>) {
        self.items
            .lock()
            .unwrap()
            .insert(key.into(), (raw.into(), StagedMetadata::default()));
    }

    /// Stage an object as the worker does, recording the envelope recipient.
    pub fn seed_for(&self, key: impl Into<String>, raw: impl Into<Bytes>, envelope_to: &str) {
        let metadata = StagedMetadata {
            to: Some(envelope_to.to_owned()),
            receiver: None,
        };
        self.items
            .lock()
            .unwrap()
            .insert(key.into(), (raw.into(), metadata));
    }

    /// Seed an object marked as staged by the receiver whose token hashes to
    /// `receiver`.
    pub fn seed_marked(
        &self,
        key: impl Into<String>,
        raw: impl Into<Bytes>,
        receiver: impl Into<String>,
    ) {
        let metadata = StagedMetadata {
            to: None,
            receiver: Some(receiver.into()),
        };
        self.items
            .lock()
            .unwrap()
            .insert(key.into(), (raw.into(), metadata));
    }
}

#[cfg(test)]
#[async_trait]
impl InboundWorkerClient for MockWorkerClient {
    async fn list_unprocessed(&self) -> Result<Vec<UnprocessedItem>, AppError> {
        let items = self
            .items
            .lock()
            .unwrap()
            .iter()
            .map(|(key, (_, metadata))| UnprocessedItem {
                key: key.clone(),
                metadata: metadata.clone(),
            })
            .collect();
        Ok(items)
    }

    async fn get_unprocessed(&self, key: &str) -> Result<Bytes, AppError> {
        self.items
            .lock()
            .unwrap()
            .get(key)
            .map(|(raw, _)| raw.clone())
            .ok_or(AppError::NotFound)
    }

    async fn delete_unprocessed(&self, key: &str) -> Result<(), AppError> {
        self.items.lock().unwrap().remove(key);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn mock_client_lifecycle() {
        let client = MockWorkerClient::new();
        client.seed("inbound/test-1.eml", b"raw mime 1".as_ref());
        client.seed("inbound/test-2.eml", b"raw mime 2".as_ref());

        let listed = client.list_unprocessed().await.unwrap();
        assert_eq!(listed.len(), 2);

        let raw = client.get_unprocessed("inbound/test-1.eml").await.unwrap();
        assert_eq!(raw.as_ref(), b"raw mime 1");

        client
            .delete_unprocessed("inbound/test-1.eml")
            .await
            .unwrap();
        let listed = client.list_unprocessed().await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].key, "inbound/test-2.eml");

        let missing = client.get_unprocessed("inbound/test-1.eml").await;
        assert!(matches!(missing, Err(AppError::NotFound)));
    }

    #[test]
    fn parses_the_worker_listing_with_and_without_a_marker() {
        let items: Vec<UnprocessedItem> = serde_json::from_str(
            r#"[{"key":"inbound/a.eml","size":3,"uploadedAt":"x","metadata":{"to":"b@x.test","receiver":"aa"}},
                {"key":"inbound/b.eml","size":3,"uploadedAt":"x","metadata":{}},
                {"key":"inbound/c.eml"}]"#,
        )
        .unwrap();
        let markers: Vec<_> = items
            .iter()
            .map(|i| i.metadata.receiver.as_deref())
            .collect();
        assert_eq!(markers, [Some("aa"), None, None]);
    }

    #[test]
    fn retain_own_drops_only_objects_marked_by_another_receiver() {
        let item = |key: &str, receiver: Option<&str>| UnprocessedItem {
            key: key.into(),
            metadata: StagedMetadata {
                to: None,
                receiver: receiver.map(Into::into),
            },
        };
        let foreign = HashSet::from(["other"]);
        let (own, dropped) = retain_own(
            vec![
                item("mine", Some("mine-hash")),
                item("legacy", None),
                item("rotated", Some("no-longer-held")),
                item("theirs", Some("other")),
            ],
            &foreign,
        );
        assert_eq!(dropped, 1);
        let keys: Vec<_> = own.iter().map(|i| i.key.as_str()).collect();
        assert_eq!(keys, ["mine", "legacy", "rotated"]);
    }

    #[test]
    fn marker_is_the_receiver_token_hash() {
        // The worker's test pins the same digest for the same token.
        assert_eq!(
            crate::receivers::hash_token("test-secret"),
            "9caf06bb4436cdbfa20af9121a626bc1093c4f54b31c0fa937957856135345b6"
        );
    }
}
