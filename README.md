# Rill

**A compact file server inspired by copyparty.** Rill pairs a friendly web UI with an S3-compatible API in one small Rust container.

Browse, upload, download, and resume transfers from a responsive browser workspace, or use the AWS CLI, boto3, and other S3 clients against the same files.

## Contents

- [Screenshots](#screenshots)
- [Quick start](#quick-start)
- [Use an S3 client](#use-an-s3-client)
- [Features](#features)
- [S3 compatibility](#s3-compatibility)
- [Storage and safety](#storage-and-safety)
- [Configuration](#configuration)
- [Performance](#performance)
- [Build and development](#build-and-development)

## Screenshots

![Rill login screen](docs/screenshots/00-login.png)

<table>
<tr>
<td width="50%"><strong>Buckets</strong><br><img src="docs/screenshots/01-buckets.png" alt="Bucket list with the option to create a bucket" width="100%"></td>
<td width="50%"><strong>File browser</strong><br><img src="docs/screenshots/02-file-browser.png" alt="Bucket contents with folder links, file sizes, and file actions" width="100%"></td>
</tr>
<tr>
<td width="50%"><strong>Folders</strong><br><img src="docs/screenshots/03-folder-listing.png" alt="Nested folder with files and a breadcrumb path" width="100%"></td>
<td width="50%"><strong>Upload progress</strong><br><img src="docs/screenshots/04-upload-progress.png" alt="Large file upload in progress with byte counter and pause control" width="100%"></td>
</tr>
<tr>
<td width="50%"><strong>Pause and resume</strong><br><img src="docs/screenshots/05-resumable-upload.png" alt="Paused upload ready to resume after selecting the same file again" width="100%"></td>
<td width="50%"><strong>S3 API</strong><br><img src="docs/screenshots/06-s3-api.png" alt="Real AWS CLI commands listing buckets and files and downloading an S3 byte range" width="100%"></td>
</tr>
</table>

## Quick start

Docker Compose builds and starts Rill with a persistent volume:

~~~sh
cp .env.example .env
~~~

Edit .env and set a private access key and a strong secret. Generate a secret with:

~~~sh
openssl rand -hex 32
~~~

Then start the server:

~~~sh
docker compose up -d --build
~~~

Open [http://localhost:8080/_ui/](http://localhost:8080/_ui/) and use the login screen to sign in with the access key and secret from <code>.env</code>. The S3 endpoint is [http://localhost:8080](http://localhost:8080). In the file browser, click a file name to download it.

Compose stores files and metadata in the persistent pocket-data volume. **docker compose down** keeps the volume; **docker compose down -v** deletes it. The container runs as an unprivileged user with a read-only root filesystem.

Rill is a **single-user store**: its one configured credential can read, add, overwrite, and delete every object. It does not provide per-user permissions or public listings. Presigned URLs grant temporary access to a specific object.

The built-in listener uses HTTP. Put Rill behind HTTPS before sending credentials over an untrusted network. For HTTPS deployments, set `POCKET_COOKIE_SECURE=true` so browsers send the session cookie only over HTTPS. At a reverse proxy, disable request buffering and allow long upload times.

## Use an S3 client

Rill uses path-style S3 URLs and region us-east-1. Configure your client with the endpoint and credentials from .env.

~~~sh
export AWS_ACCESS_KEY_ID=your-access-key
export AWS_SECRET_ACCESS_KEY=your-secret
export AWS_DEFAULT_REGION=us-east-1

aws --endpoint-url http://localhost:8080 s3 mb s3://files
aws --endpoint-url http://localhost:8080 s3 cp large.iso s3://files/
aws --endpoint-url http://localhost:8080 s3 ls s3://files/
aws --endpoint-url http://localhost:8080 s3 cp s3://files/large.iso ./large.iso
~~~

Boto3 works with the same endpoint:

~~~python
import boto3
from botocore.config import Config

s3 = boto3.client(
    "s3",
    endpoint_url="http://localhost:8080",
    aws_access_key_id="your-access-key",
    aws_secret_access_key="your-secret",
    region_name="us-east-1",
    config=Config(s3={"addressing_style": "path"}),
)

s3.upload_file("large.iso", "files", "large.iso")
s3.download_file("files", "large.iso", "download.iso")
~~~

The S3 layer handles request signing and streaming; Rill stores the objects locally. Presigned GET/PUT URLs work for sharing with clients that can reach the server. The bucket and object you see in the browser are the same resources clients see over S3.

## Features

- Flat black, grey, and green theme with dense file tables and a responsive browser workspace with bucket and folder navigation, readable file sizes and dates, and clear empty and error states.
- Built-in login screen and sign-out. Browser sessions use HttpOnly, SameSite cookies, expire after 12 hours, and end on server restart. Credentials are not stored in browser storage. S3 clients continue to use signed requests.
- Filter loaded items by name, sort files, and drag and drop files to upload. For large folders, use **Load more** to search additional items.
- Streaming uploads and downloads; files are not buffered in memory in full.
- Resumable multipart uploads. The UI uploads three parts concurrently, retries temporary failures, and can resume completed parts after a disconnect or restart. Reselect the same original file to resume. The browser stores upload IDs in local storage and matches files by name, size, modification time, and sampled content.
- S3 byte-range downloads, object metadata, listings, presigned URLs, and conditional requests.
- Atomic replacement: a new object appears only after its body and checksums pass verification.
- Durable writes by default, with multipart state kept across restarts.
- Compressed and cached UI assets. The embedded HTML and JavaScript total under 16 KB compressed.

## S3 compatibility

Implemented operations cover common object storage workflows:

| Area | Supported |
|---|---|
| Buckets | Create, list, head, delete, and get location |
| Objects | Put, get, head, copy, delete, and batch delete |
| Listings | ListObjects and ListObjectsV2 with prefixes, delimiters, and pagination |
| Multipart | Initiate, upload and copy parts, list parts/uploads, complete, and abort |
| Reads | Single byte ranges, suffix ranges, ETag conditions, and date conditions |
| Writes | Atomic If-Match and If-None-Match; Content-MD5 validation |
| Checksums | S3 checksums on PUTs and parts; multipart composite CRC32, CRC32C, SHA1, and SHA256 |
| Metadata | Content type, cache control, disposition, encoding, language, and user metadata |

This is an S3-compatible **file-transfer API**, not a replacement for every AWS S3 feature. Versioning, IAM policies, ACLs, server-side encryption, object locking, tagging, notifications, lifecycle rules, virtual-hosted bucket URLs, browser POST policies, and full-object multipart checksums are not implemented. Unsupported operations or storage guarantees fail explicitly.

Limits: 5 GiB per single PUT or part; 5 TiB per completed multipart object; at most 10,000 parts; every part except the last must be at least 5 MiB. S3 XML request bodies are capped at 2 MiB and AWS signed chunks at 16 MiB.

**ETags are BLAKE3 identifiers, not MD5 hashes.** Multipart ETags also include the part count. Use S3 checksum fields or Content-MD5 when an MD5-compatible integrity check is required.

## Storage and safety

Rill keeps a SQLite index and immutable object blobs under the data directory. S3 keys are indexed as UTF-8 strings, not treated as paths, so names like a, a/b, and ../name can coexist safely. Do not rename or edit storage files manually.

With the default durable mode, Rill syncs each completed blob before acknowledging the write and uses SQLite FULL synchronous mode. Failed uploads keep the prior object intact. Startup removes unreferenced blobs left by interrupted writes; incomplete multipart uploads remain available until completed or aborted.

Stop Rill before backing up the entire data directory, including the index and SQLite WAL files. Multipart completion temporarily needs storage for both parts and the assembled object.

## Configuration

The executable, environment variables, and volume names retain their original `pocket` / `POCKET_` identifiers for compatibility with existing deployments.

| Variable | Default | Description |
|---|---|---|
| <code>POCKET_ACCESS_KEY</code> | Required | S3 access key and browser username; cannot contain a colon |
| <code>POCKET_SECRET_KEY</code> | Required | S3 secret and browser password; at least 16 characters |
| <code>POCKET_COOKIE_SECURE</code> | false | Set true behind HTTPS to restrict browser session cookies to secure connections |
| <code>POCKET_DATA</code> | data (/data in Docker) | Data directory; only one server process may use it |
| <code>POCKET_ADDR</code> | 0.0.0.0:8080 | Listen address |
| <code>POCKET_DURABLE</code> | true | Sync data before confirming writes |
| <code>POCKET_THREADS</code> | Available CPUs | Tokio worker count; 0 uses the runtime default |
| <code>POCKET_MAX_REQUESTS</code> | 128 | Maximum concurrent active requests and streams |
| <code>POCKET_PORT</code> | 8080 | Host port in Docker Compose |

## Performance

Rill is built to stream large transfers without whole-file buffering. It uses 1 MiB transfer buffers, asynchronous file I/O, backpressure, and concurrent multipart transfers.

A loopback benchmark inside the development container exceeded 10 Gb/s for both upload and download with four concurrent transfers on a 4 GiB memory-backed filesystem. That result demonstrates the application envelope; it does **not** establish sustained throughput on physical 10GbE or persistent storage. A single transfer did not consistently reach 10 Gb/s. For measured results and reproduction steps, see [performance notes](docs/performance.md).

For 10GbE deployments, test across the actual link and data volume with durability enabled. Storage needs to sustain at least 1.25 GB/s, with headroom for syncing and multipart assembly. Client speed, CPU limits, TLS, and filesystem behavior also affect throughput.

## Build and development

Requirements: Rust 1.96+, a C compiler for bundled SQLite, and Linux or Unix.

~~~sh
cargo build --locked --release
POCKET_ACCESS_KEY=pocket POCKET_SECRET_KEY=replace-with-a-long-secret target/release/pocket
~~~

Run the integration and browser tests:

~~~sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings

python3 -m venv .venv
.venv/bin/pip install -r tests/requirements.txt
.venv/bin/playwright install --with-deps chromium
.venv/bin/pytest -q tests
~~~

The Dockerfile builds a static musl executable into a scratch runtime image. To check the Compose container and volume persistence after building it:

~~~sh
docker build -t pocket:rust .
.venv/bin/python scripts/check-container.py
~~~