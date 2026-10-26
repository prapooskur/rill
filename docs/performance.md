# Performance evidence

Measured 2026-10-26 UTC in the development sandbox: Linux, AMD EPYC virtual CPU, 12 exposed CPUs, approximately 15 GiB RAM. Client and server share this host. The server is the final static musl executable in a scratch Docker image, reached through Docker's published TCP port. Uploads use authenticated S3 presigned PUTs (`UNSIGNED-PAYLOAD`), streaming BLAKE3 ETags, and default durability (`sync_all` plus SQLite FULL). Downloads use presigned GETs. HTTP payloads are not compressed. No TLS was used.

The container's data directory was a **4 GiB tmpfs**. This measures the application/network-stack envelope and does **not** establish physical disk or NIC throughput. In particular, `sync_all` on tmpfs does not exercise persistent storage. Each run uploads a new immutable copy of every object before downloading it; all downloaded data is SHA-256 checked against the client source after timing. The payload file is generated from random bytes. Downloads are memory resident. Rates are decimal gigabits of application payload per second, not Ethernet wire rates.

| Run | 4 × 256 MiB upload, Gb/s | 4 × 256 MiB download, Gb/s |
|---|---:|---:|
| 1 | 11.54 | 43.96 |
| 2 | 12.52 | 44.59 |
| 3 | 18.47 | 44.10 |
| 4 | 21.02 | 44.36 |
| 5 | 21.00 | 45.13 |

[Raw four-transfer results](benchmarks/container-four-transfers.json).

A single 512 MiB transfer measured **5.35–10.96 Gb/s upload** and **18.42–19.66 Gb/s download**, depending on the run. [Raw single-transfer results](benchmarks/container-one-transfer.json). A single upload does not consistently reach 10 Gb/s here. Use parallel multipart transfers for the aggregate target; the UI uses three concurrent parts and the benchmark above uses four objects.

Earlier measurements on this sandbox's persistent overlay filesystem reached only 6.6–9.6 Gb/s upload with four transfers. This is why the memory-backed result must not be used as a claim about sustained persistent-storage performance. Actual deployment hardware, including durable storage, TLS if used, and a separate 10GbE client, remains an open validation requirement.

## Reproduce the application envelope

Install `tests/requirements.txt`, then:

```sh
docker build -t pocket:rust .
docker run -d --name pocket-bench \
  --tmpfs /data:rw,size=4g,uid=65532,gid=65532 \
  -p 18083:8080 \
  -e POCKET_ACCESS_KEY=benchmark \
  -e POCKET_SECRET_KEY=benchmark-secret-sixteen \
  pocket:rust

export POCKET_ACCESS_KEY=benchmark
export POCKET_SECRET_KEY=benchmark-secret-sixteen
.venv/bin/python scripts/bench.py \
  --endpoint http://127.0.0.1:18083 \
  --mib 256 --concurrency 4 --rounds 5 \
  --output bench-results/container.json

docker rm -f pocket-bench
```

The benchmark creates a randomly named bucket, cleans up its objects, and deletes the bucket even if a transfer fails. It requires `curl`. Credentials are read from the environment, not arguments. Allocate more tmpfs space if increasing the data set: an overwrite retains the previous object until its replacement commits.

For a **real deployment acceptance test**, use the normal persistent volume, run the client on a different machine across the intended 10GbE link, and set `--endpoint` to the actual service URL. Keep default durability enabled. First use `iperf3` to verify the link and an independent disk benchmark to verify sustained storage bandwidth. Use larger objects and multiple rounds, record server/client CPU and memory, and distinguish cold-storage reads from page-cache reads. A 10GbE link cannot carry a full 10.0 Gb/s of HTTP payload because Ethernet/TCP overhead consumes some wire bandwidth; compare against the measured usable link rate. This repository does not yet contain that hardware test.

## Artifact and correctness checks

The benchmark artifact (commit `551a9cc`) had Docker image manifest `sha256:03ec12a7dacdd011eae2db97acfa4b67cfe1a3d1cdd1ef9f849671887c809707`. Its executable is 7,213,680 bytes, with SHA-256 `244324521d2c163c379aaf7f3564c5b1af7650ccb3add7c475b82c8b4c13916c`. Docker reports approximately 10.8 MB local image storage including compressed and unpacked content; the runtime contains only this executable and its data directory. The embedded gzip HTML and JavaScript total 3,992 bytes.

Current correctness/deployment validation uses image `sha256:8a9d293463688f3d65888f23f9d321d090afadf5733101628bc2cd60293a087d`, executable SHA-256 `1330292f5ddbe942aa9aa367df8929ef819adfea5bd7679dba7a7cf3208c8165` (7,221,872 bytes): **22 integration/browser tests passed**, including real boto3 default-checksum transfers, AWS chunked checksum trailers, presigned URLs, multipart copy, restart/resume, atomic failure handling, conditional-write races, range/date validators, garbage collection, uploaded-content isolation, and rejection of unsupported encryption/retention/ACL promises. Formatting and Clippy passed. The Compose smoke check verifies its health check, non-root user, read-only root filesystem, browser endpoint, S3 operations, and volume persistence across restart.
