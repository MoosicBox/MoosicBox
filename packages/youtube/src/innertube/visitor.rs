//! Persistence of the `InnerTube` `visitorData` id.
//!
//! `YouTube` identifies an anonymous session by its `visitorData`. A request
//! without one gets a fresh id in `responseContext.visitorData`; the client
//! keeps it for every later request and saves it through a
//! [`VisitorDataStore`], so a restarted server continues the same session
//! instead of starting a new one each time.

use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use thiserror::Error;

/// A `visitorData` store failed.
#[derive(Debug, Error)]
#[error("Visitor data store failed: {0}")]
pub struct VisitorDataStoreError(pub String);

/// Where the client loads and saves its `visitorData`.
#[async_trait]
pub trait VisitorDataStore: Send + Sync {
    /// The saved `visitorData`, if any.
    ///
    /// # Errors
    ///
    /// * If the store can't be read
    async fn load(&self) -> Result<Option<String>, VisitorDataStoreError>;

    /// Saves `visitor_data`.
    ///
    /// # Errors
    ///
    /// * If the store can't be written
    async fn save(&self, visitor_data: &str) -> Result<(), VisitorDataStoreError>;
}

/// A [`VisitorDataStore`] in memory (for tests and short-lived clients).
#[derive(Debug, Clone, Default)]
pub struct MemoryVisitorDataStore {
    value: Arc<Mutex<Option<String>>>,
}

impl MemoryVisitorDataStore {
    /// A store holding `value`.
    #[must_use]
    pub fn new(value: Option<String>) -> Self {
        Self {
            value: Arc::new(Mutex::new(value)),
        }
    }

    /// What the store holds.
    #[must_use]
    pub fn get(&self) -> Option<String> {
        self.value
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

#[async_trait]
impl VisitorDataStore for MemoryVisitorDataStore {
    async fn load(&self) -> Result<Option<String>, VisitorDataStoreError> {
        Ok(self.get())
    }

    async fn save(&self, visitor_data: &str) -> Result<(), VisitorDataStoreError> {
        *self.value.lock().unwrap_or_else(PoisonError::into_inner) = Some(visitor_data.to_string());
        Ok(())
    }
}

/// A [`VisitorDataStore`] in the profile's `youtube_config` row.
#[cfg(feature = "db")]
#[derive(Debug, Clone)]
pub struct LibraryVisitorDataStore {
    db: switchy_database::profiles::LibraryDatabase,
}

#[cfg(feature = "db")]
impl LibraryVisitorDataStore {
    /// A store in `db`.
    #[must_use]
    pub const fn new(db: switchy_database::profiles::LibraryDatabase) -> Self {
        Self { db }
    }
}

#[cfg(feature = "db")]
#[async_trait]
impl VisitorDataStore for LibraryVisitorDataStore {
    async fn load(&self) -> Result<Option<String>, VisitorDataStoreError> {
        crate::db::get_youtube_visitor_data(&self.db)
            .await
            .map_err(|e| VisitorDataStoreError(e.to_string()))
    }

    async fn save(&self, visitor_data: &str) -> Result<(), VisitorDataStoreError> {
        crate::db::save_youtube_visitor_data(&self.db, Some(visitor_data))
            .await
            .map_err(|e| VisitorDataStoreError(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test_log::test(switchy_async::test)]
    async fn the_memory_store_round_trips() {
        let store = MemoryVisitorDataStore::default();
        assert_eq!(store.load().await.unwrap(), None);
        store.save("abc").await.unwrap();
        assert_eq!(store.load().await.unwrap(), Some("abc".into()));
        assert_eq!(
            MemoryVisitorDataStore::new(Some("x".into())).get(),
            Some("x".into())
        );
    }

    #[cfg(feature = "db")]
    #[test_log::test(switchy_async::test)]
    async fn the_library_store_persists_in_youtube_config() {
        let database = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
        moosicbox_schema::migrate_library(&*database).await.unwrap();
        let db: switchy_database::profiles::LibraryDatabase = Arc::new(database).into();
        let store = LibraryVisitorDataStore::new(db.clone());

        assert_eq!(store.load().await.unwrap(), None);
        store.save("CgtGSVhUVVJFLVZJU0lUT1Io").await.unwrap();
        assert_eq!(
            store.load().await.unwrap(),
            Some("CgtGSVhUVVJFLVZJU0lUT1Io".into())
        );
        assert_eq!(
            crate::db::get_youtube_config(&db, None)
                .await
                .unwrap()
                .unwrap()
                .visitor_data
                .as_deref(),
            Some("CgtGSVhUVVJFLVZJU0lUT1Io")
        );

        // Credentials that don't open (sealed with a key the store doesn't
        // have) don't keep the visitor id from loading
        crate::db::save_youtube_cookies(
            &db,
            Some(&crate::secrets::SecretKey::from_bytes([3; 32])),
            None,
            Some(&moosicbox_youtube_models::auth::CookieSource::Netscape {
                contents: "jar".into(),
            }),
        )
        .await
        .unwrap();
        assert!(crate::db::get_youtube_config(&db, None).await.is_err());
        assert_eq!(
            store.load().await.unwrap(),
            Some("CgtGSVhUVVJFLVZJU0lUT1Io".into())
        );
    }

    #[cfg(feature = "db")]
    #[test_log::test(switchy_async::test)]
    async fn the_library_store_reports_database_errors() {
        // No migrations: the table doesn't exist.
        let database = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
        let db: switchy_database::profiles::LibraryDatabase = Arc::new(database).into();
        let store = LibraryVisitorDataStore::new(db);

        assert!(store.load().await.is_err());
        assert!(store.save("x").await.is_err());
    }
}
