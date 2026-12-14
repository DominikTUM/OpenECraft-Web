//! Sign-in through an OpenID Connect provider (Zitadel, Keycloak, Entra ID, …): clients send
//! the access or ID token of their sign-in as `Authorization: Bearer <jwt>`. The token is
//! checked here (RS256 with the keys of the provider, issuer, audience, time) and gives the
//! identity: the user name from a claim (the email by default) and the groups or roles of a
//! claim qualified as `id:group`, like the groups of directories and Cloudflare Access.
//! Bearer tokens that are no JSON web tokens (the server token, session tokens) are left
//! to the servers.

use crate::external::{BoxFuture, ExternalAuth, ExternalUser, Incoming, Outcome};
use crate::jwks::{fetch_https, invalid, Fetch, KeyCache, TokenError, LEEWAY_SECS};
use axum::http::header::AUTHORIZATION;
use axum::http::{HeaderMap, StatusCode};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use openecraft_parts::access::{Identity, Provider};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;

/// Kind of the provider in [`Provider::kind`].
pub const KIND: &str = "oidc";

/// The OpenID Connect provider of a server (`oidc` in `access.json`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OidcConfig {
    /// Short name: the provider of the accounts and the qualifier of their groups.
    pub id: String,
    pub title: String,
    /// `iss` of the tokens, `https://auth.example.com`; its
    /// `/.well-known/openid-configuration` names the keys.
    pub issuer: String,
    /// Accepted `aud` values (the client ids or the project the server belongs to).
    pub audience: Vec<String>,
    /// Where the keys are (JWK set); empty: the `jwks_uri` of the issuer's discovery document.
    pub jwks_url: String,
    /// Claim with the user name; `email` by default (refused when the provider says the
    /// address is not verified), the `sub` of the token when the token lacks it.
    pub name_claim: String,
    /// Claim with the groups or roles: a list, a text or an object whose keys are the roles
    /// (Zitadel: `urn:zitadel:iam:org:project:roles`); empty: no groups.
    pub groups_claim: String,
}

impl Default for OidcConfig {
    fn default() -> Self {
        OidcConfig { id: "oidc".into(), title: String::new(), issuer: String::new(), audience: Vec::new(), jwks_url: String::new(), name_claim: "email".into(), groups_claim: String::new() }
    }
}

impl OidcConfig {
    pub fn check(&self) -> Result<(), String> {
        if self.id.trim().is_empty() || self.id.contains(':') {
            return Err("oidc: id must not be empty or contain ':'".into());
        }
        let issuer = self.issuer();
        if !secure(&issuer, &issuer) || issuer.contains([' ', '?', '#']) {
            return Err("oidc: issuer must be an https address such as https://auth.example.com".into());
        }
        if self.audience.iter().all(|a| a.trim().is_empty()) {
            return Err("oidc: audience needs the client id or project of the server".into());
        }
        let jwks = self.jwks_url.trim();
        if !jwks.is_empty() && !secure(jwks, &issuer) {
            return Err("oidc: jwks_url must be an https address".into());
        }
        Ok(())
    }

    /// `iss` of the tokens, without a trailing slash.
    pub fn issuer(&self) -> String {
        self.issuer.trim().trim_end_matches('/').to_string()
    }

    pub fn provider(&self) -> Provider {
        let title = if self.title.trim().is_empty() { "OpenID Connect".to_string() } else { self.title.clone() };
        Provider { id: self.id.trim().to_string(), title, kind: KIND.into() }
    }
}

/// An https address, or an http one of this machine when the issuer is one as well (to try
/// a provider locally).
fn secure(url: &str, issuer: &str) -> bool {
    let local = |u: &str| ["http://localhost", "http://127.0.0.1", "http://[::1]"].iter().any(|p| u.strip_prefix(p).is_some_and(|rest| rest.is_empty() || rest.starts_with([':', '/'])));
    url.strip_prefix("https://").is_some_and(|h| !h.is_empty()) || (local(url) && local(issuer))
}

/// An OpenID Connect provider checking the bearer tokens of requests.
pub struct OidcAuth {
    config: OidcConfig,
    keys: KeyCache,
}

impl OidcAuth {
    pub fn new(config: OidcConfig) -> OidcAuth {
        OidcAuth::with_fetch(config, Arc::new(fetch_https))
    }

    pub fn with_fetch(config: OidcConfig, fetch: Fetch) -> OidcAuth {
        let own = config.jwks_url.trim();
        let keys = if own.is_empty() {
            KeyCache::new(format!("{}/.well-known/openid-configuration", config.issuer()), "the OpenID Connect provider", discovering(fetch, config.issuer()))
        } else {
            KeyCache::new(own.to_string(), "the OpenID Connect provider", fetch)
        };
        OidcAuth { config, keys }
    }

    pub fn config(&self) -> &OidcConfig {
        &self.config
    }

    /// The identity of a token; fetches the keys when it was signed with an unknown one.
    pub async fn identify(&self, token: &str) -> Result<ExternalUser, TokenError> {
        let claims = self.keys.claims(token).await?;
        check_claims(&self.config, &claims, crate::unix_now())?;
        identity(&self.config, &claims)
    }
}

/// Answers a discovery document with the keys it points to.
fn discovering(fetch: Fetch, issuer: String) -> Fetch {
    Arc::new(move |url: &str| {
        let document = fetch(url)?;
        let uri = serde_json::from_str::<Value>(&document).ok().and_then(|v| v.get("jwks_uri").and_then(Value::as_str).map(String::from));
        match uri {
            Some(uri) if secure(&uri, &issuer) => fetch(&uri),
            Some(uri) => Err(format!("the keys are at {uri}, which is no https address")),
            None => Ok(document),
        }
    })
}

impl ExternalAuth for OidcAuth {
    fn authenticate<'a>(&'a self, request: Incoming<'a>) -> BoxFuture<'a, Outcome> {
        Box::pin(async move {
            let Some(token) = bearer_jwt(request.headers) else { return Outcome::Absent };
            match self.identify(token).await {
                Ok(user) => Outcome::User(user),
                Err(e) => {
                    log::warn!("refused an OpenID Connect token: {e}");
                    Outcome::Refused { status: StatusCode::UNAUTHORIZED, message: "invalid OpenID Connect token".into() }
                }
            }
        })
    }

    fn warm_up(&self) -> BoxFuture<'_, ()> {
        Box::pin(self.keys.prefetch())
    }
}

/// The bearer token of a request if it is a JSON web token.
fn bearer_jwt(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(AUTHORIZATION)?.to_str().ok()?.trim();
    let (scheme, token) = value.split_once(' ')?;
    let token = token.trim();
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let mut parts = token.split('.');
    let head = parts.next()?;
    let header: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(head).ok()?).ok()?;
    (parts.count() == 2 && header.get("alg").is_some()).then_some(token)
}

fn check_claims(config: &OidcConfig, claims: &Value, now: u64) -> Result<(), TokenError> {
    let text = |name: &str| claims.get(name).and_then(Value::as_str);
    if text("iss").map(|i| i.trim_end_matches('/')) != Some(config.issuer().as_str()) {
        return Err(invalid("token of another provider"));
    }
    let audience: Vec<&str> = match claims.get("aud") {
        Some(Value::String(a)) => vec![a.as_str()],
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    };
    if !audience.iter().any(|a| config.audience.iter().any(|c| !c.trim().is_empty() && c.trim() == *a)) {
        return Err(invalid("token of another application"));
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

fn identity(config: &OidcConfig, claims: &Value) -> Result<ExternalUser, TokenError> {
    let text = |name: &str| claims.get(name).and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty());
    let claim = if config.name_claim.trim().is_empty() { "email" } else { config.name_claim.trim() };
    let name = match text(claim) {
        Some(_) if claim == "email" && claims.get("email_verified").and_then(Value::as_bool) == Some(false) => return Err(invalid("email address not verified")),
        Some(email) if claim == "email" => email.to_lowercase(),
        Some(name) => name.to_string(),
        None => text("sub").ok_or_else(|| invalid("token without user"))?.to_string(),
    };
    let id = config.id.trim();
    let qualified = |g: &str| format!("{id}:{}", g.trim());
    let groups_claim = config.groups_claim.trim();
    let groups = match claims.get(groups_claim).filter(|_| !groups_claim.is_empty()) {
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).filter(|g| !g.trim().is_empty()).map(qualified).collect(),
        Some(Value::String(g)) if !g.trim().is_empty() => vec![qualified(g)],
        Some(Value::Object(roles)) => roles.keys().filter(|g| !g.trim().is_empty()).map(|g| qualified(g)).collect(),
        _ => Vec::new(),
    };
    let signed_in = claims.get("iat").and_then(Value::as_u64).unwrap_or(0);
    Ok(ExternalUser { identity: Identity { name, provider: id.to_string(), groups }, signed_in })
}

#[cfg(test)]
mod tests;
