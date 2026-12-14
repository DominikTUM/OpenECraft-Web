//! Tokens signed with RS256 and the public keys that check them, shared by the identity
//! providers (`cloudflare`, `oidc`): the keys by key id (JWK set), the signature check, and
//! a cache that fetches the keys at the start and again when a token names an unknown one.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Clock difference to the provider tolerated for `exp` and `nbf`.
pub const LEEWAY_SECS: u64 = 60;
/// Unknown key ids fetch the keys again at most this often (providers rotate them every
/// few weeks; forged tokens must not make the server fetch on every request).
const REFETCH_AFTER: Duration = Duration::from_secs(30);
/// A failed fetch is tried again after this time at the earliest.
const RETRY_AFTER: Duration = Duration::from_secs(5);
/// Longest wait for the keys.
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);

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

pub fn invalid(e: impl Into<String>) -> TokenError {
    TokenError::Invalid(e.into())
}

/// Public RSA keys of a provider by key id (`keys` of its JWK set).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KeySet {
    keys: HashMap<String, (Vec<u8>, Vec<u8>)>,
}

impl KeySet {
    /// The keys of Cloudflare Access.
    pub fn parse(json: &str) -> Result<KeySet, String> {
        KeySet::parse_of(json, "Cloudflare Access")
    }

    /// The keys of the provider `label` (named in the errors).
    pub fn parse_of(json: &str, label: &str) -> Result<KeySet, String> {
        let v: Value = serde_json::from_str(json).map_err(|e| format!("keys of {label}: {e}"))?;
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
            return Err(format!("keys of {label}: no RSA key"));
        }
        Ok(KeySet { keys })
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }
}

/// Checks the signature of a token and gives its claims (not yet checked: issuer,
/// audience and times are for the provider).
pub fn verify_signature(keys: &KeySet, token: &str) -> Result<Value, TokenError> {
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
    serde_json::from_slice(&decode(body)?).map_err(|_| invalid("not a JSON web token"))
}

/// Fetches a URL (blocking); the answer's text or why it failed.
pub type Fetch = Arc<dyn Fn(&str) -> Result<String, String> + Send + Sync>;

pub(crate) fn fetch_https(url: &str) -> Result<String, String> {
    let resp = ehttp::fetch_blocking(&ehttp::Request::get(url))?;
    if !resp.ok {
        return Err(format!("{} {}", resp.status, resp.status_text));
    }
    resp.text().map(String::from).ok_or_else(|| "answer is not text".to_string())
}

/// The keys of a provider, fetched at the start ([`KeyCache::prefetch`]) and again when a
/// token names an unknown key.
pub struct KeyCache {
    url: String,
    label: String,
    keys: Mutex<KeySet>,
    /// Held while the keys are fetched, so that other requests wait for them; when the
    /// last fetch ended and whether it succeeded.
    fetching: tokio::sync::Mutex<Option<(Instant, bool)>>,
    fetch: Fetch,
}

impl KeyCache {
    /// `url` answers with the JWK set of the provider `label`.
    pub fn new(url: String, label: &str, fetch: Fetch) -> KeyCache {
        KeyCache { url, label: label.to_string(), keys: Mutex::default(), fetching: tokio::sync::Mutex::new(None), fetch }
    }

    /// Fetches the keys before the first token arrives; requests coming meanwhile wait.
    pub async fn prefetch(&self) {
        let mut last = self.fetching.lock().await;
        if last.is_none() {
            let ok = self.fetch_keys().await.is_ok();
            *last = Some((Instant::now(), ok));
        }
    }

    /// The claims of a token with a good signature; fetches the keys (at most every 30
    /// seconds, every 5 after a failure) when it was signed with an unknown one.
    pub async fn claims(&self, token: &str) -> Result<Value, TokenError> {
        match self.verify(token) {
            Err(TokenError::UnknownKey(_)) => {}
            other => return other,
        }
        let mut last = self.fetching.lock().await;
        let known = self.verify(token);
        if !matches!(known, Err(TokenError::UnknownKey(_))) {
            return known;
        }
        match *last {
            Some((at, true)) if at.elapsed() < REFETCH_AFTER => return known,
            Some((at, false)) if at.elapsed() < RETRY_AFTER => return Err(invalid(format!("keys of {} unavailable", self.label))),
            _ => {}
        }
        let fetched = self.fetch_keys().await;
        *last = Some((Instant::now(), fetched.is_ok()));
        fetched?;
        self.verify(token)
    }

    fn verify(&self, token: &str) -> Result<Value, TokenError> {
        verify_signature(&self.keys.lock().unwrap_or_else(|e| e.into_inner()), token)
    }

    async fn fetch_keys(&self) -> Result<(), TokenError> {
        let (fetch, url) = (self.fetch.clone(), self.url.clone());
        let answer = match tokio::time::timeout(FETCH_TIMEOUT, tokio::task::spawn_blocking(move || fetch(&url))).await {
            Ok(Ok(answer)) => answer,
            Ok(Err(e)) => Err(e.to_string()),
            Err(_) => Err(format!("no answer within {} seconds", FETCH_TIMEOUT.as_secs())),
        };
        let keys = answer.and_then(|json| KeySet::parse_of(&json, &self.label)).map_err(|e| {
            log::warn!("cannot fetch the keys of {}: {e}", self.label);
            invalid(format!("keys of {} unavailable: {e}", self.label))
        })?;
        *self.keys.lock().unwrap_or_else(|e| e.into_inner()) = keys;
        Ok(())
    }
}
