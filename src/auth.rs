//! Who is signed in. The jachar.dk auth service (in the homepage repo) sets the
//! `jachar_session` cookie for the whole domain; we ask it who the cookie
//! belongs to and remember the answer for a little while.
//!
//! Environment:
//!
//! | Variable            | Default                           | Meaning                                    |
//! | ------------------- | --------------------------------- | ------------------------------------------ |
//! | `JACHAR_AUTH_URL`   | `http://127.0.0.1:8750`           | The auth service, from this machine        |
//! | `JACHAR_LOGIN_URL`  | `https://jachar.dk/auth/login`    | Sign-in page people are sent to            |
//! | `JACHAR_LOGOUT_URL` | `https://jachar.dk/auth/logout`   | Sign-out form target                       |
//! | `JACHAR_DEV_USER`   | (unset)                           | Act as this email for every request, with no auth service: local development only |

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{FromRef, FromRequestParts, Request};
use axum::http::{HeaderMap, Method, StatusCode, header, request::Parts};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::json;

const SESSION_COOKIE: &str = "jachar_session";
/// How long an answer from the auth service is reused. Signing out elsewhere
/// takes at most this long to reach this app.
const CACHE_FOR: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct User {
    pub id: i64,
    /// Lower case, verified by the sign-in provider.
    pub email: String,
    pub name: String,
    #[serde(default)]
    pub picture: Option<String>,
}

pub struct Auth {
    url: String,
    pub login_url: String,
    pub logout_url: String,
    /// The account page (name, password, linked Google/GitHub).
    pub account_url: String,
    dev_user: Option<User>,
    http: reqwest::Client,
    cache: Mutex<HashMap<String, (Instant, User)>>,
}

fn var(name: &str, default: &str) -> String {
    std::env::var(name).ok().filter(|v| !v.is_empty()).unwrap_or_else(|| default.to_string())
}

impl Auth {
    pub fn from_env() -> Self {
        let dev_user = std::env::var("JACHAR_DEV_USER").ok().filter(|e| !e.is_empty()).map(|email| {
            eprintln!("WARNING: JACHAR_DEV_USER is set: every request acts as {email}. Local development only.");
            let email = email.trim().to_lowercase();
            User { id: 0, name: email.split('@').next().unwrap_or("dev").to_string(), email, picture: None }
        });
        Auth {
            url: var("JACHAR_AUTH_URL", "http://127.0.0.1:8750").trim_end_matches('/').to_string(),
            login_url: var("JACHAR_LOGIN_URL", "https://jachar.dk/auth/login"),
            logout_url: var("JACHAR_LOGOUT_URL", "https://jachar.dk/auth/logout"),
            account_url: var("JACHAR_ACCOUNT_URL", "https://jachar.dk/auth/account"),
            dev_user,
            http: reqwest::Client::builder().timeout(Duration::from_secs(5)).build().expect("HTTP client"),
            cache: Mutex::default(),
        }
    }

    /// Every request acts as `user`, without asking the auth service: for the splitters
    /// kept in a browser, which are worked on in a database of their own.
    pub fn fixed(user: User) -> Self {
        Auth {
            url: String::new(),
            login_url: String::new(),
            logout_url: String::new(),
            account_url: String::new(),
            dev_user: Some(user),
            http: reqwest::Client::new(),
            cache: Mutex::default(),
        }
    }

    /// The signed-in user of a request.
    pub async fn user(&self, headers: &HeaderMap) -> Result<User, AuthError> {
        if let Some(u) = &self.dev_user {
            return Ok(u.clone());
        }
        let token = cookie(headers, SESSION_COOKIE).ok_or(AuthError::SignedOut)?;
        {
            let cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((at, u)) = cache.get(&token)
                && at.elapsed() < CACHE_FOR
            {
                return Ok(u.clone());
            }
        }
        let res = self
            .http
            .get(format!("{}/internal/session", self.url))
            .header("X-Session-Token", &token)
            .send()
            .await
            .map_err(|e| {
                eprintln!("auth service unreachable: {e}");
                AuthError::Unavailable
            })?;
        match res.status() {
            StatusCode::OK => {
                let user: User = res.json().await.map_err(|e| {
                    eprintln!("unexpected answer from the auth service: {e}");
                    AuthError::Unavailable
                })?;
                let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
                if cache.len() > 1000 {
                    cache.retain(|_, (at, _)| at.elapsed() < CACHE_FOR);
                }
                cache.insert(token, (Instant::now(), user.clone()));
                Ok(user)
            }
            StatusCode::UNAUTHORIZED => {
                self.cache.lock().unwrap_or_else(|e| e.into_inner()).remove(&token);
                Err(AuthError::SignedOut)
            }
            s => {
                eprintln!("auth service answered {s}");
                Err(AuthError::Unavailable)
            }
        }
    }

    pub fn reject(&self, e: AuthError) -> Response {
        let (status, msg) = match e {
            AuthError::SignedOut => (StatusCode::UNAUTHORIZED, "Please sign in"),
            AuthError::Unavailable => (StatusCode::SERVICE_UNAVAILABLE, "Sign-in is unavailable right now, please try again"),
        };
        (status, Json(json!({ "error": msg, "login_url": self.login_url }))).into_response()
    }
}

#[derive(Debug)]
pub enum AuthError {
    SignedOut,
    Unavailable,
}

/// The value of cookie `name` in the request.
pub fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.trim().to_string())
}

/// Extracting a `User` answers 401 (with the sign-in URL) when nobody is signed in.
impl<S> FromRequestParts<S> for User
where
    S: Send + Sync,
    Arc<Auth>: FromRef<S>,
{
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Response> {
        let auth = Arc::<Auth>::from_ref(state);
        auth.user(&parts.headers).await.map_err(|e| auth.reject(e))
    }
}

/// Refuse changes sent from other sites' pages. The session cookie is
/// SameSite=Lax, which already keeps other sites out; this also keeps scripts
/// on the other jachar.dk subdomains out, since they count as the same site.
///
/// `Origin: null` is let through: with `Referrer-Policy: no-referrer` (set by
/// Caddy) browsers send it on every POST, even from our own pages.
pub async fn same_origin(req: Request, next: Next) -> Response {
    if !matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS) {
        let origin = req.headers().get(header::ORIGIN).and_then(|v| v.to_str().ok()).filter(|o| *o != "null");
        let host = req.headers().get(header::HOST).and_then(|v| v.to_str().ok());
        if let Some(origin) = origin {
            let origin_host = origin.split_once("://").map(|(_, h)| h);
            if origin_host.is_none() || origin_host != host {
                return (StatusCode::FORBIDDEN, Json(json!({ "error": "Cross-site request refused" }))).into_response();
            }
        }
    }
    next.run(req).await
}
