# Pocket

A small Rust file server inspired by copyparty: a plain browser file list, resumable uploads, and a path-style S3 API over the same storage. One executable, one container, no JavaScript framework, CDN, database service, or external assets.

## Run

```sh
cp .env.example .env
# Edit .env: choose an access key and a random secret of at least 16 characters.
# For example, generate the secret with: openssl rand -hex 24
docker compose up -d --build
```

Open **http://localhost:8080/_ui/**. The browser login uses `POCKET_ACCESS_KEY` as its username and `POCKET_SECRET_KEY` as its password. Create a bucket, open it, and select files. Transfers use three parallel multipart requests, retry temporary failures, and retain completed parts across server restarts. Pause or reload, then reselect the **same original files** to resume. The browser remembers uploads in local storage; “Discard saved uploads here” releases abandoned parts. Resume identity uses file name, size, modification time, and sampled content, so it is not a full-file identity proof.

The Compose volume `pocket-data` stores both data and metadata. `docker compose down` retains it; `docker compose down -v` deletes it. The container runs as UID/GID 65532, with a read-only root filesystem and no Linux capabilities. To use a bind mount instead, give that UID write access to the data directory first.

The listener uses HTTP. Put it behind your HTTPS ingress before sending credentials over an untrusted network. Keep request buffering disabled and configure long upload timeouts at the ingress. The application does not impose a transfer deadline on slow connections. The service is a **single-user store**: the configured credentials can read, overwrite, and delete all objects. No anonymous access is enabled.

## S3 clients

The endpoint is **http://localhost:8080**, with path-style addressing and region `us-east-1`. Signature V4, presigned requests, and AWS chunked request bodies are handled by [s3s](https://github.com/Nugine/s3s).

```sh
export AWS_ACCESS_KEY_ID=pocket
export AWS_SECRET_ACCESS_KEY='your-secret-from-.env'
export AWS_DEFAULT_REGION=us-east-1
aws --endpoint-url http://localhost:8080 s3 mb s3://files
aws --endpoint-url http://localhost:8080 s3 cp large.iso s3://files/
aws --endpoint-url http://localhost:8080 s3 ls s3://files/
aws --endpoint-url http://localhost:8080 s3 cp s3://files/large.iso ./download.iso
```

For boto3:

```python
import boto3
from botocore.config import Config
s3 = boto3.client(
    's3', endpoint_url='http://localhost:8080',
    aws_access_key_id='pocket', aws_secret_access_key='your-secret-from-.env',
    region_name='us-east-1', config=Config(s3={'addressing_style': 'path'}),
)
s3.upload_file('large.iso', 'files', 'large.iso')
```

Implemented operations:

- Create, list, head, and delete buckets; get bucket location.
- Put, get, head, copy, and delete objects; batch delete.
- ListObjects and ListObjectsV2 with prefix, delimiter, and pagination.
- Initiate, upload, copy, list parts, complete, list uploads, and abort multipart uploads.
- Single byte ranges and suffix ranges; ETag and date read conditions; atomic conditional writes.
- Content type, cache control, content disposition, content encoding, content language, and user metadata.
- Content-MD5 verification and S3 checksums on single PUTs and parts. Multipart composite CRC32, CRC32C, SHA1, and SHA256 checksums.

This is the file-transfer portion of S3, not the entire AWS product. Versioning, IAM policies, ACLs, server-side encryption, object locking, tagging, notifications, lifecycle rules, virtual-host addressing, browser POST policies, and full-object multipart checksums are not implemented. Unsupported operations return an S3 `NotImplemented` error. Do not configure unsupported storage features on clients. Objects are limited to 5 GiB per single PUT/part and 5 TiB per completed multipart upload, with up to 10,000 parts. All but the final part must be at least 5 MiB. XML requests are capped at 2 MiB and individual AWS signed chunks at 16 MiB.

ETags are opaque BLAKE3 identifiers (multipart identifiers include a part-count suffix), **not MD5 digests**. Use the checksum fields or Content-MD5 for integrity checks. Clients must not assume an ETag is an MD5 hash.

## Storage and durability

`POCKET_DATA` contains a SQLite index and immutable blobs. Keys are indexed as UTF-8 strings, not interpreted as filesystem paths; keys like `a`, `a/b`, and `../name` can coexist without escaping storage. Data files are not intended to be renamed or edited manually. Access them through the browser or S3 API.

Each upload writes a new blob. It becomes visible only after its body and checksums have been verified and the index has committed. Concurrent readers keep an open descriptor to the prior blob. By default, the server syncs the blob and containing directory before committing SQLite with `synchronous=FULL`. Replacements are atomic, failed uploads preserve the previous object, and multipart parts survive restarts. A directory lock prevents two processes from opening the same store. Startup removes unreferenced blobs left by interrupted work; active multipart uploads remain until completed or explicitly aborted.

Stop the service before backing up **the entire data directory**, including the index and any SQLite WAL files. Do not back up blobs alone. Leave room for multipart assembly: completing an upload can temporarily need space for both its parts and final object. Completion uses the OS file-copy path, which can exploit filesystem copy acceleration where available.

## Configuration

| Environment variable | Default | Meaning |
|---|---|---|
| `POCKET_ACCESS_KEY` | required | S3 access key / browser username; no colon |
| `POCKET_SECRET_KEY` | required | S3 secret / browser password; at least 16 characters |
| `POCKET_DATA` | `data` (`/data` in Docker) | Exclusive data directory |
| `POCKET_ADDR` | `0.0.0.0:8080` | Listen address |
| `POCKET_DURABLE` | `true` | Sync data before acknowledging writes; `false` permits loss after power failure |
| `POCKET_THREADS` | available CPUs | Tokio worker count; `0` selects available CPUs |
| `POCKET_MAX_REQUESTS` | `128` | Concurrent requests, including streaming response bodies |
| `POCKET_PORT` | `8080` | Compose host port only |

The listener admits up to 1,024 TCP connections and gives clients 30 seconds to finish request headers. Extra active requests receive 503 and can be retried. SIGINT/SIGTERM allow up to 30 seconds for transfers to finish. Unfinished uploads never replace committed files. `pocket healthcheck` probes the listener; Compose uses the built-in Docker health check.

## Throughput

The design targets 10GbE with fast storage and multiple transfers: 1 MiB transfer buffers, asynchronous disk I/O, streaming checksums, backpressure, immutable reads, and no whole-file buffering. The browser uploads three parts concurrently; S3 tools can use more parallelism. The embedded HTML and JavaScript are gzip-compressed and conditionally cached; file data is streamed without compression.

**A physical 10GbE result still needs to be measured on the deployment hardware.** Local container measurements demonstrate the software envelope, but memory-backed storage and page-cache downloads do not establish sustained disk or network throughput. See [performance notes](docs/performance.md) for recorded results and reproduction commands.

For sustained 10GbE, provision storage capable of at least 1.25 GB/s reads and writes (with headroom for checksums, syncs, and multipart assembly), adequate CPU, and a client that can generate that load. Keep data on a local volume instead of the container writable layer. TLS, CPU quotas, filesystem behavior, and client settings can all become the limit. Disabling durability trades away crash safety; it is not the default performance recommendation.

## Build and test

Rust 1.96 or newer, a C compiler for bundled SQLite, and a Linux/Unix host are required. The Dockerfile builds a static musl executable and uses a scratch runtime image.

```sh
cargo build --locked --release
POCKET_ACCESS_KEY=pocket POCKET_SECRET_KEY=replace-with-your-secret target/release/pocket

cargo fmt --check
cargo clippy --all-targets -- -D warnings
python3 -m venv .venv
.venv/bin/pip install -r tests/requirements.txt
.venv/bin/playwright install --with-deps chromium
.venv/bin/pytest -q tests
```

Tests launch isolated servers and exercise real boto3 requests and Chromium interactions: credentials, presigning, default SDK checksums, multipart transfers, restart/resume, failed-body atomicity, conditional-write races, ranges, listing pagination, and browser upload/download/delete. Set `POCKET_BINARY` to test a different executable. After `docker build -t pocket:rust .`, run `.venv/bin/python scripts/check-container.py` to verify the Compose deployment and persistent volume. Test credentials are ephemeral and are not production defaults.
