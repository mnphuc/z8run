use super::*;
use crate::{postgres::PgStorage, repository::FlowRepository, sqlite::SqliteStorage};
use zeroize::Zeroizing;

const KEY: [u8; 32] = [0x62; 32];
const ACCESS: &str = "test_material_access";
const REFRESH: &str = "test_material_refresh";
const ROTATED: &str = "test_material_rotated";

fn material(access_epoch: i64, refresh: &str) -> RefreshMaterial {
    RefreshMaterial {
        access_epoch,
        access: Zeroizing::new(ACCESS.into()),
        refresh: Zeroizing::new(refresh.into()),
    }
}

macro_rules! verify {
    ($db:ty,$pool:expr,$open:expr,$migrate:expr) => {{
        let pool = $pool;
        // Emulate a populated V12 deployment upgrading to V13.
        sqlx::query::<$db>("DROP TABLE IF EXISTS google_refresh_grants").execute(pool).await.unwrap();
        sqlx::query::<$db>("DELETE FROM schema_migrations WHERE version=13").execute(pool).await.unwrap();
        let owner = Uuid::new_v4();
        let account = owner.to_string();
        sqlx::query::<$db>("INSERT INTO users(id,email,username,password_hash,roles,created_at,updated_at) VALUES($1,$2,$3,'fixture','user',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)")
            .bind(&account).bind(format!("{account}@example.test")).bind(&account).execute(pool).await.unwrap();
        let store = $open.await.unwrap();
        let now = chrono::Utc::now().timestamp();
        let online = GoogleGrantMetadata { id: Uuid::new_v4(), scope: GoogleGrantScope::SheetsRead, expires_epoch: now+60 };
        assert!(store.insert(owner,&online,ACCESS).await.unwrap());
        drop(store);
        $migrate.await.unwrap();
        $migrate.await.unwrap();
        let store = $open.await.unwrap();
        let peer = $open.await.unwrap();
        assert_eq!(store.resolve(owner,online.id,online.scope).await.unwrap().as_deref(),Some(ACCESS));
        let grant = GoogleGrantMetadata { id: Uuid::new_v4(), scope: GoogleGrantScope::SheetsRead, expires_epoch: now+120 };
        assert!(store.insert_refresh(owner,&grant,&material(now-2,REFRESH)).await.unwrap());
        let stored: Vec<u8> = sqlx::query_scalar::<$db,Vec<u8>>("SELECT envelope FROM google_refresh_grants WHERE id=$1")
            .bind(grant.id.to_string()).fetch_one(pool).await.unwrap();
        for token in [ACCESS,REFRESH] { assert!(!stored.windows(token.len()).any(|bytes| bytes==token.as_bytes())); }
        assert!(matches!(store.read_or_claim(Uuid::new_v4(),grant.id,grant.scope).await.unwrap(),GrantRead::Missing));
        assert!(matches!(store.read_or_claim(owner,grant.id,GoogleGrantScope::CalendarOwnedEventsRead).await.unwrap(),GrantRead::Missing));

        let (a,b) = tokio::join!(store.read_or_claim(owner,grant.id,grant.scope),peer.read_or_claim(owner,grant.id,grant.scope));
        let lease = match (a.unwrap(),b.unwrap()) {
            (GrantRead::Claimed(lease),GrantRead::Busy) | (GrantRead::Busy,GrantRead::Claimed(lease)) => lease,
            _ => panic!("exactly one API manager must get the refresh lease"),
        };
        assert_eq!(*lease.material.refresh,REFRESH);

        // Simulate an expired worker claim with a delayed old response.
        sqlx::query::<$db>("UPDATE google_refresh_grants SET retry_epoch=1 WHERE id=$1")
            .bind(grant.id.to_string()).execute(pool).await.unwrap();
        let GrantRead::Claimed(new_lease) = peer.read_or_claim(owner,grant.id,grant.scope).await.unwrap() else { panic!("retry is allowed after the lease expires") };
        assert!(!store.finish_refresh(&lease,grant.expires_epoch,&material(now+40,ROTATED)).await.unwrap());
        store.invalidate_refresh(&lease).await.unwrap();
        assert!(peer.finish_refresh(&new_lease,grant.expires_epoch-5,&material(now+40,ROTATED)).await.unwrap());
        assert!(matches!(store.read_or_claim(owner,grant.id,grant.scope).await.unwrap(),GrantRead::Access(token) if token==ACCESS));
        assert!(!peer.finish_refresh(&new_lease,grant.expires_epoch-5,&material(now+40,REFRESH)).await.unwrap());

        // Changing authenticated expiry or swapping envelopes is detected.
        sqlx::query::<$db>("UPDATE google_refresh_grants SET expires_epoch=expires_epoch+5 WHERE id=$1").bind(grant.id.to_string()).execute(pool).await.unwrap();
        assert!(store.read_or_claim(owner,grant.id,grant.scope).await.is_err());
        assert!(store.remove_refresh(owner,grant.id).await.unwrap());
        assert!(store.insert_refresh(owner,&grant,&material(now-2,REFRESH)).await.unwrap());
        let GrantRead::Claimed(lease) = store.read_or_claim(owner,grant.id,grant.scope).await.unwrap() else { panic!("expected lease") };
        assert!(peer.remove_refresh(owner,grant.id).await.unwrap());
        assert!(!store.finish_refresh(&lease,grant.expires_epoch,&material(now+40,ROTATED)).await.unwrap());
        assert!(matches!(store.read_or_claim(owner,grant.id,grant.scope).await.unwrap(),GrantRead::Missing));

        assert!(store.insert_refresh(owner,&grant,&material(now-2,REFRESH)).await.unwrap());
        sqlx::query::<$db>("UPDATE google_refresh_grants SET expires_epoch=1 WHERE id=$1").bind(grant.id.to_string()).execute(pool).await.unwrap();
        store.prune_refresh().await.unwrap();
        assert!(store.list_refresh(owner).await.unwrap().is_empty());
    }};
}

#[tokio::test]
async fn sqlite_refresh_lease_cas_rotation_disconnect_and_v12_migration() {
    let temp = tempfile::tempdir().unwrap();
    let url = format!(
        "sqlite://{}/refresh-cas.sqlite?mode=rwc",
        temp.path().display()
    );
    let db = SqliteStorage::new(&url).await.unwrap();
    db.migrate().await.unwrap();
    verify!(
        sqlx::Sqlite,
        db.pool(),
        db.open_google_grants(&KEY),
        db.migrate()
    );
}

#[tokio::test]
async fn postgres_refresh_lease_cas_rotation_disconnect_and_v12_migration() {
    let Ok(url) = std::env::var("Z8_TEST_REFRESH_POSTGRES_URL") else {
        eprintln!("Skipping PostgreSQL refresh test: supply a dedicated disposable database");
        return;
    };
    assert!(
        url.rsplit('/').next().unwrap().ends_with("refresh_test"),
        "Refusing a database not ending refresh_test"
    );
    let db = PgStorage::new(&url).await.unwrap();
    db.migrate().await.unwrap();
    verify!(
        sqlx::Postgres,
        db.pool(),
        db.open_google_grants(&KEY),
        db.migrate()
    );
}
