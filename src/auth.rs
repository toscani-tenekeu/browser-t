use crate::App;
use argon2::password_hash::{rand_core::OsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use axum::extract::FromRequestParts;
use axum::http::{request::Parts, HeaderMap, StatusCode};
use rand::RngCore;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const COOKIE: &str = "bt_session";
pub const SESSION_TTL: i64 = 30 * 24 * 3600;

pub fn hash_password(pw: &str) -> anyhow::Result<String> {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(pw.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| anyhow::anyhow!("hash: {e}"))
}

pub fn verify_password(pw: &str, hash: &str) -> bool {
    PasswordHash::new(hash)
        .map(|h| Argon2::default().verify_password(pw.as_bytes(), &h).is_ok())
        .unwrap_or(false)
}

pub fn new_token() -> String {
    let mut b = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut b);
    hex::encode(b)
}

pub fn token_hash(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

pub fn cookie_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(axum::http::header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v)
}

pub fn is_authed(app: &App, headers: &HeaderMap) -> bool {
    cookie_value(headers, COOKIE)
        .map(|t| app.db.session_valid(&token_hash(t)))
        .unwrap_or(false)
}

pub fn client_ip(headers: &HeaderMap) -> String {
    headers
        .get("x-real-ip")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("local")
        .to_string()
}

/// Extractor that only succeeds for a signed-in request.
pub struct Authed;

impl FromRequestParts<Arc<App>> for Authed {
    type Rejection = StatusCode;
    async fn from_request_parts(parts: &mut Parts, app: &Arc<App>) -> Result<Self, Self::Rejection> {
        if is_authed(app, &parts.headers) {
            Ok(Authed)
        } else {
            Err(StatusCode::UNAUTHORIZED)
        }
    }
}

/// Failed-login limiter: 5 failures per IP and 30 overall per 15 minutes.
#[derive(Default)]
pub struct Limiter(Mutex<HashMap<String, Vec<Instant>>>);

const WINDOW: Duration = Duration::from_secs(15 * 60);

impl Limiter {
    pub fn blocked(&self, ip: &str) -> bool {
        let mut m = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let mut total = 0;
        for v in m.values_mut() {
            v.retain(|t| now.duration_since(*t) < WINDOW);
            total += v.len();
        }
        m.retain(|_, v| !v.is_empty());
        m.get(ip).map(|v| v.len()).unwrap_or(0) >= 5 || total >= 30
    }
    pub fn fail(&self, ip: &str) {
        let mut m = self.0.lock().unwrap_or_else(|e| e.into_inner());
        m.entry(ip.to_string()).or_default().push(Instant::now());
    }
    pub fn clear(&self, ip: &str) {
        let mut m = self.0.lock().unwrap_or_else(|e| e.into_inner());
        m.remove(ip);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_roundtrip() {
        let h = hash_password("correct horse").unwrap();
        assert!(verify_password("correct horse", &h));
        assert!(!verify_password("wrong", &h));
    }

    #[test]
    fn cookie_parse() {
        let mut h = HeaderMap::new();
        h.insert("cookie", "a=1; bt_session=abc; c=3".parse().unwrap());
        assert_eq!(cookie_value(&h, COOKIE), Some("abc"));
        assert_eq!(cookie_value(&h, "x"), None);
    }

    #[test]
    fn limiter_blocks_after_five() {
        let l = Limiter::default();
        for _ in 0..5 {
            assert!(!l.blocked("1.2.3.4"));
            l.fail("1.2.3.4");
        }
        assert!(l.blocked("1.2.3.4"));
        assert!(!l.blocked("5.6.7.8"));
    }
}
