use http::{Request, Response, StatusCode, header};
use http_body_util::BodyExt;
use s3s::Body;
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;

const TTL: Duration = Duration::from_secs(12 * 60 * 60);
const COOKIE: &str = "pocket_session";

pub struct Auth {
    credentials: blake3::Hash,
    sessions: Mutex<HashMap<String, Instant>>,
    secure: bool,
}

#[derive(serde::Deserialize, serde::Serialize)]
struct Credentials {
    access: String,
    secret: String,
}

impl Auth {
    pub fn new(access: &str, secret: &str, secure: bool) -> Self {
        Self {
            credentials: credential_hash(access, secret),
            sessions: Mutex::new(HashMap::new()),
            secure,
        }
    }

    pub fn authorized(&self, req: &Request<Body>) -> bool {
        let mut sessions = self.sessions.lock().unwrap();
        sessions.retain(|_, expires| *expires > Instant::now());
        token(req).is_some_and(|token| sessions.contains_key(token))
    }

    pub async fn login(&self, req: Request<Body>) -> Response<Body> {
        if req
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_none_or(|v| v.split(';').next().unwrap().trim() != "application/json")
        {
            return super::response(StatusCode::UNSUPPORTED_MEDIA_TYPE, "Expected JSON\n");
        }
        let previous = token(&req).map(str::to_owned);
        let body = tokio::time::timeout(
            Duration::from_secs(10),
            http_body_util::Limited::new(req.into_body(), 16 * 1024).collect(),
        )
        .await;
        let bytes = match body {
            Ok(Ok(body)) => body.to_bytes(),
            Ok(Err(_)) => {
                return super::response(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "Invalid or oversized login\n",
                );
            }
            Err(_) => return super::response(StatusCode::REQUEST_TIMEOUT, "Login timed out\n"),
        };
        let Ok(credentials) = serde_json::from_slice::<Credentials>(&bytes) else {
            return super::response(StatusCode::BAD_REQUEST, "Invalid login\n");
        };
        if !bool::from(
            credential_hash(&credentials.access, &credentials.secret)
                .as_bytes()
                .ct_eq(self.credentials.as_bytes()),
        ) {
            tokio::time::sleep(Duration::from_millis(300)).await;
            return super::response(
                StatusCode::UNAUTHORIZED,
                "The access key or secret is incorrect.\n",
            );
        }
        let mut sessions = self.sessions.lock().unwrap();
        sessions.retain(|_, expires| *expires > Instant::now());
        if let Some(previous) = previous {
            sessions.remove(&previous);
        }
        if sessions.len() >= 1024 {
            return super::response(
                StatusCode::SERVICE_UNAVAILABLE,
                "Too many sessions. Try again later.\n",
            );
        }
        let token = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        sessions.insert(token.clone(), Instant::now() + TTL);
        self.cookie_response(&token, TTL.as_secs())
    }

    pub fn logout(&self, req: &Request<Body>) -> Response<Body> {
        if let Some(token) = token(req) {
            self.sessions.lock().unwrap().remove(token);
        }
        self.cookie_response("", 0)
    }

    fn cookie_response(&self, token: &str, age: u64) -> Response<Body> {
        let mut response = super::response(StatusCode::NO_CONTENT, "");
        response.headers_mut().insert(
            header::SET_COOKIE,
            format!(
                "{COOKIE}={token}; Path=/_ui; HttpOnly; SameSite=Strict; Max-Age={age}{}",
                if self.secure { "; Secure" } else { "" }
            )
            .parse()
            .unwrap(),
        );
        response
    }
}

fn credential_hash(access: &str, secret: &str) -> blake3::Hash {
    blake3::hash(
        &serde_json::to_vec(&Credentials {
            access: access.into(),
            secret: secret.into(),
        })
        .unwrap(),
    )
}

fn token(req: &Request<Body>) -> Option<&str> {
    req.headers()
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|v| v.trim().strip_prefix("pocket_session="))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn expired_sessions_are_rejected() {
        let auth = Auth::new("access", "secret", true);
        auth.sessions
            .lock()
            .unwrap()
            .insert("expired".into(), Instant::now() - Duration::from_secs(1));
        let req = Request::builder()
            .header(header::COOKIE, "pocket_session=expired")
            .body(Body::empty())
            .unwrap();
        assert!(!auth.authorized(&req));
        assert!(auth.sessions.lock().unwrap().is_empty());
    }
}
