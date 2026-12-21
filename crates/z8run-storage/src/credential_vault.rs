//! Encrypted credentials vault (AES-256-GCM).
//!
//! Stores API keys, tokens, and secrets securely.
//! WASM nodes only receive temporary tokens, never the actual key.

use aes_gcm::{
    aead::{Aead, AeadCore, KeyInit, OsRng, Payload},
    Aes256Gcm, Nonce,
};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::StorageError;

/// The server-only credential for generating draft workflows.
pub struct DraftProfile {
    pub provider: String,
    pub model: String,
    pub api_key: String,
}

fn draft_profiles_unsupported() -> StorageError {
    StorageError::Database("AI draft profiles are not supported by this credential store".into())
}

/// Trait for the credentials vault.
///
/// Every operation is scoped to a `user_id` so that credentials are isolated
/// per user: one user can never read, overwrite, or delete another user's
/// secrets, and two users may reuse the same key name independently.
#[async_trait::async_trait]
pub trait CredentialVault: Send + Sync {
    /// Stores an encrypted credential for the given user.
    async fn store(&self, user_id: Uuid, key: &str, value: &str) -> Result<(), StorageError>;

    /// Retrieves a decrypted credential owned by the given user.
    async fn retrieve(&self, user_id: Uuid, key: &str) -> Result<String, StorageError>;

    /// Deletes a credential owned by the given user.
    async fn delete(&self, user_id: Uuid, key: &str) -> Result<(), StorageError>;

    /// Lists the keys owned by the given user (without values).
    async fn list_keys(&self, user_id: Uuid) -> Result<Vec<String>, StorageError>;

    /// Reads the owner's draft profile. Never expose its key to a client.
    async fn draft_profile(&self, _user_id: Uuid) -> Result<Option<DraftProfile>, StorageError> {
        Err(draft_profiles_unsupported())
    }

    /// Replaces the profile when a key is present. Without one, only updates an
    /// existing profile with the same provider, returning false if it is absent
    /// or if the provider differs.
    async fn save_draft_profile(
        &self,
        _user_id: Uuid,
        _provider: &str,
        _model: &str,
        _api_key: Option<&str>,
    ) -> Result<bool, StorageError> {
        Err(draft_profiles_unsupported())
    }

    /// Deletes the owner's draft profile, if one exists.
    async fn delete_draft_profile(&self, _user_id: Uuid) -> Result<(), StorageError> {
        Err(draft_profiles_unsupported())
    }

    /// Issues a short-lived temporary token for a WASM node, scoped to the
    /// credential's owner.
    async fn issue_temporary_token(
        &self,
        user_id: Uuid,
        credential_key: &str,
        ttl_seconds: u64,
    ) -> Result<String, StorageError>;
}

/// AES-256-GCM encryption helper.
pub struct VaultCrypto {
    cipher: Aes256Gcm,
}

impl VaultCrypto {
    /// Creates a new VaultCrypto from a 32-byte key.
    /// Panics if the key is not exactly 32 bytes. Use `from_secret` for
    /// arbitrary-length passphrases (it hashes them to 32 bytes via SHA-256).
    pub fn new(key: &[u8]) -> Self {
        assert!(
            key.len() == 32,
            "AES-256-GCM key must be exactly 32 bytes, got {}",
            key.len()
        );
        let cipher = Aes256Gcm::new_from_slice(key).expect("AES-256-GCM key must be 32 bytes");
        Self { cipher }
    }

    /// Derives a vault key from a string secret (e.g. JWT secret or env var).
    pub fn from_secret(secret: &str) -> Self {
        let hash = Sha256::digest(secret.as_bytes());
        Self::new(&hash)
    }

    /// Encrypts plaintext. Returns (ciphertext, nonce).
    pub fn encrypt(&self, plaintext: &[u8]) -> Result<(Vec<u8>, Vec<u8>), StorageError> {
        self.encrypt_with_context(plaintext, &[])
    }

    fn encrypt_with_context(
        &self,
        plaintext: &[u8],
        context: &[u8],
    ) -> Result<(Vec<u8>, Vec<u8>), StorageError> {
        // A fresh random 96-bit nonce from the OS for every encryption.
        let nonce = Aes256Gcm::generate_nonce(&mut OsRng);

        let ciphertext = self
            .cipher
            .encrypt(
                &nonce,
                Payload {
                    msg: plaintext,
                    aad: context,
                },
            )
            .map_err(|e| StorageError::Encryption(format!("Encryption failed: {}", e)))?;

        Ok((ciphertext, nonce.to_vec()))
    }

    /// Decrypts ciphertext using the provided nonce.
    pub fn decrypt(&self, ciphertext: &[u8], nonce: &[u8]) -> Result<Vec<u8>, StorageError> {
        self.decrypt_with_context(ciphertext, nonce, &[])
    }

    fn decrypt_with_context(
        &self,
        ciphertext: &[u8],
        nonce: &[u8],
        context: &[u8],
    ) -> Result<Vec<u8>, StorageError> {
        if nonce.len() != 12 {
            return Err(StorageError::Encryption("Invalid nonce length".to_string()));
        }
        let nonce = Nonce::from_slice(nonce);

        self.cipher
            .decrypt(
                nonce,
                Payload {
                    msg: ciphertext,
                    aad: context,
                },
            )
            .map_err(|e| StorageError::Encryption(format!("Decryption failed: {}", e)))
    }
}

fn draft_key_context(user_id: Uuid, provider: &str) -> String {
    // Do not bind the model: the owner can change it without re-entering the key.
    // A row copied to another owner or provider must not decrypt there.
    format!("z8run/draft-profile/v1/{user_id}/{provider}")
}

/// PostgreSQL-backed credential vault using AES-256-GCM.
pub struct PgCredentialVault {
    pool: sqlx::PgPool,
    crypto: VaultCrypto,
}

impl PgCredentialVault {
    pub fn new(pool: sqlx::PgPool, encryption_key: &str) -> Self {
        Self {
            pool,
            crypto: VaultCrypto::from_secret(encryption_key),
        }
    }
}

#[async_trait::async_trait]
impl CredentialVault for PgCredentialVault {
    async fn draft_profile(&self, user_id: Uuid) -> Result<Option<DraftProfile>, StorageError> {
        let row: Option<(String, String, Vec<u8>, Vec<u8>)> = sqlx::query_as(
            "SELECT provider, model, encrypted_api_key, nonce FROM draft_model_profiles WHERE user_id = $1",
        )
        .bind(user_id.to_string())
        .fetch_optional(&self.pool)
        .await?;
        let Some((provider, model, ciphertext, nonce)) = row else {
            return Ok(None);
        };
        let context = draft_key_context(user_id, &provider);
        let plaintext =
            self.crypto
                .decrypt_with_context(&ciphertext, &nonce, context.as_bytes())?;
        let api_key = String::from_utf8(plaintext).map_err(|_| {
            StorageError::Encryption("Invalid draft profile credential encoding".into())
        })?;
        Ok(Some(DraftProfile {
            provider,
            model,
            api_key,
        }))
    }

    async fn save_draft_profile(
        &self,
        user_id: Uuid,
        provider: &str,
        model: &str,
        api_key: Option<&str>,
    ) -> Result<bool, StorageError> {
        if let Some(api_key) = api_key {
            let context = draft_key_context(user_id, provider);
            let (ciphertext, nonce) = self
                .crypto
                .encrypt_with_context(api_key.as_bytes(), context.as_bytes())?;
            sqlx::query(
                "INSERT INTO draft_model_profiles (user_id, provider, model, encrypted_api_key, nonce)
                 VALUES ($1, $2, $3, $4, $5)
                 ON CONFLICT (user_id) DO UPDATE SET provider = excluded.provider,
                    model = excluded.model, encrypted_api_key = excluded.encrypted_api_key,
                    nonce = excluded.nonce",
            )
            .bind(user_id.to_string())
            .bind(provider)
            .bind(model)
            .bind(ciphertext)
            .bind(nonce)
            .execute(&self.pool)
            .await?;
            Ok(true)
        } else {
            let result = sqlx::query(
                "UPDATE draft_model_profiles SET model = $1 WHERE user_id = $2 AND provider = $3",
            )
            .bind(model)
            .bind(user_id.to_string())
            .bind(provider)
            .execute(&self.pool)
            .await?;
            Ok(result.rows_affected() == 1)
        }
    }

    async fn delete_draft_profile(&self, user_id: Uuid) -> Result<(), StorageError> {
        sqlx::query("DELETE FROM draft_model_profiles WHERE user_id = $1")
            .bind(user_id.to_string())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn store(&self, user_id: Uuid, key: &str, value: &str) -> Result<(), StorageError> {
        let (ciphertext, nonce) = self.crypto.encrypt(value.as_bytes())?;
        let now = chrono::Utc::now();

        sqlx::query(
            r#"INSERT INTO credentials (user_id, key, encrypted_value, nonce, created_at, updated_at)
               VALUES ($1, $2, $3, $4, $5, $6)
               ON CONFLICT(user_id, key) DO UPDATE SET
                   encrypted_value = EXCLUDED.encrypted_value,
                   nonce = EXCLUDED.nonce,
                   updated_at = EXCLUDED.updated_at"#,
        )
        .bind(user_id.to_string())
        .bind(key)
        .bind(&ciphertext)
        .bind(&nonce)
        .bind(now)
        .bind(now)
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    async fn retrieve(&self, user_id: Uuid, key: &str) -> Result<String, StorageError> {
        let row: (Vec<u8>, Vec<u8>) = sqlx::query_as(
            "SELECT encrypted_value, nonce FROM credentials WHERE user_id = $1 AND key = $2",
        )
        .bind(user_id.to_string())
        .bind(key)
        .fetch_optional(&self.pool)
        .await?
        .ok_or_else(|| StorageError::Encryption(format!("Credential not found: {}", key)))?;

        let plaintext = self.crypto.decrypt(&row.0, &row.1)?;
        String::from_utf8(plaintext)
            .map_err(|e| StorageError::Encryption(format!("Invalid UTF-8: {}", e)))
    }

    async fn delete(&self, user_id: Uuid, key: &str) -> Result<(), StorageError> {
        sqlx::query("DELETE FROM credentials WHERE user_id = $1 AND key = $2")
            .bind(user_id.to_string())
            .bind(key)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn list_keys(&self, user_id: Uuid) -> Result<Vec<String>, StorageError> {
        let rows: Vec<(String,)> =
            sqlx::query_as("SELECT key FROM credentials WHERE user_id = $1 ORDER BY key")
                .bind(user_id.to_string())
                .fetch_all(&self.pool)
                .await?;
        Ok(rows.into_iter().map(|(k,)| k).collect())
    }

    async fn issue_temporary_token(
        &self,
        user_id: Uuid,
        credential_key: &str,
        ttl_seconds: u64,
    ) -> Result<String, StorageError> {
        // Retrieve the actual credential
        let value = self.retrieve(user_id, credential_key).await?;

        // Create a temporary token: base64(encrypted(value + expiry))
        let expiry = chrono::Utc::now().timestamp() + ttl_seconds as i64;
        let token_data = format!("{}|{}", value, expiry);
        let (ciphertext, nonce) = self.crypto.encrypt(token_data.as_bytes())?;

        // Encode as base64: nonce:ciphertext
        use std::fmt::Write;
        let mut token = String::new();
        for b in &nonce {
            write!(token, "{:02x}", b).unwrap();
        }
        token.push(':');
        for b in &ciphertext {
            write!(token, "{:02x}", b).unwrap();
        }

        Ok(token)
    }
}

/// SQLite-backed credential vault using AES-256-GCM.
pub struct SqliteCredentialVault {
    pool: sqlx::SqlitePool,
    crypto: VaultCrypto,
}

impl SqliteCredentialVault {
    pub fn new(pool: sqlx::SqlitePool, encryption_key: &str) -> Self {
        Self {
            pool,
            crypto: VaultCrypto::from_secret(encryption_key),
        }
    }
}

#[async_trait::async_trait]
impl CredentialVault for SqliteCredentialVault {
    async fn draft_profile(&self, user_id: Uuid) -> Result<Option<DraftProfile>, StorageError> {
        let row: Option<(String, String, Vec<u8>, Vec<u8>)> = sqlx::query_as(
            "SELECT provider, model, encrypted_api_key, nonce FROM draft_model_profiles WHERE user_id = $1",
        )
        .bind(user_id.to_string())
        .fetch_optional(&self.pool)
        .await?;
        let Some((provider, model, ciphertext, nonce)) = row else {
            return Ok(None);
        };
        let context = draft_key_context(user_id, &provider);
        let plaintext =
            self.crypto
                .decrypt_with_context(&ciphertext, &nonce, context.as_bytes())?;
        let api_key = String::from_utf8(plaintext).map_err(|_| {
            StorageError::Encryption("Invalid draft profile credential encoding".into())
        })?;
        Ok(Some(DraftProfile {
            provider,
            model,
            api_key,
        }))
    }

    async fn save_draft_profile(
        &self,
        user_id: Uuid,
        provider: &str,
        model: &str,
        api_key: Option<&str>,
    ) -> Result<bool, StorageError> {
        if let Some(api_key) = api_key {
            let context = draft_key_context(user_id, provider);
            let (ciphertext, nonce) = self
                .crypto
                .encrypt_with_context(api_key.as_bytes(), context.as_bytes())?;
            sqlx::query(
                "INSERT INTO draft_model_profiles (user_id, provider, model, encrypted_api_key, nonce)
                 VALUES ($1, $2, $3, $4, $5)
                 ON CONFLICT (user_id) DO UPDATE SET provider = excluded.provider,
                    model = excluded.model, encrypted_api_key = excluded.encrypted_api_key,
                    nonce = excluded.nonce",
            )
            .bind(user_id.to_string())
            .bind(provider)
            .bind(model)
            .bind(ciphertext)
            .bind(nonce)
            .execute(&self.pool)
            .await?;
            Ok(true)
        } else {
            let result = sqlx::query(
                "UPDATE draft_model_profiles SET model = $1 WHERE user_id = $2 AND provider = $3",
            )
            .bind(model)
            .bind(user_id.to_string())
            .bind(provider)
            .execute(&self.pool)
            .await?;
            Ok(result.rows_affected() == 1)
        }
    }

    async fn delete_draft_profile(&self, user_id: Uuid) -> Result<(), StorageError> {
        sqlx::query("DELETE FROM draft_model_profiles WHERE user_id = $1")
            .bind(user_id.to_string())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn store(&self, user_id: Uuid, key: &str, value: &str) -> Result<(), StorageError> {
        let (ciphertext, nonce) = self.crypto.encrypt(value.as_bytes())?;
        let now = chrono::Utc::now().to_rfc3339();

        sqlx::query(
            r#"INSERT INTO credentials (user_id, key, encrypted_value, nonce, created_at, updated_at)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6)
               ON CONFLICT(user_id, key) DO UPDATE SET
                   encrypted_value = excluded.encrypted_value,
                   nonce = excluded.nonce,
                   updated_at = excluded.updated_at"#,
        )
        .bind(user_id.to_string())
        .bind(key)
        .bind(&ciphertext)
        .bind(&nonce)
        .bind(now.clone())
        .bind(now)
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    async fn retrieve(&self, user_id: Uuid, key: &str) -> Result<String, StorageError> {
        let row: (Vec<u8>, Vec<u8>) = sqlx::query_as(
            "SELECT encrypted_value, nonce FROM credentials WHERE user_id = ?1 AND key = ?2",
        )
        .bind(user_id.to_string())
        .bind(key)
        .fetch_optional(&self.pool)
        .await?
        .ok_or_else(|| StorageError::Encryption(format!("Credential not found: {}", key)))?;

        let plaintext = self.crypto.decrypt(&row.0, &row.1)?;
        String::from_utf8(plaintext)
            .map_err(|e| StorageError::Encryption(format!("Invalid UTF-8: {}", e)))
    }

    async fn delete(&self, user_id: Uuid, key: &str) -> Result<(), StorageError> {
        sqlx::query("DELETE FROM credentials WHERE user_id = ?1 AND key = ?2")
            .bind(user_id.to_string())
            .bind(key)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn list_keys(&self, user_id: Uuid) -> Result<Vec<String>, StorageError> {
        let rows: Vec<(String,)> =
            sqlx::query_as("SELECT key FROM credentials WHERE user_id = ?1 ORDER BY key")
                .bind(user_id.to_string())
                .fetch_all(&self.pool)
                .await?;
        Ok(rows.into_iter().map(|(k,)| k).collect())
    }

    async fn issue_temporary_token(
        &self,
        user_id: Uuid,
        credential_key: &str,
        ttl_seconds: u64,
    ) -> Result<String, StorageError> {
        let value = self.retrieve(user_id, credential_key).await?;
        let expiry = chrono::Utc::now().timestamp() + ttl_seconds as i64;
        let token_data = format!("{}|{}", value, expiry);
        let (ciphertext, nonce) = self.crypto.encrypt(token_data.as_bytes())?;

        use std::fmt::Write;
        let mut token = String::new();
        for b in &nonce {
            write!(token, "{:02x}", b).unwrap();
        }
        token.push(':');
        for b in &ciphertext {
            write!(token, "{:02x}", b).unwrap();
        }

        Ok(token)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_vault_crypto_roundtrip() {
        let crypto = VaultCrypto::from_secret("test-secret-key");
        let plaintext = b"my-api-key-12345";

        let (ciphertext, nonce) = crypto.encrypt(plaintext).unwrap();
        assert_ne!(ciphertext, plaintext);

        let decrypted = crypto.decrypt(&ciphertext, &nonce).unwrap();
        assert_eq!(decrypted, plaintext);
    }

    #[test]
    fn test_vault_crypto_different_nonces() {
        let crypto = VaultCrypto::from_secret("test-secret");
        let plaintext = b"same-plaintext";

        let (ct1, n1) = crypto.encrypt(plaintext).unwrap();
        let (ct2, n2) = crypto.encrypt(plaintext).unwrap();

        // Different nonces → different ciphertexts
        assert_ne!(n1, n2);
        assert_ne!(ct1, ct2);

        // Both decrypt to the same plaintext
        assert_eq!(crypto.decrypt(&ct1, &n1).unwrap(), plaintext);
        assert_eq!(crypto.decrypt(&ct2, &n2).unwrap(), plaintext);
    }

    #[test]
    fn test_vault_crypto_wrong_key() {
        let crypto1 = VaultCrypto::from_secret("key-one");
        let crypto2 = VaultCrypto::from_secret("key-two");

        let (ciphertext, nonce) = crypto1.encrypt(b"secret").unwrap();
        assert!(crypto2.decrypt(&ciphertext, &nonce).is_err());
    }

    /// Builds an in-memory SQLite vault with a single shared connection so the
    /// in-memory database survives across queries.
    async fn memory_vault() -> SqliteCredentialVault {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("connect in-memory sqlite");
        crate::migration::run_sqlite_migrations(&pool)
            .await
            .expect("run migrations");
        SqliteCredentialVault::new(pool, "test-vault-secret")
    }

    #[tokio::test]
    async fn draft_profiles_use_an_owner_scoped_vault_namespace() {
        let vault = memory_vault().await;
        let alice = Uuid::now_v7();
        let bob = Uuid::now_v7();
        for id in [alice, bob] {
            sqlx::query(
                "INSERT INTO users (id, email, username, password_hash, created_at, updated_at)
                 VALUES (?1, ?1, ?1, 'fixture', 'now', 'now')",
            )
            .bind(id.to_string())
            .execute(&vault.pool)
            .await
            .unwrap();
        }

        assert!(vault.draft_profile(alice).await.unwrap().is_none());
        assert!(!vault
            .save_draft_profile(alice, "groq", "alpha", None)
            .await
            .unwrap());
        assert!(vault
            .save_draft_profile(alice, "groq", "alpha", Some("alice-fixture"))
            .await
            .unwrap());
        assert!(vault.draft_profile(bob).await.unwrap().is_none());
        assert!(vault
            .save_draft_profile(bob, "groq", "alpha", Some("bob-fixture"))
            .await
            .unwrap());
        assert!(!vault
            .save_draft_profile(alice, "openai", "beta", None)
            .await
            .unwrap());
        assert!(vault
            .save_draft_profile(alice, "groq", "alpha-v2", None)
            .await
            .unwrap());
        let profile = vault.draft_profile(alice).await.unwrap().unwrap();
        assert_eq!(
            (
                profile.provider.as_str(),
                profile.model.as_str(),
                profile.api_key.as_str()
            ),
            ("groq", "alpha-v2", "alice-fixture")
        );
        assert!(vault
            .save_draft_profile(alice, "openai", "beta", Some("alice-replacement-fixture"))
            .await
            .unwrap());
        let profile = vault.draft_profile(alice).await.unwrap().unwrap();
        assert_eq!(
            (
                profile.provider.as_str(),
                profile.model.as_str(),
                profile.api_key.as_str()
            ),
            ("openai", "beta", "alice-replacement-fixture")
        );
        assert!(vault.list_keys(alice).await.unwrap().is_empty());
        assert!(vault.retrieve(alice, "draft_model_profiles").await.is_err());

        let (ciphertext, nonce): (Vec<u8>, Vec<u8>) = sqlx::query_as(
            "SELECT encrypted_api_key, nonce FROM draft_model_profiles WHERE user_id = ?1",
        )
        .bind(alice.to_string())
        .fetch_one(&vault.pool)
        .await
        .unwrap();
        assert!(!ciphertext
            .windows(profile.api_key.len())
            .any(|w| w == profile.api_key.as_bytes()));
        assert_eq!(nonce.len(), 12);
        // The credential cannot be reused through a provider change in storage.
        sqlx::query("UPDATE draft_model_profiles SET provider = 'groq' WHERE user_id = ?1")
            .bind(alice.to_string())
            .execute(&vault.pool)
            .await
            .unwrap();
        assert!(vault.draft_profile(alice).await.is_err());
        vault.delete_draft_profile(alice).await.unwrap();
        vault.delete_draft_profile(alice).await.unwrap();
        assert!(vault.draft_profile(alice).await.unwrap().is_none());
        assert_eq!(
            vault.draft_profile(bob).await.unwrap().unwrap().api_key,
            "bob-fixture"
        );
        sqlx::query("DELETE FROM users WHERE id = ?1")
            .bind(bob.to_string())
            .execute(&vault.pool)
            .await
            .unwrap();
        assert!(vault.draft_profile(bob).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn test_vault_is_isolated_per_user() {
        let vault = memory_vault().await;
        let alice = Uuid::now_v7();
        let bob = Uuid::now_v7();

        // Both users store a credential under the SAME key name.
        vault.store(alice, "api_key", "alice-secret").await.unwrap();
        vault.store(bob, "api_key", "bob-secret").await.unwrap();

        // Each user retrieves only their own value.
        assert_eq!(
            vault.retrieve(alice, "api_key").await.unwrap(),
            "alice-secret"
        );
        assert_eq!(vault.retrieve(bob, "api_key").await.unwrap(), "bob-secret");

        // A user cannot read a key they never stored.
        assert!(vault.retrieve(alice, "bob_only").await.is_err());

        // list_keys is scoped per user.
        assert_eq!(vault.list_keys(alice).await.unwrap(), vec!["api_key"]);
        assert_eq!(vault.list_keys(bob).await.unwrap(), vec!["api_key"]);
    }

    #[tokio::test]
    async fn test_vault_delete_only_affects_owner() {
        let vault = memory_vault().await;
        let alice = Uuid::now_v7();
        let bob = Uuid::now_v7();

        vault
            .store(alice, "shared_name", "alice-secret")
            .await
            .unwrap();
        vault.store(bob, "shared_name", "bob-secret").await.unwrap();

        // Alice deletes her key; Bob's identically-named key is untouched.
        vault.delete(alice, "shared_name").await.unwrap();

        assert!(vault.retrieve(alice, "shared_name").await.is_err());
        assert_eq!(
            vault.retrieve(bob, "shared_name").await.unwrap(),
            "bob-secret"
        );
    }
}
