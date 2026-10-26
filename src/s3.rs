use crate::store::{Attrs, BUFFER, Object as Stored, Pending, Store, internal, now};
use rusqlite::params;
use s3s::{S3, S3Request, S3Response, S3Result, dto::*, s3_error};
use std::{
    io::{Seek, SeekFrom},
    time::{Duration, UNIX_EPOCH},
};
use tokio::io::AsyncReadExt;
use tokio_util::io::ReaderStream;

fn stamp(n: i64) -> Timestamp {
    Timestamp::from(UNIX_EPOCH + Duration::from_secs(n as u64))
}
fn tag(s: String) -> ETag {
    ETag::Strong(s)
}
fn check_conditions(
    obj: Option<&Stored>,
    yes: Option<&IfMatch>,
    no: Option<&IfNoneMatch>,
) -> S3Result<()> {
    if yes
        .is_some_and(|c| obj.is_none_or(|o| !c.is_any() && !c.matches_strong(&tag(o.etag.clone()))))
        || no.is_some_and(|c| {
            obj.is_some_and(|o| c.is_any() || c.matches_weak(&tag(o.etag.clone())))
        })
    {
        return Err(s3_error!(PreconditionFailed));
    }
    Ok(())
}
// Reject unsupported persistence/security promises instead of silently accepting
// an encryption, retention, public ACL, or tagging header and storing plain data.
fn supported_headers(headers: &http::HeaderMap) -> S3Result<()> {
    for (name, value) in headers {
        let name = name.as_str();
        if name.starts_with("x-amz-server-side-encryption")
            || name.starts_with("x-amz-copy-source-server-side-encryption")
            || name.starts_with("x-amz-object-lock")
            || name.starts_with("x-amz-grant-")
            || name.starts_with("x-amz-tagging")
            || name == "x-amz-bucket-object-lock-enabled"
            || (name == "x-amz-acl" && value != "private")
        {
            return Err(s3_error!(
                NotImplemented,
                "Encryption, retention, ACL grants, and tagging are not supported"
            ));
        }
        if name == "x-amz-storage-class" && value != "STANDARD" {
            return Err(s3_error!(InvalidStorageClass));
        }
    }
    Ok(())
}
impl Store {
    pub async fn listing(
        &self,
        bucket: String,
        prefix: String,
        delimiter: Option<String>,
        after: String,
        limit: i32,
    ) -> S3Result<(Vec<Object>, Vec<CommonPrefix>, Option<String>)> {
        if !(0..=1000).contains(&limit) {
            return Err(s3_error!(InvalidArgument));
        }
        self.db(move |db| {
            Store::check_bucket(db,&bucket)?;
            if limit==0 { return Ok((vec![],vec![],None)); }
            let mut stmt=db.prepare("SELECT key,value FROM objects WHERE bucket=? AND key>=? AND key>? ORDER BY key").map_err(internal)?;
            let mut rows=stmt.query(params![bucket,prefix,after]).map_err(internal)?;
            let mut objects=vec![]; let mut prefixes=vec![]; let mut last=String::new(); let mut count=0;
            while let Some(row)=rows.next().map_err(internal)? {
                let key:String=row.get(0).map_err(internal)?;
                if !key.starts_with(&prefix) { break; }
                let group=delimiter.as_ref().filter(|d|!d.is_empty()).and_then(|d|key[prefix.len()..].find(d).map(|i|key[..prefix.len()+i+d.len()].to_string()));
                let entry=group.as_ref().unwrap_or(&key);
                if entry<=&after || entry==&last { continue; }
                if count==limit { return Ok((objects,prefixes,Some(last))); }
                last=entry.clone(); count+=1;
                if let Some(p)=group { prefixes.push(CommonPrefix{prefix:Some(p)}); }
                else { let obj:Stored=serde_json::from_str(&row.get::<_,String>(1).map_err(internal)?).map_err(internal)?;
                    objects.push(Object { key:Some(key),size:Some(obj.size),e_tag:Some(tag(obj.etag)),last_modified:Some(stamp(obj.modified)),storage_class:Some(ObjectStorageClass::from_static("STANDARD")),..Default::default() }); }
            }
            Ok((objects,prefixes,None))
        }).await
    }
}
#[async_trait::async_trait]
impl S3 for Store {
    async fn create_bucket(
        &self,
        req: S3Request<CreateBucketInput>,
    ) -> S3Result<S3Response<CreateBucketOutput>> {
        supported_headers(&req.headers)?;
        let bucket = req.input.bucket;
        if bucket.len() < 3
            || bucket.len() > 63
            || !bucket
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-' || c == b'.')
            || !bucket.as_bytes()[0].is_ascii_alphanumeric()
            || !bucket.as_bytes()[bucket.len() - 1].is_ascii_alphanumeric()
            || bucket.contains("..")
            || bucket.parse::<std::net::Ipv4Addr>().is_ok()
        {
            return Err(s3_error!(InvalidBucketName));
        }
        self.db(move |db| {
            let n = db
                .execute(
                    "INSERT OR IGNORE INTO buckets VALUES(?,?)",
                    params![bucket, now()],
                )
                .map_err(internal)?;
            if n == 0 {
                return Err(s3_error!(BucketAlreadyOwnedByYou));
            }
            Ok(())
        })
        .await?;
        Ok(S3Response::new(CreateBucketOutput::default()))
    }
    async fn head_bucket(
        &self,
        req: S3Request<HeadBucketInput>,
    ) -> S3Result<S3Response<HeadBucketOutput>> {
        self.db(move |db| Store::check_bucket(db, &req.input.bucket))
            .await?;
        Ok(S3Response::new(HeadBucketOutput::default()))
    }
    async fn get_bucket_location(
        &self,
        req: S3Request<GetBucketLocationInput>,
    ) -> S3Result<S3Response<GetBucketLocationOutput>> {
        self.db(move |db| Store::check_bucket(db, &req.input.bucket))
            .await?;
        Ok(S3Response::new(GetBucketLocationOutput::default()))
    }
    async fn list_buckets(
        &self,
        _: S3Request<ListBucketsInput>,
    ) -> S3Result<S3Response<ListBucketsOutput>> {
        let buckets = self
            .db(|db| {
                let mut stmt = db
                    .prepare("SELECT name,created FROM buckets ORDER BY name")
                    .map_err(internal)?;
                let rows = stmt
                    .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
                    .map_err(internal)?;
                rows.map(|r| {
                    let (name, t) = r.map_err(internal)?;
                    Ok(Bucket {
                        name: Some(name),
                        creation_date: Some(stamp(t)),
                        ..Default::default()
                    })
                })
                .collect::<S3Result<Vec<_>>>()
            })
            .await?;
        Ok(S3Response::new(ListBucketsOutput {
            buckets: Some(buckets),
            ..Default::default()
        }))
    }
    async fn delete_bucket(
        &self,
        req: S3Request<DeleteBucketInput>,
    ) -> S3Result<S3Response<DeleteBucketOutput>> {
        self.db(move |db| {let b=req.input.bucket;Store::check_bucket(db,&b)?;
            let used:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM objects WHERE bucket=?) OR EXISTS(SELECT 1 FROM uploads WHERE bucket=?)",params![b,b],|r|r.get(0)).map_err(internal)?;
            if used {return Err(s3_error!(BucketNotEmpty));} db.execute("DELETE FROM buckets WHERE name=?",[b]).map_err(internal)?;Ok(()) }).await?;
        Ok(S3Response::new(DeleteBucketOutput::default()))
    }
    async fn put_object(
        &self,
        req: S3Request<PutObjectInput>,
    ) -> S3Result<S3Response<PutObjectOutput>> {
        supported_headers(&req.headers)?;
        let i = req.input;
        let checks = crate::checks_from!(i, req.trailing_headers)?;
        if i.server_side_encryption.is_some() {
            return Err(s3_error!(NotImplemented));
        }
        let b = i.bucket.clone();
        self.db(move |db| Store::check_bucket(db, &b)).await?;
        let attrs = Attrs {
            content_type: i.content_type,
            metadata: i.metadata,
            cache_control: i.cache_control,
            content_disposition: i.content_disposition,
            content_encoding: i.content_encoding,
            content_language: i.content_language,
            ..Default::default()
        };
        let pending = self
            .receive(
                i.body
                    .unwrap_or_else(|| StreamingBlob::from_bytes(bytes::Bytes::new())),
                i.content_length,
                i.content_md5,
                attrs,
                i.key,
                Some(checks),
            )
            .await?;
        let object = pending.object.clone();
        let etag = object.etag.clone();
        let checks = object.checks.clone();
        let old = self
            .db(move |db| {
                let old = Store::object(db, &i.bucket, &object.key).ok();
                check_conditions(old.as_ref(), i.if_match.as_ref(), i.if_none_match.as_ref())?;
                let old = Store::publish(db, &i.bucket, &object)?;
                pending.keep();
                Ok(old)
            })
            .await?;
        self.remove_blob(old);
        Ok(S3Response::new(PutObjectOutput {
            e_tag: Some(tag(etag)),
            checksum_crc32: checks.crc32,
            checksum_crc32c: checks.crc32c,
            checksum_sha1: checks.sha1,
            checksum_sha256: checks.sha256,
            checksum_crc64nvme: checks.crc64nvme,
            checksum_sha512: checks.sha512,
            checksum_md5: checks.md5,
            checksum_xxhash64: checks.xxhash64,
            checksum_xxhash3: checks.xxhash3,
            checksum_xxhash128: checks.xxhash128,
            ..Default::default()
        }))
    }
    async fn get_object(
        &self,
        req: S3Request<GetObjectInput>,
    ) -> S3Result<S3Response<GetObjectOutput>> {
        supported_headers(&req.headers)?;
        let mut i = req.input;
        if i.version_id.as_deref().is_some_and(|v| v != "null") {
            return Err(s3_error!(NoSuchVersion));
        }
        let root = self.root.clone();
        let (o, mut file) = self
            .db(move |db| {
                let o = Store::object(db, &i.bucket, &i.key)?;
                let f = std::fs::File::open(root.join("blobs").join(&o.blob)).map_err(internal)?;
                Ok((o, f))
            })
            .await?;
        if i.if_match
            .as_ref()
            .is_some_and(|c| !c.is_any() && !c.matches_strong(&tag(o.etag.clone())))
        {
            return Err(s3_error!(PreconditionFailed));
        }
        if i.if_none_match
            .as_ref()
            .is_some_and(|c| c.is_any() || c.matches_weak(&tag(o.etag.clone())))
        {
            return Err(s3_error!(NotModified));
        }
        if i.if_match.is_none()
            && i.if_unmodified_since
                .as_ref()
                .is_some_and(|t| stamp(o.modified) > *t)
        {
            return Err(s3_error!(PreconditionFailed));
        }
        if i.if_none_match.is_none()
            && i.if_modified_since
                .as_ref()
                .is_some_and(|t| stamp(o.modified) <= *t)
        {
            return Err(s3_error!(NotModified));
        }
        if let Some(value) = req.headers.get(http::header::IF_RANGE) {
            let matches = ETag::parse_http_header(value.as_bytes())
                .is_ok_and(|t| t.strong_cmp(&tag(o.etag.clone())))
                || value
                    .to_str()
                    .ok()
                    .and_then(|s| Timestamp::parse(TimestampFormat::HttpDate, s).ok())
                    .is_some_and(|t| stamp(o.modified) <= t);
            if !matches {
                i.range = None;
            }
        }
        let full = o.size as u64;
        let range = match i.range {
            Some(r) => r.check(full)?,
            None => 0..full,
        };
        file.seek(SeekFrom::Start(range.start)).map_err(internal)?;
        let length = range.end - range.start;
        let body =
            ReaderStream::with_capacity(tokio::fs::File::from_std(file).take(length), BUFFER);
        Ok(S3Response::new(GetObjectOutput {
            checksum_type: o
                .attrs
                .multipart_algorithm
                .as_ref()
                .map(|_| ChecksumType::from_static("COMPOSITE")),
            body: Some(StreamingBlob::wrap(body)),
            content_length: Some(length as i64),
            content_range: i
                .range
                .map(|_| format!("bytes {}-{}/{}", range.start, range.end - 1, full)),
            accept_ranges: Some("bytes".into()),
            checksum_crc32: if i.range.is_none() {
                o.checks.crc32
            } else {
                None
            },
            checksum_crc32c: if i.range.is_none() {
                o.checks.crc32c
            } else {
                None
            },
            checksum_sha1: if i.range.is_none() {
                o.checks.sha1
            } else {
                None
            },
            checksum_sha256: if i.range.is_none() {
                o.checks.sha256
            } else {
                None
            },
            checksum_crc64nvme: if i.range.is_none() {
                o.checks.crc64nvme
            } else {
                None
            },
            checksum_sha512: if i.range.is_none() {
                o.checks.sha512
            } else {
                None
            },
            checksum_md5: if i.range.is_none() {
                o.checks.md5
            } else {
                None
            },
            checksum_xxhash64: if i.range.is_none() {
                o.checks.xxhash64
            } else {
                None
            },
            checksum_xxhash3: if i.range.is_none() {
                o.checks.xxhash3
            } else {
                None
            },
            checksum_xxhash128: if i.range.is_none() {
                o.checks.xxhash128
            } else {
                None
            },
            e_tag: Some(tag(o.etag)),
            last_modified: Some(stamp(o.modified)),
            metadata: o.attrs.metadata,
            content_type: i.response_content_type.or(o.attrs.content_type),
            content_disposition: i
                .response_content_disposition
                .or(o.attrs.content_disposition),
            cache_control: i.response_cache_control.or(o.attrs.cache_control),
            content_encoding: i.response_content_encoding.or(o.attrs.content_encoding),
            content_language: i.response_content_language.or(o.attrs.content_language),
            ..Default::default()
        }))
    }
    async fn head_object(
        &self,
        req: S3Request<HeadObjectInput>,
    ) -> S3Result<S3Response<HeadObjectOutput>> {
        supported_headers(&req.headers)?;
        let i = req.input;
        if i.version_id.as_deref().is_some_and(|v| v != "null") {
            return Err(s3_error!(NoSuchVersion));
        }
        let o = self
            .db(move |db| Store::object(db, &i.bucket, &i.key))
            .await?;
        if i.if_match
            .as_ref()
            .is_some_and(|c| !c.is_any() && !c.matches_strong(&tag(o.etag.clone())))
        {
            return Err(s3_error!(PreconditionFailed));
        }
        let not_modified = i
            .if_none_match
            .as_ref()
            .is_some_and(|c| c.is_any() || c.matches_weak(&tag(o.etag.clone())));
        if i.if_match.is_none()
            && i.if_unmodified_since
                .as_ref()
                .is_some_and(|t| stamp(o.modified) > *t)
        {
            return Err(s3_error!(PreconditionFailed));
        }
        if not_modified
            || (i.if_none_match.is_none()
                && i.if_modified_since
                    .as_ref()
                    .is_some_and(|t| stamp(o.modified) <= *t))
        {
            return Err(s3_error!(NotModified));
        }
        let output = HeadObjectOutput {
            checksum_type: o
                .attrs
                .multipart_algorithm
                .as_ref()
                .map(|_| ChecksumType::from_static("COMPOSITE")),
            checksum_crc32: o.checks.crc32,
            checksum_crc32c: o.checks.crc32c,
            checksum_sha1: o.checks.sha1,
            checksum_sha256: o.checks.sha256,
            checksum_crc64nvme: o.checks.crc64nvme,
            checksum_sha512: o.checks.sha512,
            checksum_md5: o.checks.md5,
            checksum_xxhash64: o.checks.xxhash64,
            checksum_xxhash3: o.checks.xxhash3,
            checksum_xxhash128: o.checks.xxhash128,
            content_length: Some(o.size),
            e_tag: Some(tag(o.etag)),
            last_modified: Some(stamp(o.modified)),
            metadata: o.attrs.metadata,
            content_type: o.attrs.content_type,
            content_disposition: o.attrs.content_disposition,
            cache_control: o.attrs.cache_control,
            content_encoding: o.attrs.content_encoding,
            content_language: o.attrs.content_language,
            ..Default::default()
        };
        Ok(S3Response::with_status(
            output,
            if not_modified {
                http::StatusCode::NOT_MODIFIED
            } else {
                http::StatusCode::OK
            },
        ))
    }
    async fn delete_object(
        &self,
        req: S3Request<DeleteObjectInput>,
    ) -> S3Result<S3Response<DeleteObjectOutput>> {
        let i = req.input;
        if i.version_id.as_deref().is_some_and(|v| v != "null") {
            return Err(s3_error!(NoSuchVersion));
        }
        let old = self
            .db(move |db| {
                Store::check_bucket(db, &i.bucket)?;
                let old = Store::object(db, &i.bucket, &i.key).ok();
                check_conditions(old.as_ref(), i.if_match.as_ref(), None)?;
                db.execute(
                    "DELETE FROM objects WHERE bucket=? AND key=?",
                    params![i.bucket, i.key],
                )
                .map_err(internal)?;
                Ok(old)
            })
            .await?;
        self.remove_blob(old);
        Ok(S3Response::new(DeleteObjectOutput::default()))
    }
    async fn delete_objects(
        &self,
        req: S3Request<DeleteObjectsInput>,
    ) -> S3Result<S3Response<DeleteObjectsOutput>> {
        let i = req.input;
        let mut deleted = vec![];
        let mut errors = vec![];
        for o in i.delete.objects {
            match self
                .delete_object(request(DeleteObjectInput {
                    bucket: i.bucket.clone(),
                    key: o.key.clone(),
                    ..Default::default()
                }))
                .await
            {
                Ok(_) => {
                    if i.delete.quiet != Some(true) {
                        deleted.push(DeletedObject {
                            key: Some(o.key),
                            ..Default::default()
                        });
                    }
                }
                Err(e) => errors.push(s3s::dto::Error {
                    key: Some(o.key),
                    code: Some(e.code().as_str().into()),
                    message: Some(e.to_string()),
                    ..Default::default()
                }),
            }
        }
        Ok(S3Response::new(DeleteObjectsOutput {
            deleted: Some(deleted),
            errors: Some(errors),
            ..Default::default()
        }))
    }
    async fn list_objects_v2(
        &self,
        req: S3Request<ListObjectsV2Input>,
    ) -> S3Result<S3Response<ListObjectsV2Output>> {
        let i = req.input;
        let limit = i.max_keys.unwrap_or(1000);
        let (contents, common_prefixes, next) = self
            .listing(
                i.bucket.clone(),
                i.prefix.clone().unwrap_or_default(),
                i.delimiter.clone(),
                i.continuation_token
                    .clone()
                    .or(i.start_after.clone())
                    .unwrap_or_default(),
                limit,
            )
            .await?;
        Ok(S3Response::new(ListObjectsV2Output {
            key_count: Some((contents.len() + common_prefixes.len()) as i32),
            contents: Some(contents),
            common_prefixes: Some(common_prefixes),
            is_truncated: Some(next.is_some()),
            next_continuation_token: next,
            continuation_token: i.continuation_token,
            start_after: i.start_after,
            name: Some(i.bucket),
            prefix: i.prefix,
            delimiter: i.delimiter,
            max_keys: Some(limit),
            encoding_type: i.encoding_type,
            ..Default::default()
        }))
    }
    async fn list_objects(
        &self,
        req: S3Request<ListObjectsInput>,
    ) -> S3Result<S3Response<ListObjectsOutput>> {
        let i = req.input;
        let limit = i.max_keys.unwrap_or(1000);
        let (contents, prefixes, next) = self
            .listing(
                i.bucket.clone(),
                i.prefix.clone().unwrap_or_default(),
                i.delimiter.clone(),
                i.marker.clone().unwrap_or_default(),
                limit,
            )
            .await?;
        Ok(S3Response::new(ListObjectsOutput {
            contents: Some(contents),
            common_prefixes: Some(prefixes),
            is_truncated: Some(next.is_some()),
            next_marker: next,
            marker: i.marker,
            name: Some(i.bucket),
            prefix: i.prefix,
            delimiter: i.delimiter,
            max_keys: Some(limit),
            encoding_type: i.encoding_type,
            ..Default::default()
        }))
    }
    async fn create_multipart_upload(
        &self,
        req: S3Request<CreateMultipartUploadInput>,
    ) -> S3Result<S3Response<CreateMultipartUploadOutput>> {
        supported_headers(&req.headers)?;
        let i = req.input;
        Store::validate_key(&i.key)?;
        if i.server_side_encryption.is_some()
            || i.checksum_type
                .as_ref()
                .is_some_and(|t| t.as_str() != "COMPOSITE")
        {
            return Err(s3_error!(NotImplemented));
        }
        if i.checksum_algorithm
            .as_ref()
            .is_some_and(|a| !["CRC32", "CRC32C", "SHA1", "SHA256"].contains(&a.as_str()))
        {
            return Err(s3_error!(NotImplemented));
        }
        let id = uuid::Uuid::new_v4().to_string();
        let output = CreateMultipartUploadOutput {
            bucket: Some(i.bucket.clone()),
            key: Some(i.key.clone()),
            upload_id: Some(id.clone()),
            ..Default::default()
        };
        let attrs = Attrs {
            content_type: i.content_type,
            metadata: i.metadata,
            cache_control: i.cache_control,
            content_disposition: i.content_disposition,
            content_encoding: i.content_encoding,
            content_language: i.content_language,
            multipart_algorithm: i.checksum_algorithm.map(|a| a.as_str().to_owned()),
        };
        self.db(move |db| {
            Store::check_bucket(db, &i.bucket)?;
            db.execute(
                "INSERT INTO uploads VALUES(?,?,?,?,?)",
                params![
                    id,
                    i.bucket,
                    i.key,
                    serde_json::to_string(&attrs).map_err(internal)?,
                    now()
                ],
            )
            .map_err(internal)?;
            Ok(())
        })
        .await?;
        Ok(S3Response::new(output))
    }
    async fn upload_part(
        &self,
        req: S3Request<UploadPartInput>,
    ) -> S3Result<S3Response<UploadPartOutput>> {
        supported_headers(&req.headers)?;
        let mut i = req.input;
        if !(1..=10000).contains(&i.part_number) {
            return Err(s3_error!(InvalidArgument));
        }
        let b = i.bucket.clone();
        let k = i.key.clone();
        let id = i.upload_id.clone();
        let attrs = self.db(move |db| Store::upload(db, &b, &k, &id)).await?;
        if let Some(algorithm) = attrs.multipart_algorithm {
            if i.checksum_algorithm
                .as_ref()
                .is_some_and(|a| a.as_str() != algorithm)
            {
                return Err(s3_error!(
                    InvalidRequest,
                    "Checksum algorithm differs from multipart upload"
                ));
            }
            i.checksum_algorithm = Some(ChecksumAlgorithm::from(algorithm));
        }
        let checks = crate::checks_from!(i, req.trailing_headers)?;
        let pending = self
            .receive(
                i.body.ok_or_else(|| s3_error!(IncompleteBody))?,
                i.content_length,
                i.content_md5,
                Attrs::default(),
                i.key.clone(),
                Some(checks),
            )
            .await?;
        let object = pending.object.clone();
        let etag = object.etag.clone();
        let checks = object.checks.clone();
        let old=self.db(move |db|{Store::upload(db,&i.bucket,&i.key,&i.upload_id)?;
            use rusqlite::OptionalExtension;
            let old:Option<String>=db.query_row("SELECT value FROM parts WHERE upload=? AND number=?",params![i.upload_id,i.part_number],|r|r.get(0)).optional().map_err(internal)?;
            db.execute("INSERT INTO parts VALUES(?,?,?) ON CONFLICT(upload,number) DO UPDATE SET value=excluded.value",params![i.upload_id,i.part_number,serde_json::to_string(&object).map_err(internal)?]).map_err(internal)?;
            let old=old.map(|s|serde_json::from_str(&s).map_err(internal)).transpose()?;pending.keep();Ok(old)
        }).await?;
        self.remove_blob(old);
        Ok(S3Response::new(UploadPartOutput {
            e_tag: Some(tag(etag)),
            checksum_crc32: checks.crc32,
            checksum_crc32c: checks.crc32c,
            checksum_sha1: checks.sha1,
            checksum_sha256: checks.sha256,
            checksum_crc64nvme: checks.crc64nvme,
            checksum_sha512: checks.sha512,
            checksum_md5: checks.md5,
            checksum_xxhash64: checks.xxhash64,
            checksum_xxhash3: checks.xxhash3,
            checksum_xxhash128: checks.xxhash128,
            ..Default::default()
        }))
    }
    async fn list_parts(
        &self,
        req: S3Request<ListPartsInput>,
    ) -> S3Result<S3Response<ListPartsOutput>> {
        let i = req.input;
        let b = i.bucket.clone();
        let k = i.key.clone();
        let id = i.upload_id.clone();
        let limit = i.max_parts.unwrap_or(1000);
        let marker = i.part_number_marker.unwrap_or(0);
        if !(0..=1000).contains(&limit) {
            return Err(s3_error!(InvalidArgument));
        }
        let mut parts=self.db(move |db|{Store::upload(db,&b,&k,&id)?;
            let mut stmt=db.prepare("SELECT number,value FROM parts WHERE upload=? AND number>? ORDER BY number LIMIT ?").map_err(internal)?;
            let rows=stmt.query_map(params![id,marker,limit+1],|r|Ok((r.get::<_,i32>(0)?,r.get::<_,String>(1)?))).map_err(internal)?;
            rows.map(|r|{let (n,s)=r.map_err(internal)?;let o:Stored=serde_json::from_str(&s).map_err(internal)?;Ok(Part{part_number:Some(n),e_tag:Some(tag(o.etag)),size:Some(o.size),last_modified:Some(stamp(o.modified)),..Default::default()})}).collect::<S3Result<Vec<_>>>()
        }).await?;
        let truncated = parts.len() > limit as usize;
        parts.truncate(limit as usize);
        let next = if truncated {
            parts.last().and_then(|p| p.part_number)
        } else {
            None
        };
        Ok(S3Response::new(ListPartsOutput {
            bucket: Some(i.bucket),
            key: Some(i.key),
            upload_id: Some(i.upload_id),
            parts: Some(parts),
            is_truncated: Some(truncated),
            next_part_number_marker: next,
            part_number_marker: Some(marker),
            max_parts: Some(limit),
            ..Default::default()
        }))
    }
    async fn abort_multipart_upload(
        &self,
        req: S3Request<AbortMultipartUploadInput>,
    ) -> S3Result<S3Response<AbortMultipartUploadOutput>> {
        let i = req.input;
        let objects = self
            .db(move |db| {
                Store::upload(db, &i.bucket, &i.key, &i.upload_id)?;
                let mut stmt = db
                    .prepare("SELECT value FROM parts WHERE upload=?")
                    .map_err(internal)?;
                let rows = stmt
                    .query_map([&i.upload_id], |r| r.get::<_, String>(0))
                    .map_err(internal)?;
                let objects = rows
                    .map(|r| {
                        serde_json::from_str::<Stored>(&r.map_err(internal)?).map_err(internal)
                    })
                    .collect::<S3Result<Vec<_>>>()?;
                db.execute("DELETE FROM uploads WHERE id=?", [i.upload_id])
                    .map_err(internal)?;
                Ok(objects)
            })
            .await?;
        for o in objects {
            self.remove_blob(Some(o));
        }
        Ok(S3Response::new(AbortMultipartUploadOutput::default()))
    }
    async fn complete_multipart_upload(
        &self,
        req: S3Request<CompleteMultipartUploadInput>,
    ) -> S3Result<S3Response<CompleteMultipartUploadOutput>> {
        supported_headers(&req.headers)?;
        let i = req.input;
        let requested = i
            .multipart_upload
            .and_then(|m| m.parts)
            .ok_or_else(|| s3_error!(InvalidPart))?;
        if requested.is_empty() || requested.len() > 10000 {
            return Err(s3_error!(InvalidPart));
        }
        if requested
            .windows(2)
            .any(|p| p[0].part_number >= p[1].part_number)
        {
            return Err(s3_error!(InvalidPartOrder));
        }
        let b = i.bucket.clone();
        let k = i.key.clone();
        let id = i.upload_id.clone();
        let root = self.root.clone();
        let (attrs, parts, files) = self
            .db(move |db| {
                let attrs = Store::upload(db, &b, &k, &id)?;
                let mut last = 0;
                let mut parts = vec![];
                let mut files = vec![];
                for (index, p) in requested.iter().enumerate() {
                    let n = p.part_number.ok_or_else(|| s3_error!(InvalidPart))?;
                    if n <= last {
                        return Err(s3_error!(InvalidPartOrder));
                    }
                    last = n;
                    use rusqlite::OptionalExtension;
                    let value: Option<String> = db
                        .query_row(
                            "SELECT value FROM parts WHERE upload=? AND number=?",
                            params![id, n],
                            |r| r.get(0),
                        )
                        .optional()
                        .map_err(internal)?;
                    let o: Stored =
                        serde_json::from_str(&value.ok_or_else(|| s3_error!(InvalidPart))?)
                            .map_err(internal)?;
                    if p.e_tag.as_ref() != Some(&tag(o.etag.clone())) {
                        return Err(s3_error!(InvalidPart));
                    }
                    if p.checksum_crc32.is_some() && p.checksum_crc32 != o.checks.crc32 {
                        return Err(s3_error!(InvalidPart, "Part checksum mismatch"));
                    }
                    if p.checksum_crc32c.is_some() && p.checksum_crc32c != o.checks.crc32c {
                        return Err(s3_error!(InvalidPart, "Part checksum mismatch"));
                    }
                    if p.checksum_sha1.is_some() && p.checksum_sha1 != o.checks.sha1 {
                        return Err(s3_error!(InvalidPart, "Part checksum mismatch"));
                    }
                    if p.checksum_sha256.is_some() && p.checksum_sha256 != o.checks.sha256 {
                        return Err(s3_error!(InvalidPart, "Part checksum mismatch"));
                    }
                    if p.checksum_crc64nvme.is_some() && p.checksum_crc64nvme != o.checks.crc64nvme
                    {
                        return Err(s3_error!(InvalidPart, "Part checksum mismatch"));
                    }
                    if p.checksum_sha512.is_some() && p.checksum_sha512 != o.checks.sha512 {
                        return Err(s3_error!(InvalidPart, "Part checksum mismatch"));
                    }
                    if p.checksum_md5.is_some() && p.checksum_md5 != o.checks.md5 {
                        return Err(s3_error!(InvalidPart, "Part checksum mismatch"));
                    }
                    if p.checksum_xxhash64.is_some() && p.checksum_xxhash64 != o.checks.xxhash64 {
                        return Err(s3_error!(InvalidPart, "Part checksum mismatch"));
                    }
                    if p.checksum_xxhash3.is_some() && p.checksum_xxhash3 != o.checks.xxhash3 {
                        return Err(s3_error!(InvalidPart, "Part checksum mismatch"));
                    }
                    if p.checksum_xxhash128.is_some() && p.checksum_xxhash128 != o.checks.xxhash128
                    {
                        return Err(s3_error!(InvalidPart, "Part checksum mismatch"));
                    }
                    if index + 1 < requested.len() && o.size < 5 * 1024 * 1024 {
                        return Err(s3_error!(EntityTooSmall));
                    }
                    files.push(
                        std::fs::File::open(root.join("blobs").join(&o.blob)).map_err(internal)?,
                    );
                    parts.push(o);
                }
                Ok((attrs, parts, files))
            })
            .await?;
        let mut checks = crate::checks::Checks::default();
        if let Some(algorithm) = attrs.multipart_algorithm.as_deref() {
            use base64::Engine;
            let mut hash =
                crate::checks::CheckInput::new(Default::default(), Some(algorithm), None)?;
            for part in &parts {
                let digest = part
                    .checks
                    .digest(algorithm)
                    .ok_or_else(|| s3_error!(InvalidPart, "Missing part checksum"))?;
                let raw = base64::engine::general_purpose::STANDARD
                    .decode(digest)
                    .map_err(|_| s3_error!(InvalidPart))?;
                hash.update(&raw);
            }
            checks = hash.finish()?;
            checks.composite(parts.len());
        }
        if i.checksum_crc32.is_some() && i.checksum_crc32 != checks.crc32 {
            return Err(s3_error!(BadDigest, "Object checksum mismatch"));
        }
        if i.checksum_crc32c.is_some() && i.checksum_crc32c != checks.crc32c {
            return Err(s3_error!(BadDigest, "Object checksum mismatch"));
        }
        if i.checksum_sha1.is_some() && i.checksum_sha1 != checks.sha1 {
            return Err(s3_error!(BadDigest, "Object checksum mismatch"));
        }
        if i.checksum_sha256.is_some() && i.checksum_sha256 != checks.sha256 {
            return Err(s3_error!(BadDigest, "Object checksum mismatch"));
        }
        if i.checksum_crc64nvme.is_some() && i.checksum_crc64nvme != checks.crc64nvme {
            return Err(s3_error!(BadDigest, "Object checksum mismatch"));
        }
        if i.checksum_sha512.is_some() && i.checksum_sha512 != checks.sha512 {
            return Err(s3_error!(BadDigest, "Object checksum mismatch"));
        }
        if i.checksum_md5.is_some() && i.checksum_md5 != checks.md5 {
            return Err(s3_error!(BadDigest, "Object checksum mismatch"));
        }
        if i.checksum_xxhash64.is_some() && i.checksum_xxhash64 != checks.xxhash64 {
            return Err(s3_error!(BadDigest, "Object checksum mismatch"));
        }
        if i.checksum_xxhash3.is_some() && i.checksum_xxhash3 != checks.xxhash3 {
            return Err(s3_error!(BadDigest, "Object checksum mismatch"));
        }
        if i.checksum_xxhash128.is_some() && i.checksum_xxhash128 != checks.xxhash128 {
            return Err(s3_error!(BadDigest, "Object checksum mismatch"));
        }
        let path = self
            .root
            .join("blobs")
            .join(uuid::Uuid::new_v4().to_string());
        let mut hash = blake3::Hasher::new();
        for p in &parts {
            hash.update(p.etag.as_bytes());
        }
        let object = Stored {
            key: i.key.clone(),
            blob: path.file_name().unwrap().to_str().unwrap().into(),
            size: parts.iter().map(|p| p.size).sum(),
            etag: format!("{}-{}", hash.finalize().to_hex(), parts.len()),
            modified: now(),
            attrs,
            checks: checks.clone(),
        };
        if object.size > 5 * 1024_i64.pow(4) {
            return Err(s3_error!(EntityTooLarge));
        }
        let pending = Pending {
            path: path.clone(),
            object: object.clone(),
        };
        let durable = self.durable;
        tokio::task::spawn_blocking(move || -> S3Result<()> {
            let mut out = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)
                .map_err(internal)?;
            for mut f in files {
                std::io::copy(&mut f, &mut out).map_err(internal)?;
            }
            if durable {
                out.sync_all().map_err(internal)?;
            }
            Ok(())
        })
        .await
        .map_err(internal)??;
        if self.durable {
            self.sync_dir().await?;
        }
        let output = CompleteMultipartUploadOutput {
            checksum_crc32: checks.crc32,
            checksum_crc32c: checks.crc32c,
            checksum_sha1: checks.sha1,
            checksum_sha256: checks.sha256,
            checksum_crc64nvme: checks.crc64nvme,
            checksum_sha512: checks.sha512,
            checksum_md5: checks.md5,
            checksum_xxhash64: checks.xxhash64,
            checksum_xxhash3: checks.xxhash3,
            checksum_xxhash128: checks.xxhash128,
            checksum_type: object
                .attrs
                .multipart_algorithm
                .as_ref()
                .map(|_| ChecksumType::from_static("COMPOSITE")),
            bucket: Some(i.bucket.clone()),
            key: Some(i.key.clone()),
            e_tag: Some(tag(object.etag.clone())),
            ..Default::default()
        };
        let old = self
            .db(move |db| {
                let tx = db.transaction().map_err(internal)?;
                Store::upload(&tx, &i.bucket, &i.key, &i.upload_id)?;
                let old = Store::object(&tx, &i.bucket, &i.key).ok();
                check_conditions(old.as_ref(), i.if_match.as_ref(), i.if_none_match.as_ref())?;
                let old = Store::publish(&tx, &i.bucket, &object)?;
                let all = {
                    let mut stmt = tx
                        .prepare("SELECT value FROM parts WHERE upload=?")
                        .map_err(internal)?;
                    let rows = stmt
                        .query_map([&i.upload_id], |r| r.get::<_, String>(0))
                        .map_err(internal)?;
                    rows.map(|r| {
                        serde_json::from_str::<Stored>(&r.map_err(internal)?).map_err(internal)
                    })
                    .collect::<S3Result<Vec<_>>>()?
                };
                tx.execute("DELETE FROM uploads WHERE id=?", [i.upload_id])
                    .map_err(internal)?;
                tx.commit().map_err(internal)?;
                pending.keep();
                Ok((old, all))
            })
            .await?;
        self.remove_blob(old.0);
        for p in old.1 {
            self.remove_blob(Some(p));
        }
        Ok(S3Response::new(output))
    }
    async fn upload_part_copy(
        &self,
        req: S3Request<UploadPartCopyInput>,
    ) -> S3Result<S3Response<UploadPartCopyOutput>> {
        supported_headers(&req.headers)?;
        let i = req.input;
        let CopySource::Bucket {
            bucket,
            key,
            version_id,
        } = i.copy_source
        else {
            return Err(s3_error!(NotImplemented));
        };
        let range = i
            .copy_source_range
            .as_ref()
            .map(|r| Range::parse(r))
            .transpose()
            .map_err(|_| s3_error!(InvalidArgument))?;
        let get = self
            .get_object(request(GetObjectInput {
                bucket: bucket.into(),
                key: key.into(),
                version_id: version_id.map(|v| v.into()),
                range,
                if_match: i.copy_source_if_match,
                if_none_match: i.copy_source_if_none_match,
                if_modified_since: i.copy_source_if_modified_since,
                if_unmodified_since: i.copy_source_if_unmodified_since,
                ..Default::default()
            }))
            .await
            .map_err(|e| {
                if e.code() == &s3s::S3ErrorCode::NotModified {
                    s3_error!(PreconditionFailed)
                } else {
                    e
                }
            })?
            .output;
        let uploaded = self
            .upload_part(request(UploadPartInput {
                bucket: i.bucket,
                key: i.key,
                upload_id: i.upload_id,
                part_number: i.part_number,
                body: get.body,
                content_length: get.content_length,
                ..Default::default()
            }))
            .await?
            .output;
        Ok(S3Response::new(UploadPartCopyOutput {
            copy_part_result: Some(CopyPartResult {
                e_tag: uploaded.e_tag,
                last_modified: Some(stamp(now())),
                ..Default::default()
            }),
            ..Default::default()
        }))
    }
    async fn list_multipart_uploads(
        &self,
        req: S3Request<ListMultipartUploadsInput>,
    ) -> S3Result<S3Response<ListMultipartUploadsOutput>> {
        let i = req.input;
        let limit = i.max_uploads.unwrap_or(1000);
        if !(0..=1000).contains(&limit) {
            return Err(s3_error!(InvalidArgument));
        }
        let b = i.bucket.clone();
        let prefix = i.prefix.clone().unwrap_or_default();
        let marker = i.key_marker.clone().unwrap_or_default();
        let upload_marker = i.upload_id_marker.clone();
        let delimiter = i.delimiter.clone();
        let (uploads,prefixes,truncated,next_key,next_id)=self.db(move |db|{
            Store::check_bucket(db,&b)?;
            let mut stmt=db.prepare("SELECT id,key,created FROM uploads WHERE bucket=? AND key>=? ORDER BY key,id").map_err(internal)?;
            let mut rows=stmt.query(params![b,prefix]).map_err(internal)?;let mut uploads=vec![];let mut prefixes=vec![];let mut last_prefix=String::new();let mut next_key=None;let mut next_id=None;
            while let Some(row)=rows.next().map_err(internal)? {
                let id:String=row.get(0).map_err(internal)?;let key:String=row.get(1).map_err(internal)?;
                if !key.starts_with(&prefix){break;}
                if key<marker || (key==marker && upload_marker.as_ref().is_none_or(|m|id<=*m)){continue;}
                let group=delimiter.as_ref().filter(|d|!d.is_empty()).and_then(|d|key[prefix.len()..].find(d).map(|n|key[..prefix.len()+n+d.len()].to_owned()));
                if group.as_ref().is_some_and(|g|g==&last_prefix||g<=&marker){continue;}
                if uploads.len()+prefixes.len()>=limit as usize {return Ok((uploads,prefixes,limit!=0,next_key,next_id));}
                next_key=Some(group.clone().unwrap_or_else(||key.clone()));next_id=Some(id.clone());
                if let Some(group)=group {last_prefix=group.clone();prefixes.push(CommonPrefix{prefix:Some(group)});next_id=None;}
                else {uploads.push(MultipartUpload{key:Some(key),upload_id:Some(id),initiated:Some(stamp(row.get(2).map_err(internal)?)),..Default::default()});}
            }Ok((uploads,prefixes,false,None,None))
        }).await?;
        Ok(S3Response::new(ListMultipartUploadsOutput {
            bucket: Some(i.bucket),
            uploads: Some(uploads),
            common_prefixes: Some(prefixes),
            is_truncated: Some(truncated),
            max_uploads: Some(limit),
            next_key_marker: next_key,
            next_upload_id_marker: next_id,
            key_marker: i.key_marker,
            upload_id_marker: i.upload_id_marker,
            prefix: i.prefix,
            delimiter: i.delimiter,
            encoding_type: i.encoding_type,
            ..Default::default()
        }))
    }
    async fn copy_object(
        &self,
        req: S3Request<CopyObjectInput>,
    ) -> S3Result<S3Response<CopyObjectOutput>> {
        supported_headers(&req.headers)?;
        let i = req.input;
        let CopySource::Bucket {
            bucket,
            key,
            version_id,
        } = i.copy_source
        else {
            return Err(s3_error!(NotImplemented));
        };
        let get = self
            .get_object(request(GetObjectInput {
                bucket: bucket.into(),
                key: key.into(),
                version_id: version_id.map(|v| v.into()),
                if_match: i.copy_source_if_match,
                if_none_match: i.copy_source_if_none_match,
                ..Default::default()
            }))
            .await
            .map_err(|e| {
                if e.code() == &s3s::S3ErrorCode::NotModified {
                    s3_error!(PreconditionFailed)
                } else {
                    e
                }
            })?
            .output;
        let attrs = if i
            .metadata_directive
            .as_ref()
            .is_some_and(|d| d.as_str() == "REPLACE")
        {
            Attrs {
                metadata: i.metadata,
                content_type: i.content_type,
                cache_control: i.cache_control,
                content_disposition: i.content_disposition,
                content_encoding: i.content_encoding,
                content_language: i.content_language,
                ..Default::default()
            }
        } else {
            Attrs {
                metadata: get.metadata,
                content_type: get.content_type,
                cache_control: get.cache_control,
                content_disposition: get.content_disposition,
                content_encoding: get.content_encoding,
                content_language: get.content_language,
                ..Default::default()
            }
        };
        let pending = self
            .receive(
                get.body.ok_or_else(|| s3_error!(PreconditionFailed))?,
                get.content_length,
                None,
                attrs,
                i.key,
                None,
            )
            .await?;
        let object = pending.object.clone();
        let etag = object.etag.clone();
        let modified = object.modified;
        let old = self
            .db(move |db| {
                let old = Store::publish(db, &i.bucket, &object)?;
                pending.keep();
                Ok(old)
            })
            .await?;
        self.remove_blob(old);
        Ok(S3Response::new(CopyObjectOutput {
            copy_object_result: Some(CopyObjectResult {
                e_tag: Some(tag(etag)),
                last_modified: Some(stamp(modified)),
                ..Default::default()
            }),
            ..Default::default()
        }))
    }
}

trait Matches {
    fn matches_strong(&self, tag: &ETag) -> bool;
    fn matches_weak(&self, tag: &ETag) -> bool;
}
impl Matches for ETagCondition {
    fn matches_strong(&self, tag: &ETag) -> bool {
        self.as_etag().is_some_and(|e| e.strong_cmp(tag))
    }
    fn matches_weak(&self, tag: &ETag) -> bool {
        self.as_etag().is_some_and(|e| e.weak_cmp(tag))
    }
}
pub fn request<T>(input: T) -> S3Request<T> {
    S3Request {
        input,
        method: Default::default(),
        uri: Default::default(),
        headers: Default::default(),
        extensions: Default::default(),
        credentials: None,
        region: None,
        service: None,
        trailing_headers: None,
    }
}
