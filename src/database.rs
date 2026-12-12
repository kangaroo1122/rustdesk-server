use async_trait::async_trait;
use hbb_common::{log, ResultType};
use sqlx::{
    sqlite::SqliteConnectOptions, ConnectOptions, Connection, Error as SqlxError, Row,
    SqliteConnection,
};
use std::{ops::DerefMut, str::FromStr};

type Pool = deadpool::managed::Pool<DbPool>;

pub struct DbPool {
    url: String,
}

#[async_trait]
impl deadpool::managed::Manager for DbPool {
    type Type = SqliteConnection;
    type Error = SqlxError;
    async fn create(&self) -> Result<SqliteConnection, SqlxError> {
        let mut opt = SqliteConnectOptions::from_str(&self.url)?.create_if_missing(true);
        opt.log_statements(log::LevelFilter::Debug);
        SqliteConnection::connect_with(&opt).await
    }
    async fn recycle(
        &self,
        obj: &mut SqliteConnection,
    ) -> deadpool::managed::RecycleResult<SqlxError> {
        Ok(obj.ping().await?)
    }
}

#[derive(Clone)]
pub struct Database {
    pool: Pool,
}

#[derive(sqlx::FromRow)]
pub struct Peer {
    pub guid: Vec<u8>,
    pub uuid: Vec<u8>,
    pub pk: Vec<u8>,
    pub info: String,
}

#[derive(Clone, Debug, sqlx::FromRow)]
pub(crate) struct RegistryPeer {
    pub guid: Vec<u8>,
    pub id: String,
    pub uuid: Vec<u8>,
    pub pk: Vec<u8>,
    pub created_at: String,
    pub status: Option<i64>,
    pub note: Option<String>,
    pub info: String,
}

impl Database {
    pub async fn new(url: &str) -> ResultType<Database> {
        let n: usize = std::env::var("MAX_DATABASE_CONNECTIONS")
            .ok()
            .and_then(|s| s.parse().ok())
            .filter(|n| *n > 0)
            .unwrap_or(1);
        log::debug!("MAX_DATABASE_CONNECTIONS={}", n);
        let pool = Pool::new(
            DbPool {
                url: url.to_owned(),
            },
            n,
        );
        let db = Database { pool };
        db.create_tables().await?;
        Ok(db)
    }

    async fn create_tables(&self) -> ResultType<()> {
        sqlx::query(
            "
            create table if not exists peer (
                guid blob primary key not null,
                id varchar(100) not null,
                uuid blob not null,
                pk blob not null,
                created_at datetime not null default(current_timestamp),
                user blob,
                status tinyint,
                note varchar(300),
                info text not null
            ) without rowid;
            create unique index if not exists index_peer_id on peer (id);
            create index if not exists index_peer_user on peer (user);
            create index if not exists index_peer_created_at on peer (created_at);
            create index if not exists index_peer_status on peer (status);
        ",
        )
        .execute(self.pool.get().await?.deref_mut())
        .await?;
        Ok(())
    }

    pub async fn get_peer(&self, id: &str) -> ResultType<Option<Peer>> {
        Ok(
            sqlx::query_as::<_, Peer>("select guid, uuid, pk, info from peer where id = ?")
                .bind(id)
                .fetch_optional(self.pool.get().await?.deref_mut())
                .await?,
        )
    }

    pub async fn insert_peer(
        &self,
        id: &str,
        uuid: &[u8],
        pk: &[u8],
        info: &str,
    ) -> ResultType<Vec<u8>> {
        let guid = uuid::Uuid::new_v4().as_bytes().to_vec();
        sqlx::query("insert into peer(guid, id, uuid, pk, info) values(?, ?, ?, ?, ?)")
            .bind(&guid)
            .bind(id)
            .bind(uuid)
            .bind(pk)
            .bind(info)
            .execute(self.pool.get().await?.deref_mut())
            .await?;
        Ok(guid)
    }

    pub async fn update_pk(&self, guid: &[u8], pk: &[u8], info: &str) -> ResultType<()> {
        let result = sqlx::query("update peer set pk=?, info=? where guid=?")
            .bind(pk)
            .bind(info)
            .bind(guid)
            .execute(self.pool.get().await?.deref_mut())
            .await?;
        if result.rows_affected() != 1 {
            hbb_common::bail!("Registered peer no longer exists");
        }
        Ok(())
    }

    pub async fn change_id(&self, guid: &[u8], old_id: &str, new_id: &str) -> ResultType<bool> {
        let result = sqlx::query("update peer set id=? where guid=? and id=?")
            .bind(new_id)
            .bind(guid)
            .bind(old_id)
            .execute(self.pool.get().await?.deref_mut())
            .await?;
        Ok(result.rows_affected() == 1)
    }

    pub(crate) async fn list_registry_peers(
        &self,
        page: u32,
        page_size: u32,
        keyword: &str,
    ) -> ResultType<Vec<RegistryPeer>> {
        let pattern = registry_keyword_pattern(keyword);
        let offset = i64::from(page - 1) * i64::from(page_size);
        let limit = i64::from(page_size);
        Ok(sqlx::query_as::<_, RegistryPeer>(
            "select guid, id, uuid, pk, created_at, status, note, info
             from peer
             where id like ? escape '\\'
             order by created_at desc, id asc
             limit ? offset ?",
        )
        .bind(pattern)
        .bind(limit)
        .bind(offset)
        .fetch_all(self.pool.get().await?.deref_mut())
        .await?)
    }

    pub(crate) async fn count_registry_peers(&self, keyword: &str) -> ResultType<u64> {
        let pattern = registry_keyword_pattern(keyword);
        let row = sqlx::query("select count(*) as total from peer where id like ? escape '\\'")
            .bind(pattern)
            .fetch_one(self.pool.get().await?.deref_mut())
            .await?;
        Ok(row.try_get::<i64, _>("total")?.max(0) as u64)
    }

    pub(crate) async fn get_registry_peer(&self, id: &str) -> ResultType<Option<RegistryPeer>> {
        Ok(sqlx::query_as::<_, RegistryPeer>(
            "select guid, id, uuid, pk, created_at, status, note, info from peer where id = ?",
        )
        .bind(id)
        .fetch_optional(self.pool.get().await?.deref_mut())
        .await?)
    }

    pub(crate) async fn delete_registry_peer(
        &self,
        guid: &[u8],
        id: &str,
        uuid: &[u8],
        pk: &[u8],
    ) -> ResultType<bool> {
        let result =
            sqlx::query("delete from peer where guid = ? and id = ? and uuid = ? and pk = ?")
                .bind(guid)
                .bind(id)
                .bind(uuid)
                .bind(pk)
                .execute(self.pool.get().await?.deref_mut())
                .await?;
        Ok(result.rows_affected() == 1)
    }
}

fn registry_keyword_pattern(keyword: &str) -> String {
    let escaped = keyword
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    format!("%{escaped}%")
}

#[cfg(test)]
mod tests {
    use super::*;
    use hbb_common::tokio;

    #[tokio::test]
    async fn concurrent_insert_and_read() {
        let path = std::env::temp_dir().join(format!("hbbs-{}.sqlite3", uuid::Uuid::new_v4()));
        let db = Database::new(path.to_str().unwrap()).await.unwrap();
        let mut jobs = Vec::new();
        for i in 0..100 {
            let db = db.clone();
            jobs.push(tokio::spawn(async move {
                let id = i.to_string();
                let guid = db
                    .insert_peer(&id, id.as_bytes(), b"pk", "{}")
                    .await
                    .unwrap();
                let peer = db.get_peer(&id).await.unwrap().unwrap();
                assert_eq!(peer.guid, guid);
                assert_eq!(peer.uuid, id.as_bytes());
            }));
        }
        for job in jobs {
            job.await.unwrap();
        }
        assert_eq!(db.count_registry_peers("").await.unwrap(), 100);
        drop(db);
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test]
    async fn failed_lookup_does_not_create_a_peer() {
        let db = Database::new("sqlite::memory:").await.unwrap();
        sqlx::query("drop table peer")
            .execute(db.pool.get().await.unwrap().deref_mut())
            .await
            .unwrap();
        let pm = crate::peer::PeerMap::with_database(db);
        assert!(pm.get_or("missing").await.is_err());
        assert!(!pm.is_in_memory("missing").await);
    }
}
