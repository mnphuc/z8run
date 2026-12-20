use super::*;
use crate::{postgres::PgStorage, repository::FlowRepository, sqlite::SqliteStorage};
use std::sync::Arc;

const KEY: [u8; 32] = [0x5e; 32];
const FIXTURE: &str = "fixture_for_encrypted_durable_grants";

fn metadata(scope: GoogleGrantScope, seconds: i64) -> GoogleGrantMetadata {
    GoogleGrantMetadata {
        id: Uuid::now_v7(),
        scope,
        expires_epoch: chrono::Utc::now().timestamp() + seconds,
    }
}

macro_rules! verify_store {
    ($db:ty,$pool:ident,$backend:ident,$open:expr,$reopen_pool:expr,$has_ten:expr) => {{
        let owner=Uuid::now_v7();
        let other=Uuid::now_v7();
        for id in [owner, other] {
            // The fixture row has no usable account credential.
            sqlx::query::<$db>("INSERT INTO users(id,email,username,password_hash,roles,created_at,updated_at) VALUES($1,$2,$3,'fixture','user',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)")
                .bind(id.to_string()).bind(format!("{id}@example.test")).bind(format!("grant-{id}"))
                .execute(&$pool).await.unwrap();
        }
        let store=$backend.open_google_grants(&KEY).await.unwrap();
        assert!($backend.open_google_grants(&[0x33;32]).await.is_err());
        let first=metadata(GoogleGrantScope::SheetsRead,90);
        let second=metadata(GoogleGrantScope::SheetsRead,120);
        assert!(store.insert(owner, &first, FIXTURE).await.unwrap());
        assert!(store.insert(owner, &second, FIXTURE).await.unwrap());
        let ciphertexts: Vec<Vec<u8>> = sqlx::query_scalar::<$db, Vec<u8>>(
            "SELECT envelope FROM google_online_grants WHERE owner_id=$1 ORDER BY expires_epoch"
        ).bind(owner.to_string()).fetch_all(&$pool).await.unwrap();
        assert_eq!(ciphertexts.len(),2);
        assert_ne!(&ciphertexts[0][..NONCE_LEN],&ciphertexts[1][..NONCE_LEN]);
        assert!(ciphertexts.iter().all(|encrypted| !encrypted.windows(FIXTURE.len()).any(|part| part == FIXTURE.as_bytes())));

        drop(store);
        let new_pool = $reopen_pool.await.unwrap();
        let reopened = $open(new_pool.clone(), &KEY).await.unwrap();
        assert_eq!(reopened.resolve(owner, first.id, first.scope).await.unwrap().as_deref(),Some(FIXTURE));
        assert_eq!(reopened.list(owner).await.unwrap().len(),2);
        assert!(reopened.list(other).await.unwrap().is_empty());
        assert!(reopened.resolve(other, first.id, first.scope).await.unwrap().is_none());
        assert!(reopened.resolve(owner, first.id, GoogleGrantScope::CalendarOwnedEventsRead).await.unwrap().is_none());
        assert!(!reopened.remove(other, first.id).await.unwrap());

        // Swapping only ciphertext, then altering only expiry and owner, cannot authenticate.
        sqlx::query::<$db>("UPDATE google_online_grants SET envelope=$1 WHERE id=$2")
            .bind(&ciphertexts[1]).bind(first.id.to_string()).execute(&new_pool).await.unwrap();
        assert!(reopened.resolve(owner, first.id, first.scope).await.is_err());
        sqlx::query::<$db>("UPDATE google_online_grants SET envelope=$1,expires_epoch=expires_epoch+7 WHERE id=$2")
            .bind(&ciphertexts[0]).bind(first.id.to_string()).execute(&new_pool).await.unwrap();
        assert!(reopened.resolve(owner, first.id, first.scope).await.is_err());
        sqlx::query::<$db>("UPDATE google_online_grants SET expires_epoch=expires_epoch-7,owner_id=$1,capability=2 WHERE id=$2")
            .bind(other.to_string()).bind(first.id.to_string()).execute(&new_pool).await.unwrap();
        assert!(reopened.resolve(other, first.id, GoogleGrantScope::CalendarOwnedEventsRead).await.is_err());
        assert!(reopened.remove(other, first.id).await.unwrap());
        assert!(reopened.remove(owner, second.id).await.unwrap());

        let short=metadata(GoogleGrantScope::CalendarOwnedEventsRead,2);
        assert!(reopened.insert(owner, &short, FIXTURE).await.unwrap());
        assert!(reopened.resolve(owner, short.id, short.scope).await.unwrap().is_none());
        sqlx::query::<$db>("UPDATE google_online_grants SET expires_epoch=1 WHERE id=$1")
            .bind(short.id.to_string()).execute(&new_pool).await.unwrap();
        reopened.prune().await.unwrap();
        let expired: i64 = sqlx::query_scalar::<$db, i64>("SELECT COUNT(*) FROM google_online_grants WHERE id=$1")
            .bind(short.id.to_string()).fetch_one(&new_pool).await.unwrap();
        assert_eq!(expired,0);
        let too_long=metadata(GoogleGrantScope::SheetsRead, MAX_TTL_SECONDS+30);
        assert!(!reopened.insert(owner, &too_long, FIXTURE).await.unwrap());

        // Two independently opened managers share one DB quota even during races.
        let a=Arc::new(reopened);
        let b=Arc::new($backend.open_google_grants(&KEY).await.unwrap());
        let mut jobs=tokio::task::JoinSet::new();
        for i in 0..(MAX_OWNER+4) {
            let store=if i%2 == 0 { a.clone() } else { b.clone() };
            jobs.spawn(async move {
                store.insert(owner, &metadata(GoogleGrantScope::SheetsRead,90), FIXTURE).await.unwrap()
            });
        }
        let mut accepted=0;
        while let Some(job)=jobs.join_next().await {
            if job.unwrap() { accepted+=1; }
        }
        assert_eq!(accepted, MAX_OWNER);
        assert_eq!(b.list(owner).await.unwrap().len(),MAX_OWNER as usize);

        // Downgrading the marker is never an auto-rotation. The database remains intact.
        $backend.migrate().await.unwrap();
        let versions: Vec<i64> = sqlx::query_scalar::<$db, i64>(
            "SELECT CAST(version AS BIGINT) FROM schema_migrations WHERE version IN (9,10,12) ORDER BY version"
        ).fetch_all(&new_pool).await.unwrap();
        assert_eq!(versions,if $has_ten { vec![9,10,12] } else { vec![9,12] });
        for id in [owner,other] {
            sqlx::query::<$db>("DELETE FROM users WHERE id=$1")
                .bind(id.to_string()).execute(&new_pool).await.unwrap();
        }
        let remaining: i64 = sqlx::query_scalar::<$db,i64>(
            "SELECT COUNT(*) FROM google_online_grants WHERE owner_id=$1"
        ).bind(owner.to_string()).fetch_one(&new_pool).await.unwrap();
        assert_eq!(remaining,0);
        new_pool.close().await;
    }};
}

#[tokio::test]
async fn sqlite_encrypted_grants_reopen_without_exposing_tokens_and_enforce_quota() {
    let temp = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}/fixture.db?mode=rwc", temp.path().display());
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(4)
        .connect(&url)
        .await
        .unwrap();
    let storage = SqliteStorage::from_pool(pool.clone());
    storage.migrate().await.unwrap();
    verify_store!(
        sqlx::Sqlite,
        pool,
        storage,
        GoogleGrantStore::sqlite,
        sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(4)
            .connect(&url),
        false
    );
    pool.close().await;
}

#[tokio::test]
async fn postgres_encrypted_grants_reopen_without_exposing_tokens_and_enforce_quota() {
    let Ok(url) = std::env::var("Z8_TEST_POSTGRES_URL") else {
        eprintln!("No disposable PostgreSQL URL supplied, skipping this backend");
        return;
    };
    assert!(
        url.rsplit('/')
            .next()
            .unwrap()
            .split('?')
            .next()
            .unwrap()
            .ends_with("_test"),
        "Refusing to use a database not named *_test"
    );
    let storage = PgStorage::new(&url).await.unwrap();
    storage.migrate().await.unwrap();
    let pool = storage.pool().clone();
    verify_store!(
        sqlx::Postgres,
        pool,
        storage,
        GoogleGrantStore::postgres,
        sqlx::PgPool::connect(&url),
        true
    );
}

#[tokio::test]
async fn sqlite_grant_survives_closing_all_connections_and_reopening_the_database() {
    let temp = tempfile::tempdir().unwrap();
    let url = format!(
        "sqlite://{}/restart-fixture.db?mode=rwc",
        temp.path().display()
    );
    let before = SqliteStorage::new(&url).await.unwrap();
    before.migrate().await.unwrap();
    let owner = Uuid::now_v7();
    sqlx::query("INSERT INTO users(id,email,username,password_hash,roles,created_at,updated_at) VALUES(?1,'restart@example.test','restart-fixture','fixture','user',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)")
        .bind(owner.to_string()).execute(before.pool()).await.unwrap();
    let grant = metadata(GoogleGrantScope::SheetsRead, 90);
    let store = before.open_google_grants(&KEY).await.unwrap();
    assert!(store.insert(owner, &grant, FIXTURE).await.unwrap());
    drop(store);
    before.pool().close().await;
    drop(before);

    let after = SqliteStorage::new(&url).await.unwrap();
    after.migrate().await.unwrap();
    let store = after.open_google_grants(&KEY).await.unwrap();
    assert_eq!(
        store
            .resolve(owner, grant.id, grant.scope)
            .await
            .unwrap()
            .as_deref(),
        Some(FIXTURE)
    );
    drop(store);
    after.pool().close().await;
}
