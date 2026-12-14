//! Sign-in through Cloudflare Access: a server behind an Access application (with
//! Entra ID or another identity provider) gets every request with the signed token
//! of Access in `Cf-Access-Jwt-Assertion`; Access removes the `Authorization` header
//! of clients that signed in with OAuth. The token is checked here (RS256 with the
//! public keys of the team, issuer, audience, time) and gives the identity: the email
//! of a user or the client id of a service token, with the groups of a custom claim
//! qualified as `id:group`. The header alone proves nothing: servers reachable
//! without Access get it from anybody.

use crate::external::{BoxFuture, Incoming, Outcome};
use axum::extract::{Request, State};
use axum::http::header::{HOST, ORIGIN};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use openecraft_parts::access::{Identity, Provider};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Header with the token of Access (lower case, as `http` keeps header names).
pub const ASSERTION_HEADER: &str = "cf-access-jwt-assertion";
/// Header in which browsers say where a request comes from.
const SEC_FETCH_SITE: &str = "sec-fetch-site";
const FORWARDED_HOST: &str = "x-forwarded-host";
/// Kind of the provider in [`Provider::kind`].
pub const KIND: &str = "cloudflare_access";
/// Clock difference to Cloudflare tolerated for `exp` and `nbf`.
const LEEWAY_SECS: u64 = 60;
/// Unknown key ids fetch the keys again at most this often (Access rotates them every
/// six weeks; forged tokens must not make the server fetch on every request).
const REFETCH_AFTER: Duration = Duration::from_secs(30);
/// A failed fetch is tried again after this time at the earliest.
const RETRY_AFTER: Duration = Duration::from_secs(5);
/// Longest wait for the keys.
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);

/// The Access application of a server (`cloudflare_access` in `access.json`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CloudflareAccess {
    /// Short name: the provider of the accounts and the qualifier of their groups.
    pub id: String,
    pub title: String,
    /// Team domain of Cloudflare Zero Trust, `yourteam.cloudflareaccess.com`.
    pub team_domain: String,
    /// Application Audience (AUD) tags accepted (one per Access application).
    pub audience: Vec<String>,
    /// Claim under `custom` with the groups of the identity provider (configured as
    /// an OIDC claim or SAML attribute of the Access application); empty: no groups.
    pub groups_claim: String,
}

impl Default for CloudflareAccess {
    fn default() -> Self {
        CloudflareAccess { id: "cf".into(), title: String::new(), team_domain: String::new(), audience: Vec::new(), groups_claim: String::new() }
    }
}

impl CloudflareAccess {
    pub fn check(&self) -> Result<(), String> {
        if self.id.trim().is_empty() || self.id.contains(':') {
            return Err("cloudflare_access: id must not be empty or contain ':'".into());
        }
        let host = self.host();
        if host.is_empty() || host.contains(['/', ' ', '?', '#', '@']) {
            return Err("cloudflare_access: team_domain must be a host name such as yourteam.cloudflareaccess.com".into());
        }
        if self.audience.iter().all(|a| a.trim().is_empty()) {
            return Err("cloudflare_access: audience needs the AUD tag of the Access application".into());
        }
        Ok(())
    }

    /// The team domain without scheme and trailing slash.
    fn host(&self) -> String {
        let d = self.team_domain.trim();
        let d = d.strip_prefix("https://").unwrap_or(d);
        d.trim_end_matches('/').to_ascii_lowercase()
    }

    /// `iss` of the tokens.
    pub fn issuer(&self) -> String {
        format!("https://{}", self.host())
    }

    /// Where the public keys of the team are.
    pub fn certs_url(&self) -> String {
        format!("{}/cdn-cgi/access/certs", self.issuer())
    }

    pub fn provider(&self) -> Provider {
        let title = if self.title.trim().is_empty() { "Cloudflare Access".to_string() } else { self.title.clone() };
        Provider { id: self.id.trim().to_string(), title, kind: KIND.into() }
    }
}

/// Why a token was not accepted.
#[derive(Clone, Debug, PartialEq)]
pub enum TokenError {
    /// Signed with a key the server does not have (yet).
    UnknownKey(String),
    Invalid(String),
}

impl std::fmt::Display for TokenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TokenError::UnknownKey(kid) => write!(f, "unknown signing key '{kid}'"),
            TokenError::Invalid(e) => f.write_str(e),
        }
    }
}

fn invalid(e: impl Into<String>) -> TokenError {
    TokenError::Invalid(e.into())
}

/// Public RSA keys of a team by key id (`keys` of the certs answer, JWK).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KeySet {
    keys: HashMap<String, (Vec<u8>, Vec<u8>)>,
}

impl KeySet {
    pub fn parse(json: &str) -> Result<KeySet, String> {
        let v: Value = serde_json::from_str(json).map_err(|e| format!("keys of Cloudflare Access: {e}"))?;
        let mut keys = HashMap::new();
        for k in v.get("keys").and_then(Value::as_array).into_iter().flatten() {
            let text = |name: &str| k.get(name).and_then(Value::as_str).unwrap_or_default();
            if text("kty") != "RSA" || text("kid").is_empty() {
                continue;
            }
            match (URL_SAFE_NO_PAD.decode(text("n")), URL_SAFE_NO_PAD.decode(text("e"))) {
                (Ok(n), Ok(e)) if !n.is_empty() && !e.is_empty() => {
                    keys.insert(text("kid").to_string(), (n, e));
                }
                _ => {}
            }
        }
        if keys.is_empty() {
            return Err("keys of Cloudflare Access: no RSA key".into());
        }
        Ok(KeySet { keys })
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }
}

/// Checks a token of Access and gives the identity it was issued for.
pub fn verify(config: &CloudflareAccess, keys: &KeySet, token: &str, now: u64) -> Result<Identity, TokenError> {
    let mut parts = token.trim().split('.');
    let (Some(head), Some(body), Some(signature), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return Err(invalid("not a JSON web token"));
    };
    let decode = |part: &str| URL_SAFE_NO_PAD.decode(part).map_err(|_| invalid("not a JSON web token"));
    let header: Value = serde_json::from_slice(&decode(head)?).map_err(|_| invalid("not a JSON web token"))?;
    if header.get("alg").and_then(Value::as_str) != Some("RS256") {
        return Err(invalid("token not signed with RS256"));
    }
    let kid = header.get("kid").and_then(Value::as_str).unwrap_or_default();
    let (n, e) = keys.keys.get(kid).ok_or_else(|| TokenError::UnknownKey(kid.to_string()))?;
    let signed = &token.trim()[..head.len() + 1 + body.len()];
    ring::signature::RsaPublicKeyComponents { n, e }
        .verify(&ring::signature::RSA_PKCS1_2048_8192_SHA256, signed.as_bytes(), &decode(signature)?)
        .map_err(|_| invalid("wrong signature"))?;
    let claims: Value = serde_json::from_slice(&decode(body)?).map_err(|_| invalid("not a JSON web token"))?;
    check_claims(config, &claims, now)?;
    identity(config, &claims)
}

/// When Access signed the user of a token in (`iat`, Unix seconds; 0 without one).
/// Read without checking: only for a token [`verify`] accepted.
pub fn issued_at(token: &str) -> u64 {
    let body = token.trim().split('.').nth(1).unwrap_or_default();
    let claims: Option<Value> = URL_SAFE_NO_PAD.decode(body).ok().and_then(|b| serde_json::from_slice(&b).ok());
    claims.and_then(|c| c.get("iat").and_then(Value::as_u64)).unwrap_or(0)
}

fn check_claims(config: &CloudflareAccess, claims: &Value, now: u64) -> Result<(), TokenError> {
    let text = |name: &str| claims.get(name).and_then(Value::as_str);
    if text("iss").map(|i| i.trim_end_matches('/').to_ascii_lowercase()) != Some(config.issuer()) {
        return Err(invalid("token of another team"));
    }
    let audience: Vec<&str> = match claims.get("aud") {
        Some(Value::String(a)) => vec![a.as_str()],
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    };
    if !audience.iter().any(|a| config.audience.iter().any(|c| !c.trim().is_empty() && c.trim() == *a)) {
        return Err(invalid("token of another application"));
    }
    if text("type").is_some_and(|t| t != "app") {
        return Err(invalid("not an application token"));
    }
    let time = |name: &str| claims.get(name).and_then(Value::as_u64);
    match time("exp") {
        Some(exp) if now <= exp + LEEWAY_SECS => {}
        Some(_) => return Err(invalid("token expired")),
        None => return Err(invalid("token without expiry")),
    }
    if time("nbf").is_some_and(|nbf| nbf > now + LEEWAY_SECS) {
        return Err(invalid("token not valid yet"));
    }
    Ok(())
}

/// The user of a token: its email, or for a service token its client id (`common_name`).
fn identity(config: &CloudflareAccess, claims: &Value) -> Result<Identity, TokenError> {
    let text = |name: &str| claims.get(name).and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty());
    let name = text("email").map(str::to_lowercase).or_else(|| text("common_name").map(String::from)).ok_or_else(|| invalid("token without email or service token"))?;
    let id = config.id.trim();
    let claim = config.groups_claim.trim();
    let groups = match claims.get("custom").and_then(|c| c.get(claim)).filter(|_| !claim.is_empty()) {
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).map(str::trim).filter(|g| !g.is_empty()).map(|g| format!("{id}:{g}")).collect(),
        Some(Value::String(g)) if !g.trim().is_empty() => vec![format!("{id}:{}", g.trim())],
        _ => Vec::new(),
    };
    Ok(Identity { name, provider: id.to_string(), groups })
}

/// Fetches a URL (blocking); the answer's text or why it failed.
pub type Fetch = Arc<dyn Fn(&str) -> Result<String, String> + Send + Sync>;

/// Checks tokens with the keys of the team, fetched at the start ([`Verifier::prefetch`])
/// and again when a token names an unknown key.
pub struct Verifier {
    config: CloudflareAccess,
    keys: Mutex<KeySet>,
    /// Held while the keys are fetched, so that other requests wait for them; when the
    /// last fetch ended and whether it succeeded.
    fetching: tokio::sync::Mutex<Option<(Instant, bool)>>,
    fetch: Fetch,
}

impl Verifier {
    pub fn new(config: CloudflareAccess) -> Verifier {
        Verifier::with_fetch(config, Arc::new(fetch_https))
    }

    pub fn with_fetch(config: CloudflareAccess, fetch: Fetch) -> Verifier {
        Verifier { config, keys: Mutex::default(), fetching: tokio::sync::Mutex::new(None), fetch }
    }

    pub fn config(&self) -> &CloudflareAccess {
        &self.config
    }

    /// Fetches the keys before the first token arrives; requests coming meanwhile wait.
    pub async fn prefetch(&self) {
        let mut last = self.fetching.lock().await;
        if last.is_none() {
            let ok = self.fetch_keys().await.is_ok();
            *last = Some((Instant::now(), ok));
        }
    }

    /// The identity of a token; fetches the keys (at most every 30 seconds, every 5
    /// after a failure) when it was signed with an unknown one.
    pub async fn identify(&self, token: &str) -> Result<Identity, TokenError> {
        let now = crate::unix_now();
        match self.verify(token, now) {
            Err(TokenError::UnknownKey(_)) => {}
            other => return other,
        }
        let mut last = self.fetching.lock().await;
        let known = self.verify(token, now);
        if !matches!(known, Err(TokenError::UnknownKey(_))) {
            return known;
        }
        match *last {
            Some((at, true)) if at.elapsed() < REFETCH_AFTER => return known,
            Some((at, false)) if at.elapsed() < RETRY_AFTER => return Err(invalid("keys of Cloudflare Access unavailable")),
            _ => {}
        }
        let fetched = self.fetch_keys().await;
        *last = Some((Instant::now(), fetched.is_ok()));
        fetched?;
        self.verify(token, now)
    }

    fn verify(&self, token: &str, now: u64) -> Result<Identity, TokenError> {
        verify(&self.config, &self.keys.lock().unwrap_or_else(|e| e.into_inner()), token, now)
    }

    async fn fetch_keys(&self) -> Result<(), TokenError> {
        let (fetch, url) = (self.fetch.clone(), self.config.certs_url());
        let answer = match tokio::time::timeout(FETCH_TIMEOUT, tokio::task::spawn_blocking(move || fetch(&url))).await {
            Ok(Ok(answer)) => answer,
            Ok(Err(e)) => Err(e.to_string()),
            Err(_) => Err(format!("no answer within {} seconds", FETCH_TIMEOUT.as_secs())),
        };
        let keys = answer.and_then(|json| KeySet::parse(&json)).map_err(|e| {
            log::warn!("cannot fetch the keys of Cloudflare Access: {e}");
            invalid(format!("keys of Cloudflare Access unavailable: {e}"))
        })?;
        *self.keys.lock().unwrap_or_else(|e| e.into_inner()) = keys;
        Ok(())
    }
}

fn fetch_https(url: &str) -> Result<String, String> {
    let resp = ehttp::fetch_blocking(&ehttp::Request::get(url))?;
    if !resp.ok {
        return Err(format!("{} {}", resp.status, resp.status_text));
    }
    resp.text().map(String::from).ok_or_else(|| "answer is not text".to_string())
}

/// The user of a checked token: the identity and when Access signed the user in.
pub type AccessUser = crate::external::ExternalUser;
pub use crate::external::{access_user, IDENTITY_HEADER};

impl crate::external::ExternalAuth for Verifier {
    fn authenticate<'a>(&'a self, request: Incoming<'a>) -> BoxFuture<'a, Outcome> {
        Box::pin(async move {
            let Some(token) = request.headers.get(ASSERTION_HEADER).and_then(|v| v.to_str().ok()) else {
                return Outcome::Absent;
            };
            if !request.method.is_safe() && cross_site(request.headers, request.trusted_proxy) {
                log::warn!("refused a cross-site {} request with a Cloudflare Access token", request.method);
                return Outcome::Refused { status: StatusCode::FORBIDDEN, message: "cross-site request refused".into() };
            }
            match Verifier::identify(self, token).await {
                Ok(identity) => Outcome::User(AccessUser { identity, signed_in: issued_at(token) }),
                Err(e) => {
                    log::warn!("refused a Cloudflare Access token: {e}");
                    Outcome::Refused { status: StatusCode::UNAUTHORIZED, message: "invalid Cloudflare Access token".into() }
                }
            }
        })
    }

    fn warm_up(&self) -> BoxFuture<'_, ()> {
        Box::pin(Verifier::prefetch(self))
    }
}

/// Middleware of a server behind Access: [`crate::external::check`] with the verifier as
/// the provider.
pub async fn check_token(State(verifier): State<Option<Arc<Verifier>>>, req: Request, next: Next) -> Response {
    crate::external::check(State(verifier.map(|v| v as Arc<dyn crate::external::ExternalAuth>)), req, next).await
}

/// A browser sent the request from a page of another origin: the cookie of Access
/// would make it act as the signed-in user. Clients other than browsers send neither
/// `Sec-Fetch-Site` nor `Origin`. Behind a trusted proxy that rewrites `Host` (e.g.
/// cloudflared's `httpHostHeader`), the `X-Forwarded-Host` it sets counts as well.
pub fn cross_site(headers: &HeaderMap, trusted_proxy: bool) -> bool {
    let text = |name| headers.get(name).and_then(|v: &HeaderValue| v.to_str().ok());
    if let Some(site) = text(SEC_FETCH_SITE) {
        return !matches!(site, "same-origin" | "none");
    }
    let Some(origin) = text(ORIGIN.as_str()) else { return false };
    let forwarded = text(FORWARDED_HOST).filter(|_| trusted_proxy).and_then(|v| v.split(',').next()).map(str::trim);
    let origin_host = origin.split_once("://").map(|(_, h)| h);
    !(origin_host.is_some() && [text(HOST.as_str()), forwarded].into_iter().flatten().any(|host| Some(host) == origin_host))
}

#[cfg(test)]
mod tests;
