use std::collections::HashMap;

use axum::extract::{Query, Request, State};
use axum::http::header::{HeaderMap, HeaderValue, COOKIE, SET_COOKIE};
use axum::http::{StatusCode, Uri};
use axum::middleware::Next;
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::Form;
use hmac::{Hmac, Mac};
use rand::Rng;
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use crate::app::AppState;
use crate::config;
use crate::templates;

type HmacSha256 = Hmac<Sha256>;

pub fn make_token(password: &str, nonce: &str, expires: i64) -> String {
    let mut mac = HmacSha256::new_from_slice(password.as_bytes()).expect("hmac accepts any key");
    mac.update(format!("{expires}|{nonce}").as_bytes());
    format!("{expires}|{nonce}|{}", hex::encode(mac.finalize().into_bytes()))
}

pub fn check_token(password: &str, token: &str, now: i64) -> bool {
    let mut parts = token.split('|');
    let (Some(expires), Some(nonce), Some(_)) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    if parts.next().is_some() {
        return false;
    }
    let Ok(expires) = expires.parse::<i64>() else {
        return false;
    };
    if now > expires {
        return false;
    }
    ct_eq(&make_token(password, nonce, expires), token)
}

pub fn ct_eq(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y))
            == 0
}

pub fn session_active(headers: &HeaderMap) -> bool {
    !config::password().is_empty() && cookie_value(headers, config::SESSION_COOKIE).is_some()
}

fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .find_map(|part| {
            let (key, value) = part.trim().split_once('=')?;
            (key == name).then(|| value.to_string())
        })
}

pub async fn gate(request: Request, next: Next) -> Response {
    let path = request.uri().path().to_string();
    let password = config::password();
    if path.starts_with("/api/plugin/") {
        let token = config::plugin_token();
        let sent = request
            .headers()
            .get("x-api-key")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_string();
        if !token.is_empty() && !ct_eq(&sent, &token) {
            return (
                StatusCode::UNAUTHORIZED,
                axum::Json(serde_json::json!({ "error": "Invalid plugin token" })),
            )
                .into_response();
        }
    } else if !password.is_empty() && path != "/login" && !path.starts_with("/static/") {
        let token = cookie_value(request.headers(), config::SESSION_COOKIE).unwrap_or_default();
        if !check_token(&password, &token, config::now()) {
            return Redirect::to("/login").into_response();
        }
    }
    next.run(request).await
}

#[derive(Serialize)]
pub struct UrlCtx {
    pub path: String,
    pub query: String,
}

#[derive(Serialize)]
pub struct RequestCtx {
    pub url: UrlCtx,
}

#[derive(Serialize)]
struct LoginCtx {
    session: bool,
    static_v: i64,
    request: RequestCtx,
    error: Option<String>,
}

pub fn request_ctx(uri: &Uri) -> RequestCtx {
    RequestCtx {
        url: UrlCtx {
            path: uri.path().to_string(),
            query: uri.query().unwrap_or("").to_string(),
        },
    }
}

pub async fn login_form(
    State(state): State<AppState>,
    uri: Uri,
    Query(params): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Html<String> {
    let context = LoginCtx {
        session: session_active(&headers),
        static_v: config::static_v(),
        request: request_ctx(&uri),
        error: params.get("error").cloned(),
    };
    Html(templates::render(&state.env, "login.html", context))
}

#[derive(Deserialize)]
pub struct LoginForm {
    password: String,
}

pub async fn login(Form(form): Form<LoginForm>) -> Response {
    let password = config::password();
    if !ct_eq(&form.password, &password) {
        return Redirect::to("/login?error=Wrong+password").into_response();
    }
    let mut rng = rand::thread_rng();
    let nonce = hex::encode(rng.gen::<[u8; 16]>());
    let expires = config::now() + 30 * 86400;
    let token = make_token(&password, &nonce, expires);
    with_cookie(
        Redirect::to("/").into_response(),
        &format!(
            "{}={}; HttpOnly; Max-Age=2592000; Path=/; SameSite=lax",
            config::SESSION_COOKIE,
            token
        ),
    )
}

pub async fn logout() -> Response {
    let stamp = chrono::DateTime::from_timestamp(config::now(), 0).unwrap_or_default();
    with_cookie(
        Redirect::to("/login").into_response(),
        &format!(
            "{}=\"\"; expires={}; Max-Age=0; Path=/; SameSite=lax",
            config::SESSION_COOKIE,
            stamp.format("%a, %d %b %Y %H:%M:%S GMT")
        ),
    )
}

fn with_cookie(mut response: Response, cookie: &str) -> Response {
    if let Ok(value) = HeaderValue::from_str(cookie) {
        response.headers_mut().insert(SET_COOKIE, value);
    }
    response
}
