//! Purpose-bound Google Connect online grants. Deliberately separate from the generic Vault.
use aes_gcm::{
    aead::{Aead, AeadCore, KeyInit, OsRng, Payload},
    Aes256Gcm, Nonce,
};
use sqlx::{PgPool, SqlitePool};
use uuid::Uuid;

use crate::StorageError;

const KEY_MARKER: &[u8] = b"z8run/google-connect/encryption-key/v1";
const KEY_AAD: &[u8] = b"z8run/google-connect/key/v1\0";
const GRANT_AAD: &[u8] = b"z8run/google-connect/online-grant/v1\0";
const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;
const MAX_TOKEN: usize = 4096;
const MAX_TTL_SECONDS: i64 = 3600;
const MAX_OWNER: i64 = 8;
const MAX_GLOBAL: i64 = 256;

macro_rules! migration {
    ($blob:literal) => {
        concat!(
            "CREATE TABLE IF NOT EXISTS google_connect_key (",
            "singleton INTEGER PRIMARY KEY CHECK (singleton = 1), ",
            "envelope ",
            $blob,
            " NOT NULL CHECK (length(envelope) BETWEEN 28 AND 128)",
            ");\n",
            "CREATE TABLE IF NOT EXISTS google_online_grants (",
            "id TEXT PRIMARY KEY, owner_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE, ",
            "capability BIGINT NOT NULL CHECK (capability IN (1, 2)), ",
            "expires_epoch BIGINT NOT NULL CHECK (expires_epoch > 0), ",
            "envelope ",
            $blob,
            " NOT NULL CHECK (length(envelope) BETWEEN 29 AND 4124)",
            ");\n",
            "CREATE INDEX IF NOT EXISTS idx_google_online_grants_owner_expiry ",
            "ON google_online_grants(owner_id, expires_epoch);\n",
            "CREATE INDEX IF NOT EXISTS idx_google_online_grants_expiry ",
            "ON google_online_grants(expires_epoch);",
        )
    };
}

pub(crate) const PG_MIGRATION: &str = migration!("BYTEA");
pub(crate) const SQLITE_MIGRATION: &str = migration!("BLOB");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i64)]
pub enum GoogleGrantScope {
    SheetsRead = 1,
    CalendarOwnedEventsRead = 2,
}

impl TryFrom<i64> for GoogleGrantScope {
    type Error = StorageError;

    fn try_from(scope: i64) -> Result<Self, Self::Error> {
        match scope {
            1 => Ok(Self::SheetsRead),
            2 => Ok(Self::CalendarOwnedEventsRead),
            _ => Err(invalid_envelope()),
        }
    }
}

#[derive(Clone, Debug)]
pub struct GoogleGrantMetadata {
    pub id: Uuid,
    pub scope: GoogleGrantScope,
    pub expires_epoch: i64,
}

#[derive(Clone)]
enum Backend {
    Sqlite(SqlitePool),
    Pg(PgPool),
}

pub struct GoogleGrantStore {
    backend: Backend,
    cipher: Aes256Gcm,
    key_envelope: Vec<u8>,
}

fn invalid_envelope() -> StorageError {
    StorageError::Encryption(
        "Google Connect grant or encryption key could not be authenticated".into(),
    )
}

fn seal(cipher: &Aes256Gcm, aad: &[u8], secret: &[u8]) -> Result<Vec<u8>, StorageError> {
    let nonce = Aes256Gcm::generate_nonce(&mut OsRng);
    let sealed = cipher
        .encrypt(&nonce, Payload { msg: secret, aad })
        .map_err(|_| invalid_envelope())?;
    let mut envelope = Vec::with_capacity(NONCE_LEN + sealed.len());
    envelope.extend_from_slice(&nonce);
    envelope.extend_from_slice(&sealed);
    Ok(envelope)
}

fn open(cipher: &Aes256Gcm, aad: &[u8], envelope: &[u8]) -> Result<Vec<u8>, StorageError> {
    if !(NONCE_LEN + TAG_LEN..=NONCE_LEN + TAG_LEN + MAX_TOKEN).contains(&envelope.len()) {
        return Err(invalid_envelope());
    }
    // Length was checked before constructing a fixed-length nonce.
    let (nonce, sealed) = envelope.split_at(NONCE_LEN);
    cipher
        .decrypt(Nonce::from_slice(nonce), Payload { msg: sealed, aad })
        .map_err(|_| invalid_envelope())
}

fn associated(owner: Uuid, metadata: &GoogleGrantMetadata) -> Vec<u8> {
    [
        GRANT_AAD,
        owner.as_bytes(),
        metadata.id.as_bytes(),
        &(metadata.scope as i64).to_be_bytes(),
        &metadata.expires_epoch.to_be_bytes(),
    ]
    .concat()
}

pub fn valid_online_token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_TOKEN
        && !value.starts_with("vault:")
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~+/=".contains(&b))
}

impl GoogleGrantStore {
    pub async fn sqlite(pool: SqlitePool, key: &[u8; 32]) -> Result<Self, StorageError> {
        Self::new(Backend::Sqlite(pool), key).await
    }

    pub async fn postgres(pool: PgPool, key: &[u8; 32]) -> Result<Self, StorageError> {
        Self::new(Backend::Pg(pool), key).await
    }

    async fn new(backend: Backend, key: &[u8; 32]) -> Result<Self, StorageError> {
        let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| invalid_envelope())?;
        let candidate = seal(&cipher, KEY_AAD, KEY_MARKER)?;
        let key_envelope = match &backend {
            Backend::Sqlite(pool) => sqlite_queries::initialize(pool, &candidate).await?,
            Backend::Pg(pool) => pg_queries::initialize(pool, &candidate).await?,
        };
        if open(&cipher, KEY_AAD, &key_envelope)? != KEY_MARKER {
            return Err(invalid_envelope());
        }
        Ok(Self {
            backend,
            cipher,
            key_envelope,
        })
    }

    /// A quota failure or an expiry outside the bounded DB-clock window returns false.
    pub async fn insert(
        &self,
        owner: Uuid,
        metadata: &GoogleGrantMetadata,
        access_token: &str,
    ) -> Result<bool, StorageError> {
        if !valid_online_token(access_token) {
            return Err(invalid_envelope());
        }
        let envelope = seal(
            &self.cipher,
            &associated(owner, metadata),
            access_token.as_bytes(),
        )?;
        match &self.backend {
            Backend::Sqlite(pool) => {
                sqlite_queries::insert(pool, &self.key_envelope, owner, metadata, &envelope).await
            }
            Backend::Pg(pool) => {
                pg_queries::insert(pool, &self.key_envelope, owner, metadata, &envelope).await
            }
        }
    }

    pub async fn list(&self, owner: Uuid) -> Result<Vec<GoogleGrantMetadata>, StorageError> {
        let rows = match &self.backend {
            Backend::Sqlite(pool) => sqlite_queries::list(pool, &self.key_envelope, owner).await?,
            Backend::Pg(pool) => pg_queries::list(pool, &self.key_envelope, owner).await?,
        };
        rows.into_iter()
            .map(|(id, scope, expires_epoch)| {
                Ok(GoogleGrantMetadata {
                    id: id.parse().map_err(|_| invalid_envelope())?,
                    scope: scope.try_into()?,
                    expires_epoch,
                })
            })
            .collect()
    }

    /// Resolve only a matching owner/scope with time left. No Vault fallback.
    pub async fn resolve(
        &self,
        owner: Uuid,
        id: Uuid,
        scope: GoogleGrantScope,
    ) -> Result<Option<String>, StorageError> {
        let row = match &self.backend {
            Backend::Sqlite(pool) => {
                sqlite_queries::resolve(pool, &self.key_envelope, owner, id, scope).await?
            }
            Backend::Pg(pool) => {
                pg_queries::resolve(pool, &self.key_envelope, owner, id, scope).await?
            }
        };
        let Some((expires_epoch, envelope)) = row else {
            return Ok(None);
        };
        if expires_epoch <= chrono::Utc::now().timestamp() + 2 {
            return Ok(None);
        }
        let metadata = GoogleGrantMetadata {
            id,
            scope,
            expires_epoch,
        };
        let token = String::from_utf8(open(
            &self.cipher,
            &associated(owner, &metadata),
            &envelope,
        )?)
        .map_err(|_| invalid_envelope())?;
        if !valid_online_token(&token) {
            return Err(invalid_envelope());
        }
        Ok(Some(token))
    }

    pub async fn remove(&self, owner: Uuid, id: Uuid) -> Result<bool, StorageError> {
        match &self.backend {
            Backend::Sqlite(pool) => {
                sqlite_queries::remove(pool, &self.key_envelope, owner, id).await
            }
            Backend::Pg(pool) => pg_queries::remove(pool, &self.key_envelope, owner, id).await,
        }
    }

    pub async fn prune(&self) -> Result<(), StorageError> {
        match &self.backend {
            Backend::Sqlite(pool) => sqlite_queries::prune(pool, &self.key_envelope).await,
            Backend::Pg(pool) => pg_queries::prune(pool, &self.key_envelope).await,
        }
    }
}

macro_rules! queries {
    ($module:ident, $db:ty, $pool:ty, $now:literal) => {
        mod $module {
            use super::*;

            pub(super) async fn initialize(pool: &$pool, candidate: &[u8]) -> Result<Vec<u8>, StorageError> {
                sqlx::query::<$db>(
                    "INSERT INTO google_connect_key(singleton, envelope) VALUES (1, $1) ON CONFLICT (singleton) DO NOTHING",
                ).bind(candidate).execute(pool).await?;
                Ok(sqlx::query_scalar::<$db, Vec<u8>>(
                    "SELECT envelope FROM google_connect_key WHERE singleton = 1",
                ).fetch_one(pool).await?)
            }

            pub(super) async fn insert(
                pool: &$pool, key: &[u8], owner: Uuid, metadata: &GoogleGrantMetadata, envelope: &[u8],
            ) -> Result<bool, StorageError> {
                let mut tx = pool.begin().await?;
                // The first statement acquires the singleton row lock (PG) or SQLite writer lock.
                // All inserts share this lock, so quota checks and insertion are atomic.
                let lock = sqlx::query::<$db>(
                    "UPDATE google_connect_key SET singleton = singleton WHERE singleton = 1 AND envelope = $1",
                ).bind(key).execute(&mut *tx).await?;
                if lock.rows_affected() != 1 { return Err(invalid_envelope()); }
                let now: i64 = sqlx::query_scalar::<$db, i64>(concat!("SELECT ", $now))
                    .fetch_one(&mut *tx).await?;
                if metadata.expires_epoch <= now || metadata.expires_epoch > now + MAX_TTL_SECONDS {
                    return Ok(false);
                }
                sqlx::query::<$db>("DELETE FROM google_online_grants WHERE expires_epoch <= $1")
                    .bind(now).execute(&mut *tx).await?;
                let (total, owned): (i64, i64) = sqlx::query_as::<$db, (i64, i64)>(
                    "SELECT COUNT(*), COUNT(CASE WHEN owner_id = $1 THEN 1 END) FROM google_online_grants",
                ).bind(owner.to_string()).fetch_one(&mut *tx).await?;
                if total >= MAX_GLOBAL || owned >= MAX_OWNER {
                    tx.commit().await?;
                    return Ok(false);
                }
                sqlx::query::<$db>(
                    "INSERT INTO google_online_grants(id, owner_id, capability, expires_epoch, envelope) VALUES ($1, $2, $3, $4, $5)",
                ).bind(metadata.id.to_string()).bind(owner.to_string()).bind(metadata.scope as i64)
                    .bind(metadata.expires_epoch).bind(envelope).execute(&mut *tx).await?;
                tx.commit().await?;
                Ok(true)
            }

            pub(super) async fn list(pool: &$pool, key: &[u8], owner: Uuid) -> Result<Vec<(String, i64, i64)>, StorageError> {
                Ok(sqlx::query_as::<$db, (String, i64, i64)>(concat!(
                    "SELECT id, capability, expires_epoch FROM google_online_grants ",
                    "WHERE owner_id = $1 AND expires_epoch > ", $now, " ",
                    "AND EXISTS (SELECT 1 FROM google_connect_key WHERE singleton = 1 AND envelope = $2) ",
                    "ORDER BY expires_epoch, id LIMIT 8",
                )).bind(owner.to_string()).bind(key).fetch_all(pool).await?)
            }

            pub(super) async fn resolve(
                pool: &$pool, key: &[u8], owner: Uuid, id: Uuid, scope: GoogleGrantScope,
            ) -> Result<Option<(i64, Vec<u8>)>, StorageError> {
                Ok(sqlx::query_as::<$db, (i64, Vec<u8>)>(concat!(
                    "SELECT expires_epoch, envelope FROM google_online_grants ",
                    "WHERE owner_id = $1 AND id = $2 AND capability = $3 AND expires_epoch > (", $now, " + 2) ",
                    "AND EXISTS (SELECT 1 FROM google_connect_key WHERE singleton = 1 AND envelope = $4)",
                )).bind(owner.to_string()).bind(id.to_string()).bind(scope as i64).bind(key)
                    .fetch_optional(pool).await?)
            }

            pub(super) async fn remove(pool: &$pool, key: &[u8], owner: Uuid, id: Uuid) -> Result<bool, StorageError> {
                let removed = sqlx::query::<$db>(
                    "DELETE FROM google_online_grants WHERE owner_id = $1 AND id = $2 AND EXISTS (
                        SELECT 1 FROM google_connect_key WHERE singleton = 1 AND envelope = $3
                    )",
                ).bind(owner.to_string()).bind(id.to_string()).bind(key).execute(pool).await?;
                Ok(removed.rows_affected() == 1)
            }

            pub(super) async fn prune(pool: &$pool, key: &[u8]) -> Result<(), StorageError> {
                sqlx::query::<$db>(concat!(
                    "DELETE FROM google_online_grants WHERE expires_epoch <= ", $now, " ",
                    "AND EXISTS (SELECT 1 FROM google_connect_key WHERE singleton = 1 AND envelope = $1)",
                )).bind(key).execute(pool).await?;
                Ok(())
            }
        }
    };
}

queries!(
    sqlite_queries,
    sqlx::Sqlite,
    SqlitePool,
    "CAST(strftime('%s', 'now') AS INTEGER)"
);
queries!(
    pg_queries,
    sqlx::Postgres,
    PgPool,
    "CAST(FLOOR(EXTRACT(EPOCH FROM clock_timestamp())) AS BIGINT)"
);

#[cfg(test)]
mod tests;

pub mod refresh;
