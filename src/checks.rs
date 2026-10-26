use s3s::{S3Result, TrailingHeaders, checksum::ChecksumHasher, dto::Checksum, s3_error};
use serde::{Deserialize, Serialize};
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Checks {
    pub crc32: Option<String>,
    pub crc32c: Option<String>,
    pub sha1: Option<String>,
    pub sha256: Option<String>,
    pub crc64nvme: Option<String>,
    pub sha512: Option<String>,
    pub md5: Option<String>,
    pub xxhash64: Option<String>,
    pub xxhash3: Option<String>,
    pub xxhash128: Option<String>,
}
pub struct CheckInput {
    expected: Checks,
    hash: ChecksumHasher,
    trailers: Option<TrailingHeaders>,
}
impl CheckInput {
    pub fn new(
        expected: Checks,
        algorithm: Option<&str>,
        trailers: Option<TrailingHeaders>,
    ) -> S3Result<Self> {
        let mut hash = ChecksumHasher::default();
        if expected.crc32.is_some() || algorithm == Some("CRC32") {
            hash.crc32 = Some(Default::default());
        }
        if expected.crc32c.is_some() || algorithm == Some("CRC32C") {
            hash.crc32c = Some(Default::default());
        }
        if expected.sha1.is_some() || algorithm == Some("SHA1") {
            hash.sha1 = Some(Default::default());
        }
        if expected.sha256.is_some() || algorithm == Some("SHA256") {
            hash.sha256 = Some(Default::default());
        }
        if expected.crc64nvme.is_some() || algorithm == Some("CRC64NVME") {
            hash.crc64nvme = Some(Default::default());
        }
        if expected.sha512.is_some() || algorithm == Some("SHA512") {
            hash.sha512 = Some(Default::default());
        }
        if expected.md5.is_some() || algorithm == Some("MD5") {
            hash.md5 = Some(Default::default());
        }
        if expected.xxhash64.is_some() || algorithm == Some("XXHASH64") {
            hash.xxhash64 = Some(Default::default());
        }
        if expected.xxhash3.is_some() || algorithm == Some("XXHASH3") {
            hash.xxhash3 = Some(Default::default());
        }
        if expected.xxhash128.is_some() || algorithm == Some("XXHASH128") {
            hash.xxhash128 = Some(Default::default());
        }
        if algorithm.is_some_and(|a| {
            ![
                "CRC32",
                "CRC32C",
                "SHA1",
                "SHA256",
                "CRC64NVME",
                "SHA512",
                "MD5",
                "XXHASH64",
                "XXHASH3",
                "XXHASH128",
            ]
            .contains(&a)
        }) {
            return Err(s3_error!(NotImplemented, "Unsupported checksum algorithm"));
        }
        Ok(Self {
            expected,
            hash,
            trailers,
        })
    }
    pub fn update(&mut self, data: &[u8]) {
        self.hash.update(data);
    }
    pub fn finish(mut self) -> S3Result<Checks> {
        if let Some(trailers) = self.trailers.and_then(|t| t.take()) {
            if let Some(v) = trailers.get("x-amz-checksum-crc32") {
                self.expected.crc32 =
                    Some(v.to_str().map_err(|_| s3_error!(InvalidArgument))?.into());
            }
            if let Some(v) = trailers.get("x-amz-checksum-crc32c") {
                self.expected.crc32c =
                    Some(v.to_str().map_err(|_| s3_error!(InvalidArgument))?.into());
            }
            if let Some(v) = trailers.get("x-amz-checksum-sha1") {
                self.expected.sha1 =
                    Some(v.to_str().map_err(|_| s3_error!(InvalidArgument))?.into());
            }
            if let Some(v) = trailers.get("x-amz-checksum-sha256") {
                self.expected.sha256 =
                    Some(v.to_str().map_err(|_| s3_error!(InvalidArgument))?.into());
            }
            if let Some(v) = trailers.get("x-amz-checksum-crc64nvme") {
                self.expected.crc64nvme =
                    Some(v.to_str().map_err(|_| s3_error!(InvalidArgument))?.into());
            }
            if let Some(v) = trailers.get("x-amz-checksum-sha512") {
                self.expected.sha512 =
                    Some(v.to_str().map_err(|_| s3_error!(InvalidArgument))?.into());
            }
            if let Some(v) = trailers.get("x-amz-checksum-md5") {
                self.expected.md5 =
                    Some(v.to_str().map_err(|_| s3_error!(InvalidArgument))?.into());
            }
            if let Some(v) = trailers.get("x-amz-checksum-xxhash64") {
                self.expected.xxhash64 =
                    Some(v.to_str().map_err(|_| s3_error!(InvalidArgument))?.into());
            }
            if let Some(v) = trailers.get("x-amz-checksum-xxhash3") {
                self.expected.xxhash3 =
                    Some(v.to_str().map_err(|_| s3_error!(InvalidArgument))?.into());
            }
            if let Some(v) = trailers.get("x-amz-checksum-xxhash128") {
                self.expected.xxhash128 =
                    Some(v.to_str().map_err(|_| s3_error!(InvalidArgument))?.into());
            }
        }
        let actual = Checks::from(self.hash.finalize());
        if self.expected.crc32.is_some() && self.expected.crc32 != actual.crc32 {
            return Err(s3_error!(BadDigest, "crc32 checksum mismatch"));
        }
        if self.expected.crc32c.is_some() && self.expected.crc32c != actual.crc32c {
            return Err(s3_error!(BadDigest, "crc32c checksum mismatch"));
        }
        if self.expected.sha1.is_some() && self.expected.sha1 != actual.sha1 {
            return Err(s3_error!(BadDigest, "sha1 checksum mismatch"));
        }
        if self.expected.sha256.is_some() && self.expected.sha256 != actual.sha256 {
            return Err(s3_error!(BadDigest, "sha256 checksum mismatch"));
        }
        if self.expected.crc64nvme.is_some() && self.expected.crc64nvme != actual.crc64nvme {
            return Err(s3_error!(BadDigest, "crc64nvme checksum mismatch"));
        }
        if self.expected.sha512.is_some() && self.expected.sha512 != actual.sha512 {
            return Err(s3_error!(BadDigest, "sha512 checksum mismatch"));
        }
        if self.expected.md5.is_some() && self.expected.md5 != actual.md5 {
            return Err(s3_error!(BadDigest, "md5 checksum mismatch"));
        }
        if self.expected.xxhash64.is_some() && self.expected.xxhash64 != actual.xxhash64 {
            return Err(s3_error!(BadDigest, "xxhash64 checksum mismatch"));
        }
        if self.expected.xxhash3.is_some() && self.expected.xxhash3 != actual.xxhash3 {
            return Err(s3_error!(BadDigest, "xxhash3 checksum mismatch"));
        }
        if self.expected.xxhash128.is_some() && self.expected.xxhash128 != actual.xxhash128 {
            return Err(s3_error!(BadDigest, "xxhash128 checksum mismatch"));
        }
        Ok(actual)
    }
}
impl From<Checksum> for Checks {
    fn from(c: Checksum) -> Self {
        Self {
            crc32: c.checksum_crc32,
            crc32c: c.checksum_crc32c,
            sha1: c.checksum_sha1,
            sha256: c.checksum_sha256,
            crc64nvme: c.checksum_crc64nvme,
            sha512: c.checksum_sha512,
            md5: c.checksum_md5,
            xxhash64: c.checksum_xxhash64,
            xxhash3: c.checksum_xxhash3,
            xxhash128: c.checksum_xxhash128,
        }
    }
}
#[macro_export]
macro_rules! checks_from {
    ($i:expr,$t:expr) => {
        $crate::checks::CheckInput::new(
            $crate::checks::Checks {
                crc32: $i.checksum_crc32.clone(),
                crc32c: $i.checksum_crc32c.clone(),
                sha1: $i.checksum_sha1.clone(),
                sha256: $i.checksum_sha256.clone(),
                crc64nvme: $i.checksum_crc64nvme.clone(),
                sha512: $i.checksum_sha512.clone(),
                md5: $i.checksum_md5.clone(),
                xxhash64: $i.checksum_xxhash64.clone(),
                xxhash3: $i.checksum_xxhash3.clone(),
                xxhash128: $i.checksum_xxhash128.clone(),
            },
            $i.checksum_algorithm.as_ref().map(|a| a.as_str()),
            $t,
        )
    };
}

impl Checks {
    pub fn digest(&self, algorithm: &str) -> Option<&str> {
        match algorithm {
            "CRC32" => self.crc32.as_deref(),
            "CRC32C" => self.crc32c.as_deref(),
            "SHA1" => self.sha1.as_deref(),
            "SHA256" => self.sha256.as_deref(),
            "CRC64NVME" => self.crc64nvme.as_deref(),
            "SHA512" => self.sha512.as_deref(),
            "MD5" => self.md5.as_deref(),
            "XXHASH64" => self.xxhash64.as_deref(),
            "XXHASH3" => self.xxhash3.as_deref(),
            "XXHASH128" => self.xxhash128.as_deref(),
            _ => None,
        }
    }
    pub fn composite(&mut self, n: usize) {
        if let Some(s) = &mut self.crc32 {
            *s = format!("{s}-{n}");
        }
        if let Some(s) = &mut self.crc32c {
            *s = format!("{s}-{n}");
        }
        if let Some(s) = &mut self.sha1 {
            *s = format!("{s}-{n}");
        }
        if let Some(s) = &mut self.sha256 {
            *s = format!("{s}-{n}");
        }
        if let Some(s) = &mut self.crc64nvme {
            *s = format!("{s}-{n}");
        }
        if let Some(s) = &mut self.sha512 {
            *s = format!("{s}-{n}");
        }
        if let Some(s) = &mut self.md5 {
            *s = format!("{s}-{n}");
        }
        if let Some(s) = &mut self.xxhash64 {
            *s = format!("{s}-{n}");
        }
        if let Some(s) = &mut self.xxhash3 {
            *s = format!("{s}-{n}");
        }
        if let Some(s) = &mut self.xxhash128 {
            *s = format!("{s}-{n}");
        }
    }
}
