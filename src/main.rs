mod auth;
mod checks;
mod s3;
mod store;
use http::{Request, Response, StatusCode, header};
use hyper::{body::Incoming, service::service_fn};
use hyper_util::rt::TokioIo;
use s3s::{
    Body,
    auth::SimpleAuth,
    service::{S3Service, S3ServiceBuilder},
};
use std::{convert::Infallible, sync::Arc, time::Duration};

struct App {
    s3: S3Service,
    web: S3Service,
    auth: auth::Auth,
    slots: Arc<tokio::sync::Semaphore>,
}
fn response(status: StatusCode, content: &'static str) -> Response<Body> {
    Response::builder()
        .status(status)
        .body(Body::from(bytes::Bytes::from_static(content.as_bytes())))
        .unwrap()
}
impl App {
    async fn handle(&self, req: Request<Incoming>) -> Result<Response<Body>, Infallible> {
        if req.uri().path() == "/_health" {
            return Ok(response(StatusCode::OK, "ok\n"));
        }
        let Ok(permit) = self.slots.clone().try_acquire_owned() else {
            return Ok(response(
                StatusCode::SERVICE_UNAVAILABLE,
                "Busy; retry shortly\n",
            ));
        };
        let is_gateway = req.uri().path().starts_with("/_ui/s3/");
        let is_ui = req.uri().path() == "/_ui" || req.uri().path().starts_with("/_ui/");
        let mut resp = self.dispatch(req).await?;
        if is_ui {
            let h = resp.headers_mut();
            h.insert("x-content-type-options", "nosniff".parse().unwrap());
            if is_gateway {
                // Object metadata must not allow private downloads to bypass session checks.
                h.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
            } else {
                h.entry(header::CACHE_CONTROL)
                    .or_insert("no-store".parse().unwrap());
            }
            h.insert("referrer-policy", "no-referrer".parse().unwrap());
            h.insert("content-security-policy", "default-src 'none'; script-src 'self'; connect-src 'self'; style-src 'unsafe-inline'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'".parse().unwrap());
        }
        Ok(resp.map(|inner| {
            Body::http_body(GuardedBody {
                inner,
                _permit: permit,
            })
        }))
    }
    async fn dispatch(&self, req: Request<Incoming>) -> Result<Response<Body>, Infallible> {
        let mut req = req.map(Body::http_body);
        let path = req.uri().path().to_owned();
        if path == "/_health" {
            return Ok(response(StatusCode::OK, "ok\n"));
        }
        if path == "/"
            && req
                .headers()
                .get(header::ACCEPT)
                .is_some_and(|v| v.as_bytes().windows(9).any(|x| x == b"text/html"))
        {
            let mut r = response(StatusCode::TEMPORARY_REDIRECT, "");
            r.headers_mut()
                .insert(header::LOCATION, "/_ui/".parse().unwrap());
            return Ok(r);
        }
        if path.starts_with("/_ui/") || path == "/_ui" {
            let public_asset = matches!(path.as_str(), "/_ui" | "/_ui/" | "/_ui/app.js")
                && matches!(*req.method(), http::Method::GET | http::Method::HEAD);
            if !public_asset
                && req
                    .headers()
                    .get("sec-fetch-site")
                    .is_some_and(|v| v == "cross-site")
            {
                return Ok(response(
                    StatusCode::FORBIDDEN,
                    "Cross-site request denied\n",
                ));
            }
            if !matches!(*req.method(), http::Method::GET | http::Method::HEAD)
                && req
                    .headers()
                    .get("x-pocket-request")
                    .is_none_or(|v| v != "1")
            {
                return Ok(response(StatusCode::FORBIDDEN, "Missing request header\n"));
            }
            if path == "/_ui/login" {
                return Ok(if req.method() == http::Method::POST {
                    self.auth.login(req).await
                } else {
                    response(StatusCode::METHOD_NOT_ALLOWED, "Use POST\n")
                });
            }
            if path == "/_ui/logout" {
                return Ok(if req.method() == http::Method::POST {
                    self.auth.logout(&req)
                } else {
                    response(StatusCode::METHOD_NOT_ALLOWED, "Use POST\n")
                });
            }
            if (path.starts_with("/_ui/s3/") || path == "/_ui/session")
                && !self.auth.authorized(&req)
            {
                return Ok(response(StatusCode::UNAUTHORIZED, "Please sign in\n"));
            }
            if path == "/_ui/session" {
                return Ok(if req.method() == http::Method::GET {
                    response(StatusCode::NO_CONTENT, "")
                } else {
                    response(StatusCode::METHOD_NOT_ALLOWED, "Use GET\n")
                });
            }
            let r = if path == "/_ui/" || path == "/_ui" {
                asset(
                    &req,
                    include_bytes!("../web/index.html"),
                    include_bytes!(concat!(env!("OUT_DIR"), "/index.html.gz")),
                    "text/html; charset=utf-8",
                )
            } else if path == "/_ui/app.js" {
                asset(
                    &req,
                    include_bytes!("../web/app.js"),
                    include_bytes!(concat!(env!("OUT_DIR"), "/app.js.gz")),
                    "text/javascript; charset=utf-8",
                )
            } else if path.starts_with("/_ui/s3/") {
                let mut parts = req.uri().clone().into_parts();
                let pq = req
                    .uri()
                    .path_and_query()
                    .unwrap()
                    .as_str()
                    .strip_prefix("/_ui/s3")
                    .unwrap();
                parts.path_and_query = Some(pq.parse().unwrap());
                *req.uri_mut() = http::Uri::from_parts(parts).unwrap();
                req.headers_mut().remove(header::AUTHORIZATION);
                // The browser gateway accepts only sessions, never query signatures.
                if req
                    .uri()
                    .query()
                    .is_some_and(|q| q.to_ascii_lowercase().contains("x-amz-"))
                {
                    return Ok(response(
                        StatusCode::BAD_REQUEST,
                        "Signed queries belong on the S3 endpoint\n",
                    ));
                }
                let download = matches!(*req.method(), http::Method::GET | http::Method::HEAD)
                    && req.uri().path().trim_start_matches('/').contains('/')
                    && req.uri().query().is_none();
                let mut r = self.web.call(req).await.unwrap_or_else(|e| {
                    eprintln!("web: {e}");
                    response(StatusCode::INTERNAL_SERVER_ERROR, "Request failed\n")
                });
                if download {
                    r.headers_mut()
                        .insert(header::CONTENT_DISPOSITION, "attachment".parse().unwrap());
                    r.headers_mut().insert(
                        header::CONTENT_TYPE,
                        "application/octet-stream".parse().unwrap(),
                    );
                }
                r
            } else {
                response(StatusCode::NOT_FOUND, "Not found\n")
            };
            return Ok(r);
        }
        let mut response = self.s3.call(req).await.unwrap_or_else(|e| {
            eprintln!("s3: {e}");
            response(StatusCode::INTERNAL_SERVER_ERROR, "Request failed\n")
        });
        // A presigned HTML/SVG object shares the UI origin. Never let uploaded
        // active content execute with the browser's session cookie.
        response.headers_mut().insert(
            "content-security-policy",
            "sandbox; default-src 'none'; frame-ancestors 'none'"
                .parse()
                .unwrap(),
        );
        response
            .headers_mut()
            .insert("x-content-type-options", "nosniff".parse().unwrap());
        response
            .headers_mut()
            .insert("referrer-policy", "no-referrer".parse().unwrap());
        Ok(response)
    }
}
// Keep the admission permit until the response stream is consumed or disconnected.
struct GuardedBody {
    inner: Body,
    _permit: tokio::sync::OwnedSemaphorePermit,
}
impl hyper::body::Body for GuardedBody {
    type Data = bytes::Bytes;
    type Error = <Body as hyper::body::Body>::Error;
    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<hyper::body::Frame<Self::Data>, Self::Error>>> {
        std::pin::Pin::new(&mut self.inner).poll_frame(cx)
    }
    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }
    fn size_hint(&self) -> hyper::body::SizeHint {
        self.inner.size_hint()
    }
}
fn asset(
    req: &Request<Body>,
    plain: &'static [u8],
    gzip: &'static [u8],
    content_type: &'static str,
) -> Response<Body> {
    let compress = req
        .headers()
        .get(header::ACCEPT_ENCODING)
        .and_then(|h| h.to_str().ok())
        .is_some_and(|h| h.split(',').any(|v| v.trim() == "gzip"));
    let data = if compress { gzip } else { plain };
    let etag = format!("\"{}\"", blake3::hash(data).to_hex());
    let cached = req
        .headers()
        .get(header::IF_NONE_MATCH)
        .is_some_and(|v| v.as_bytes() == etag.as_bytes());
    let mut r = Response::builder()
        .status(if cached {
            StatusCode::NOT_MODIFIED
        } else {
            StatusCode::OK
        })
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CACHE_CONTROL, "private, no-cache")
        .header(header::ETAG, etag)
        .header(header::VARY, "Accept-Encoding")
        .body(Body::from(bytes::Bytes::from_static(if cached {
            b""
        } else {
            data
        })))
        .unwrap();
    if compress {
        r.headers_mut()
            .insert(header::CONTENT_ENCODING, "gzip".parse().unwrap());
    }
    r
}
fn env(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.into())
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let addr = env("POCKET_ADDR", "0.0.0.0:8080");
    if std::env::args().nth(1).as_deref() == Some("healthcheck") {
        use std::io::{Read, Write};
        let addr: std::net::SocketAddr = addr.parse()?;
        let addr = std::net::SocketAddr::new(
            if addr.ip().is_unspecified() {
                std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
            } else {
                addr.ip()
            },
            addr.port(),
        );
        let mut s = std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(3))?;
        s.set_read_timeout(Some(Duration::from_secs(3)))?;
        s.write_all(b"GET /_health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")?;
        let mut b = [0; 64];
        let n = s.read(&mut b)?;
        if !b[..n].starts_with(b"HTTP/1.1 200") {
            return Err("Unhealthy".into());
        }
        return Ok(());
    }
    let access = std::env::var("POCKET_ACCESS_KEY").map_err(|_| "Set POCKET_ACCESS_KEY")?;
    let secret = std::env::var("POCKET_SECRET_KEY")
        .map_err(|_| "Set POCKET_SECRET_KEY (at least 16 characters)")?;
    if access.is_empty() || access.contains(':') || secret.len() < 16 {
        return Err(
            "Access key must be nonempty without ':', secret must have at least 16 characters"
                .into(),
        );
    }
    let root = std::path::PathBuf::from(env("POCKET_DATA", "data"));
    std::fs::create_dir_all(&root)?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(root.join(".lock"))?;
    lock.try_lock()
        .map_err(|_| "Data directory already in use")?;
    let durable: bool = env("POCKET_DURABLE", "true")
        .parse()
        .map_err(|_| "POCKET_DURABLE must be true or false")?;
    let max_requests: usize = env("POCKET_MAX_REQUESTS", "128").parse()?;
    if max_requests == 0 {
        return Err("POCKET_MAX_REQUESTS must be positive".into());
    }
    let store = store::Store::open(root, durable)?;
    let cookie_secure: bool = env("POCKET_COOKIE_SECURE", "false")
        .parse()
        .map_err(|_| "POCKET_COOKIE_SECURE must be true or false")?;
    let auth = auth::Auth::new(&access, &secret, cookie_secure);
    let mut builder = S3ServiceBuilder::new(store.clone());
    builder.set_auth(SimpleAuth::from_single(access, secret));
    let mut config = s3s::config::S3Config::default();
    config.xml_max_body_size = 2 * 1024 * 1024;
    config.aws_chunked_stream_max_chunk_size = 16 * 1024 * 1024;
    let config = Arc::new(s3s::config::StaticConfigProvider::new(Arc::new(config)));
    builder.set_config(config.clone());
    let mut web = S3ServiceBuilder::new(store);
    web.set_config(config);
    let app = Arc::new(App {
        s3: builder.build(),
        web: web.build(),
        auth,
        slots: Arc::new(tokio::sync::Semaphore::new(max_requests)),
    });
    let threads: usize = env("POCKET_THREADS", "0").parse()?;
    let mut runtime = tokio::runtime::Builder::new_multi_thread();
    runtime.enable_all();
    if threads > 0 {
        runtime.worker_threads(threads);
    }
    runtime.build()?.block_on(async move {
        let listener=tokio::net::TcpListener::bind(&addr).await?;
        eprintln!("Pocket: http://{addr}/_ui/ (S3 at /)");
        let graceful=hyper_util::server::graceful::GracefulShutdown::new();
        let stop=async {let mut term=tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).unwrap();tokio::select!{_=tokio::signal::ctrl_c()=>{},_=term.recv()=>{}}};tokio::pin!(stop);
        let connections=Arc::new(tokio::sync::Semaphore::new(1024));
        loop {tokio::select! {
            _=&mut stop=>break,
            accept=listener.accept()=>{let (socket,_)=accept?;socket.set_nodelay(true)?;
                let Ok(permit)=connections.clone().try_acquire_owned() else {continue;};
                let app=app.clone();
                let conn=hyper::server::conn::http1::Builder::new().timer(hyper_util::rt::TokioTimer::new()).header_read_timeout(Duration::from_secs(30)).max_buf_size(1024*1024).serve_connection(TokioIo::new(socket),service_fn(move |req|{let app=app.clone();async move{app.handle(req).await}}));
                let conn=graceful.watch(conn);tokio::spawn(async move{let _permit=permit;let _=conn.await;});
            }
        }}
        tokio::select!{_=graceful.shutdown()=>{},_=tokio::time::sleep(Duration::from_secs(30))=>{}}
        Ok::<_,Box<dyn std::error::Error>>(())
    })?;
    drop(lock);
    Ok(())
}
