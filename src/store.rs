use futures::StreamExt;
use rusqlite::{Connection, OptionalExtension, params};
use s3s::{S3Result, dto::StreamingBlob, s3_error};
use serde::{Deserialize, Serialize};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

pub const BUFFER: usize = 1024 * 1024;
pub fn internal(e: impl std::fmt::Display) -> s3s::S3Error {
    eprintln!("storage: {e}");
    s3_error!(InternalError, "Storage operation failed")
}
pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Attrs {
    pub content_type: Option<String>,
    pub metadata: Option<std::collections::HashMap<String, String>>,
    pub cache_control: Option<String>,
    pub content_disposition: Option<String>,
    pub content_encoding: Option<String>,
    pub content_language: Option<String>,
    #[serde(default)]
    pub multipart_algorithm: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Object {
    pub key: String,
    pub blob: String,
    pub size: i64,
    pub etag: String,
    pub modified: i64,
    pub attrs: Attrs,
    #[serde(default)]
    pub checks: crate::checks::Checks,
}
#[derive(Clone)]
pub struct Store {
    pub root: Arc<PathBuf>,
    db: Arc<Mutex<Connection>>,
    pub durable: bool,
}
pub struct Pending {
    pub path: PathBuf,
    pub object: Object,
}
impl Pending {
    pub fn keep(mut self) {
        self.path.clear();
    }
}
impl Drop for Pending {
    fn drop(&mut self) {
        if !self.path.as_os_str().is_empty() {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}
impl Store {
    pub fn open(root: PathBuf, durable: bool) -> S3Result<Self> {
        std::fs::create_dir_all(root.join("blobs")).map_err(internal)?;
        let db = Connection::open(root.join("index.sqlite3")).map_err(internal)?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON;
          CREATE TABLE IF NOT EXISTS buckets(name TEXT PRIMARY KEY, created INTEGER NOT NULL);
          CREATE TABLE IF NOT EXISTS objects(bucket TEXT NOT NULL REFERENCES buckets(name), key TEXT NOT NULL, value TEXT NOT NULL, PRIMARY KEY(bucket,key));
          CREATE TABLE IF NOT EXISTS uploads(id TEXT PRIMARY KEY, bucket TEXT NOT NULL REFERENCES buckets(name), key TEXT NOT NULL, attrs TEXT NOT NULL, created INTEGER NOT NULL);
          CREATE TABLE IF NOT EXISTS parts(upload TEXT NOT NULL REFERENCES uploads(id) ON DELETE CASCADE, number INTEGER NOT NULL, value TEXT NOT NULL, PRIMARY KEY(upload,number));").map_err(internal)?;
        // Only unreferenced immutable blobs are garbage. No in-flight transfers exist at startup.
        let mut referenced = std::collections::HashSet::new();
        for table in ["objects", "parts"] {
            let mut stmt = db
                .prepare(&format!("SELECT value FROM {table}"))
                .map_err(internal)?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(internal)?;
            for row in rows {
                let obj: Object =
                    serde_json::from_str(&row.map_err(internal)?).map_err(internal)?;
                referenced.insert(obj.blob);
            }
        }
        for entry in std::fs::read_dir(root.join("blobs")).map_err(internal)? {
            let entry = entry.map_err(internal)?;
            if !referenced.contains(&entry.file_name().to_string_lossy().into_owned()) {
                std::fs::remove_file(entry.path()).map_err(internal)?;
            }
        }
        Ok(Self {
            root: Arc::new(root),
            db: Arc::new(Mutex::new(db)),
            durable,
        })
    }
    pub async fn db<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Connection) -> S3Result<T> + Send + 'static,
    ) -> S3Result<T> {
        let db = self.db.clone();
        tokio::task::spawn_blocking(move || f(&mut *db.lock().map_err(internal)?))
            .await
            .map_err(internal)?
    }
    pub fn check_bucket(db: &Connection, bucket: &str) -> S3Result<()> {
        if !db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM buckets WHERE name=?)",
                [bucket],
                |r| r.get::<_, bool>(0),
            )
            .map_err(internal)?
        {
            return Err(s3_error!(NoSuchBucket));
        }
        Ok(())
    }
    pub fn object(db: &Connection, bucket: &str, key: &str) -> S3Result<Object> {
        Self::check_bucket(db, bucket)?;
        let s: Option<String> = db
            .query_row(
                "SELECT value FROM objects WHERE bucket=? AND key=?",
                params![bucket, key],
                |r| r.get(0),
            )
            .optional()
            .map_err(internal)?;
        serde_json::from_str(&s.ok_or_else(|| s3_error!(NoSuchKey))?).map_err(internal)
    }
    pub fn upload(db: &Connection, bucket: &str, key: &str, id: &str) -> S3Result<Attrs> {
        let s: Option<String> = db
            .query_row(
                "SELECT attrs FROM uploads WHERE id=? AND bucket=? AND key=?",
                params![id, bucket, key],
                |r| r.get(0),
            )
            .optional()
            .map_err(internal)?;
        serde_json::from_str(&s.ok_or_else(|| s3_error!(NoSuchUpload))?).map_err(internal)
    }
    pub fn validate_key(key: &str) -> S3Result<()> {
        if key.is_empty() || key.len() > 1024 {
            return Err(s3_error!(
                InvalidArgument,
                "Key must contain 1–1024 UTF-8 bytes"
            ));
        }
        Ok(())
    }
    pub async fn receive(
        &self,
        mut body: StreamingBlob,
        length: Option<i64>,
        md5: Option<String>,
        attrs: Attrs,
        key: String,
        mut checks: Option<crate::checks::CheckInput>,
    ) -> S3Result<Pending> {
        Self::validate_key(&key)?;
        let id = uuid::Uuid::new_v4().to_string();
        let path = self.root.join("blobs").join(&id);
        let mut pending = Pending {
            path: path.clone(),
            object: Object {
                key,
                blob: id,
                size: 0,
                etag: String::new(),
                modified: now(),
                attrs,
                checks: Default::default(),
            },
        };
        use tokio::io::{AsyncWriteExt, BufWriter};
        let file = tokio::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .await
            .map_err(internal)?;
        let mut out = BufWriter::with_capacity(BUFFER, file);
        let mut hash = blake3::Hasher::new();
        use md5::{Digest, Md5};
        let mut md5_hash = md5.as_ref().map(|_| Md5::new());
        while let Some(chunk) = body.next().await {
            let chunk = chunk.map_err(|e| {
                if let Some(e) = e.downcast_ref::<s3s::stream::upload_stream::UploadStreamError>() {
                    return s3s::S3Error::new(e.to_s3_error_code());
                }
                if e.is::<s3s::BodySizeLimitExceeded>() {
                    return s3_error!(EntityTooLarge);
                }
                s3_error!(IncompleteBody)
            })?;
            pending.object.size += chunk.len() as i64;
            if pending.object.size > 5 * 1024_i64.pow(3)
                || length.is_some_and(|n| pending.object.size > n)
            {
                return Err(s3_error!(EntityTooLarge));
            }
            hash.update(&chunk);
            if let Some(c) = &mut checks {
                c.update(&chunk);
            }
            if let Some(h) = &mut md5_hash {
                h.update(&chunk);
            }
            out.write_all(&chunk).await.map_err(internal)?;
        }
        if length.is_some_and(|n| n != pending.object.size) {
            return Err(s3_error!(IncompleteBody));
        }
        if let (Some(expected), Some(h)) = (md5, md5_hash) {
            use base64::Engine;
            if base64::engine::general_purpose::STANDARD.encode(h.finalize()) != expected {
                return Err(s3_error!(BadDigest));
            }
        }
        if let Some(c) = checks {
            pending.object.checks = c.finish()?;
        }
        out.flush().await.map_err(internal)?;
        if self.durable {
            out.get_ref().sync_all().await.map_err(internal)?;
            self.sync_dir().await?;
        }
        pending.object.etag = hash.finalize().to_hex().to_string();
        Ok(pending)
    }
    pub async fn sync_dir(&self) -> S3Result<()> {
        let root = self.root.clone();
        tokio::task::spawn_blocking(move || std::fs::File::open(root.join("blobs"))?.sync_all())
            .await
            .map_err(internal)?
            .map_err(internal)
    }
    pub fn publish(db: &Connection, bucket: &str, object: &Object) -> S3Result<Option<Object>> {
        Self::check_bucket(db, bucket)?;
        let old = match Self::object(db, bucket, &object.key) {
            Ok(x) => Some(x),
            Err(e) if e.code() == &s3s::S3ErrorCode::NoSuchKey => None,
            Err(e) => return Err(e),
        };
        db.execute("INSERT INTO objects VALUES(?,?,?) ON CONFLICT(bucket,key) DO UPDATE SET value=excluded.value", params![bucket,object.key,serde_json::to_string(object).map_err(internal)?]).map_err(internal)?;
        Ok(old)
    }
    pub fn remove_blob(&self, old: Option<Object>) {
        if let Some(o) = old {
            let _ = std::fs::remove_file(self.root.join("blobs").join(o.blob));
        }
    }
}
