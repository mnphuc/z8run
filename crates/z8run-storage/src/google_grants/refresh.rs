//! Refresh material is restricted to the Google Connect manual-start boundary.
use super::*;

const AAD: &[u8] = b"z8run/google-connect/refresh-grant/v1\0";
pub const MAX_GRANT_SECONDS: u64 = 30 * 24 * 3600;
const ATTEMPT_COOLDOWN: i64 = 45;
const MAX_ENVELOPE: usize = NONCE_LEN + TAG_LEN + 8 + 2 + 2 * MAX_TOKEN;

macro_rules! migration {
    ($blob:literal) => {
        concat!(
            "CREATE TABLE IF NOT EXISTS google_refresh_grants (",
            "id TEXT PRIMARY KEY, owner_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE, ",
            "capability BIGINT NOT NULL CHECK (capability IN (1, 2)), ",
            "expires_epoch BIGINT NOT NULL CHECK (expires_epoch > 0), ",
            "envelope ",
            $blob,
            " NOT NULL CHECK (length(envelope) BETWEEN 40 AND 8230), ",
            "lease_id TEXT, retry_epoch BIGINT NOT NULL DEFAULT 0",
            ");\n",
            "CREATE INDEX IF NOT EXISTS idx_google_refresh_grants_owner_expiry ",
            "ON google_refresh_grants(owner_id, expires_epoch);\n",
            "CREATE INDEX IF NOT EXISTS idx_google_refresh_grants_expiry ",
            "ON google_refresh_grants(expires_epoch);",
        )
    };
}

pub(crate) const PG_MIGRATION: &str = migration!("BYTEA");
pub(crate) const SQLITE_MIGRATION: &str = migration!("BLOB");

pub struct RefreshMaterial {
    pub access_epoch: i64,
    pub access: zeroize::Zeroizing<String>,
    pub refresh: zeroize::Zeroizing<String>,
}

pub enum GrantRead {
    Missing,
    Busy,
    Access(String),
    Claimed(RefreshLease),
}

/// A claim is never serializable or constructible by a caller.
pub struct RefreshLease {
    pub material: RefreshMaterial,
    metadata: GoogleGrantMetadata,
    owner: Uuid,
    envelope: Vec<u8>,
    claim: Uuid,
}

impl RefreshLease {
    pub fn expires_epoch(&self) -> i64 {
        self.metadata.expires_epoch
    }
}

fn aad(owner: Uuid, metadata: &GoogleGrantMetadata) -> Vec<u8> {
    [
        AAD,
        owner.as_bytes(),
        metadata.id.as_bytes(),
        &(metadata.scope as i64).to_be_bytes(),
        &metadata.expires_epoch.to_be_bytes(),
    ]
    .concat()
}

fn seal_material(
    cipher: &Aes256Gcm,
    owner: Uuid,
    metadata: &GoogleGrantMetadata,
    material: &RefreshMaterial,
) -> Result<Vec<u8>, StorageError> {
    if !valid_online_token(&material.access)
        || !valid_online_token(&material.refresh)
        || material.access_epoch <= 0
        || material.access_epoch > metadata.expires_epoch
    {
        return Err(invalid_envelope());
    }
    let mut plain = zeroize::Zeroizing::new(Vec::with_capacity(
        10 + material.access.len() + material.refresh.len(),
    ));
    plain.extend_from_slice(&material.access_epoch.to_be_bytes());
    plain.extend_from_slice(&(material.access.len() as u16).to_be_bytes());
    plain.extend_from_slice(material.access.as_bytes());
    plain.extend_from_slice(material.refresh.as_bytes());
    seal(cipher, &aad(owner, metadata), &plain)
}

fn open_material(
    cipher: &Aes256Gcm,
    owner: Uuid,
    metadata: &GoogleGrantMetadata,
    envelope: &[u8],
) -> Result<RefreshMaterial, StorageError> {
    if !(40..=MAX_ENVELOPE).contains(&envelope.len()) {
        return Err(invalid_envelope());
    }
    let (nonce, sealed) = envelope.split_at(NONCE_LEN);
    let plain = zeroize::Zeroizing::new(
        cipher
            .decrypt(
                Nonce::from_slice(nonce),
                Payload {
                    msg: sealed,
                    aad: &aad(owner, metadata),
                },
            )
            .map_err(|_| invalid_envelope())?,
    );
    let access_epoch = i64::from_be_bytes(plain[..8].try_into().map_err(|_| invalid_envelope())?);
    let size =
        u16::from_be_bytes(plain[8..10].try_into().map_err(|_| invalid_envelope())?) as usize;
    let access = std::str::from_utf8(plain.get(10..10 + size).ok_or_else(invalid_envelope)?)
        .map_err(|_| invalid_envelope())?;
    let refresh = std::str::from_utf8(plain.get(10 + size..).ok_or_else(invalid_envelope)?)
        .map_err(|_| invalid_envelope())?;
    if !valid_online_token(access)
        || !valid_online_token(refresh)
        || access_epoch <= 0
        || access_epoch > metadata.expires_epoch
    {
        return Err(invalid_envelope());
    }
    Ok(RefreshMaterial {
        access_epoch,
        access: zeroize::Zeroizing::new(access.into()),
        refresh: zeroize::Zeroizing::new(refresh.into()),
    })
}

impl GoogleGrantStore {
    pub async fn insert_refresh(
        &self,
        owner: Uuid,
        metadata: &GoogleGrantMetadata,
        material: &RefreshMaterial,
    ) -> Result<bool, StorageError> {
        let envelope = seal_material(&self.cipher, owner, metadata, material)?;
        match &self.backend {
            Backend::Sqlite(pool) => {
                sqlite::insert(pool, &self.key_envelope, owner, metadata, &envelope).await
            }
            Backend::Pg(pool) => {
                pg::insert(pool, &self.key_envelope, owner, metadata, &envelope).await
            }
        }
    }

    pub async fn list_refresh(
        &self,
        owner: Uuid,
    ) -> Result<Vec<GoogleGrantMetadata>, StorageError> {
        let rows = match &self.backend {
            Backend::Sqlite(pool) => sqlite::list(pool, &self.key_envelope, owner).await?,
            Backend::Pg(pool) => pg::list(pool, &self.key_envelope, owner).await?,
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

    pub async fn read_or_claim(
        &self,
        owner: Uuid,
        id: Uuid,
        scope: GoogleGrantScope,
    ) -> Result<GrantRead, StorageError> {
        let row = match &self.backend {
            Backend::Sqlite(pool) => {
                sqlite::read(pool, &self.key_envelope, owner, id, scope).await?
            }
            Backend::Pg(pool) => pg::read(pool, &self.key_envelope, owner, id, scope).await?,
        };
        let Some((expires_epoch, envelope, db_now)) = row else {
            return Ok(GrantRead::Missing);
        };
        let now = db_now.max(chrono::Utc::now().timestamp());
        if expires_epoch <= now + 2 {
            return Ok(GrantRead::Missing);
        }
        let mut lease = RefreshLease {
            material: open_material(
                &self.cipher,
                owner,
                &GoogleGrantMetadata {
                    id,
                    scope,
                    expires_epoch,
                },
                &envelope,
            )?,
            metadata: GoogleGrantMetadata {
                id,
                scope,
                expires_epoch,
            },
            owner,
            envelope,
            claim: Uuid::new_v4(),
        };
        if lease.material.access_epoch > now + 2 {
            return Ok(GrantRead::Access(std::mem::take(
                &mut *lease.material.access,
            )));
        }
        let claimed = match &self.backend {
            Backend::Sqlite(pool) => sqlite::claim(pool, &self.key_envelope, &lease).await?,
            Backend::Pg(pool) => pg::claim(pool, &self.key_envelope, &lease).await?,
        };
        Ok(if claimed {
            GrantRead::Claimed(lease)
        } else {
            GrantRead::Busy
        })
    }

    /// Commit only the still-owned, in-time claim. Never reinsert a removed
    /// connection, and never extend its original authorization deadline.
    pub async fn finish_refresh(
        &self,
        lease: &RefreshLease,
        expires_epoch: i64,
        material: &RefreshMaterial,
    ) -> Result<bool, StorageError> {
        if expires_epoch > lease.metadata.expires_epoch {
            return Err(invalid_envelope());
        }
        let metadata = GoogleGrantMetadata {
            expires_epoch,
            ..lease.metadata.clone()
        };
        let envelope = seal_material(&self.cipher, lease.owner, &metadata, material)?;
        match &self.backend {
            Backend::Sqlite(pool) => {
                sqlite::finish(pool, &self.key_envelope, lease, &metadata, &envelope).await
            }
            Backend::Pg(pool) => {
                pg::finish(pool, &self.key_envelope, lease, &metadata, &envelope).await
            }
        }
    }

    pub async fn invalidate_refresh(&self, lease: &RefreshLease) -> Result<(), StorageError> {
        match &self.backend {
            Backend::Sqlite(pool) => sqlite::invalidate(pool, &self.key_envelope, lease).await,
            Backend::Pg(pool) => pg::invalidate(pool, &self.key_envelope, lease).await,
        }
    }

    pub async fn remove_refresh(&self, owner: Uuid, id: Uuid) -> Result<bool, StorageError> {
        match &self.backend {
            Backend::Sqlite(pool) => sqlite::remove(pool, &self.key_envelope, owner, id).await,
            Backend::Pg(pool) => pg::remove(pool, &self.key_envelope, owner, id).await,
        }
    }

    pub async fn prune_refresh(&self) -> Result<(), StorageError> {
        match &self.backend {
            Backend::Sqlite(pool) => sqlite::prune(pool, &self.key_envelope).await,
            Backend::Pg(pool) => pg::prune(pool, &self.key_envelope).await,
        }
    }
}

macro_rules! queries {
    ($module:ident, $db:ty, $pool:ty, $now:literal) => {
        mod $module {
            use super::*;

            pub(super) async fn insert(pool: &$pool, key: &[u8], owner: Uuid, metadata: &GoogleGrantMetadata, envelope: &[u8]) -> Result<bool, StorageError> {
                // Common lock with the online store; separate absolute quotas for each grant mode.
                let mut tx = pool.begin().await?;
                let lock = sqlx::query::<$db>("UPDATE google_connect_key SET singleton = singleton WHERE singleton = 1 AND envelope = $1")
                    .bind(key).execute(&mut *tx).await?;
                if lock.rows_affected() != 1 { return Err(invalid_envelope()); }
                let now: i64 = sqlx::query_scalar::<$db,i64>(concat!("SELECT ",$now)).fetch_one(&mut *tx).await?;
                if metadata.expires_epoch <= now || metadata.expires_epoch > now + MAX_GRANT_SECONDS as i64 { return Ok(false); }
                sqlx::query::<$db>("DELETE FROM google_refresh_grants WHERE expires_epoch <= $1")
                    .bind(now).execute(&mut *tx).await?;
                let (total, existing) = sqlx::query_as::<$db,(i64,i64)>(
                    "SELECT COUNT(*),COUNT(CASE WHEN owner_id = $1 THEN 1 END) FROM google_refresh_grants")
                    .bind(owner.to_string()).fetch_one(&mut *tx).await?;
                if total >= MAX_GLOBAL || existing >= MAX_OWNER { tx.commit().await?; return Ok(false); }
                sqlx::query::<$db>(
                    "INSERT INTO google_refresh_grants(id,owner_id,capability,expires_epoch,envelope) VALUES ($1,$2,$3,$4,$5)")
                    .bind(metadata.id.to_string()).bind(owner.to_string()).bind(metadata.scope as i64)
                    .bind(metadata.expires_epoch).bind(envelope).execute(&mut *tx).await?;
                tx.commit().await?;
                Ok(true)
            }

            pub(super) async fn list(pool: &$pool, key: &[u8], owner: Uuid) -> Result<Vec<(String,i64,i64)>, StorageError> {
                Ok(sqlx::query_as::<$db,(String,i64,i64)>(concat!(
                    "SELECT id,capability,expires_epoch FROM google_refresh_grants WHERE owner_id=$1 AND expires_epoch>",$now,
                    " AND EXISTS (SELECT 1 FROM google_connect_key WHERE singleton=1 AND envelope=$2) ORDER BY expires_epoch,id LIMIT 8"
                )).bind(owner.to_string()).bind(key).fetch_all(pool).await?)
            }

            pub(super) async fn read(pool: &$pool, key: &[u8], owner: Uuid, id: Uuid, scope: GoogleGrantScope) -> Result<Option<(i64,Vec<u8>,i64)>,StorageError> {
                Ok(sqlx::query_as::<$db,(i64,Vec<u8>,i64)>(concat!(
                    "SELECT expires_epoch,envelope,",$now," FROM google_refresh_grants ",
                    "WHERE owner_id=$1 AND id=$2 AND capability=$3 AND expires_epoch>(", $now, " + 2) ",
                    "AND EXISTS (SELECT 1 FROM google_connect_key WHERE singleton=1 AND envelope=$4)"
                )).bind(owner.to_string()).bind(id.to_string()).bind(scope as i64).bind(key).fetch_optional(pool).await?)
            }

            pub(super) async fn claim(pool: &$pool, key: &[u8], lease: &RefreshLease) -> Result<bool, StorageError> {
                Ok(sqlx::query::<$db>(concat!(
                    "UPDATE google_refresh_grants SET lease_id=$1,retry_epoch=(",$now," + $2) ",
                    "WHERE owner_id=$3 AND id=$4 AND capability=$5 AND envelope=$6 AND expires_epoch=$7 ",
                    "AND retry_epoch<=",$now," AND expires_epoch>(", $now, " + 2) ",
                    "AND EXISTS (SELECT 1 FROM google_connect_key WHERE singleton=1 AND envelope=$8)"
                )).bind(lease.claim.to_string()).bind(ATTEMPT_COOLDOWN).bind(lease.owner.to_string())
                    .bind(lease.metadata.id.to_string()).bind(lease.metadata.scope as i64).bind(&lease.envelope)
                    .bind(lease.metadata.expires_epoch).bind(key).execute(pool).await?.rows_affected()==1)
            }

            pub(super) async fn finish(pool: &$pool, key: &[u8], lease: &RefreshLease, metadata: &GoogleGrantMetadata, envelope: &[u8]) -> Result<bool, StorageError> {
                Ok(sqlx::query::<$db>(concat!(
                    "UPDATE google_refresh_grants SET expires_epoch=$1,envelope=$2,lease_id=NULL,retry_epoch=0 ",
                    "WHERE owner_id=$3 AND id=$4 AND capability=$5 AND envelope=$6 AND expires_epoch=$7 AND lease_id=$8 ",
                    "AND retry_epoch>",$now," AND $1>(", $now, " + 2) ",
                    "AND EXISTS (SELECT 1 FROM google_connect_key WHERE singleton=1 AND envelope=$9)"
                )).bind(metadata.expires_epoch).bind(envelope).bind(lease.owner.to_string())
                    .bind(lease.metadata.id.to_string()).bind(lease.metadata.scope as i64).bind(&lease.envelope)
                    .bind(lease.metadata.expires_epoch).bind(lease.claim.to_string()).bind(key)
                    .execute(pool).await?.rows_affected()==1)
            }

            pub(super) async fn invalidate(pool: &$pool, key: &[u8], lease: &RefreshLease) -> Result<(), StorageError> {
                sqlx::query::<$db>(concat!(
                    "DELETE FROM google_refresh_grants WHERE owner_id=$1 AND id=$2 AND capability=$3 AND envelope=$4 ",
                    "AND expires_epoch=$5 AND lease_id=$6 AND retry_epoch>",$now," ",
                    "AND EXISTS (SELECT 1 FROM google_connect_key WHERE singleton=1 AND envelope=$7)"
                )).bind(lease.owner.to_string()).bind(lease.metadata.id.to_string()).bind(lease.metadata.scope as i64)
                    .bind(&lease.envelope).bind(lease.metadata.expires_epoch).bind(lease.claim.to_string()).bind(key)
                    .execute(pool).await?;
                Ok(())
            }

            pub(super) async fn remove(pool: &$pool,key:&[u8],owner:Uuid,id:Uuid) -> Result<bool,StorageError> {
                Ok(sqlx::query::<$db>(
                    "DELETE FROM google_refresh_grants WHERE owner_id=$1 AND id=$2 AND EXISTS                     (SELECT 1 FROM google_connect_key WHERE singleton=1 AND envelope=$3)"
                ).bind(owner.to_string()).bind(id.to_string()).bind(key).execute(pool).await?.rows_affected()==1)
            }

            pub(super) async fn prune(pool: &$pool,key:&[u8]) -> Result<(),StorageError> {
                sqlx::query::<$db>(concat!(
                    "DELETE FROM google_refresh_grants WHERE expires_epoch<=",$now,
                    " AND EXISTS (SELECT 1 FROM google_connect_key WHERE singleton=1 AND envelope=$1)"
                )).bind(key).execute(pool).await?;
                Ok(())
            }
        }
    };
}

queries!(
    sqlite,
    sqlx::Sqlite,
    SqlitePool,
    "CAST(strftime('%s', 'now') AS INTEGER)"
);
queries!(
    pg,
    sqlx::Postgres,
    PgPool,
    "CAST(FLOOR(EXTRACT(EPOCH FROM clock_timestamp())) AS BIGINT)"
);

#[cfg(test)]
mod tests;
