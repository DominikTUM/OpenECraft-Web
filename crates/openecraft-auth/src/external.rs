//! Sign-in through an identity provider outside the server (Cloudflare Access today, OpenID
//! Connect next): a provider checks the token a request carries and gives the identity
//! behind it, [`check`] refuses a bad token and marks the other requests with the user in
//! [`IDENTITY_HEADER`], and the server turns that user into an account (`access_user`).
//! Passwords, directories and the server token stay with the servers.

use crate::headers::TrustedProxies;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use openecraft_parts::access::Identity;
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The user of a checked token: the identity and when the provider signed the user in
/// (Unix seconds).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ExternalUser {
    #[serde(flatten)]
    pub identity: Identity,
    #[serde(default)]
    pub signed_in: u64,
}

/// What the provider makes of a request.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    /// No token of this provider: the request is left to the other ways to sign in.
    Absent,
    /// A token that is not valid, or a request that must not carry it.
    Refused { status: StatusCode, message: String },
    User(ExternalUser),
}

/// The parts of a request a provider looks at.
pub struct Incoming<'a> {
    pub method: &'a Method,
    pub headers: &'a HeaderMap,
    /// The request came from a [`TrustedProxies`] address (e.g. cloudflared).
    pub trusted_proxy: bool,
}

/// An identity provider outside the server.
pub trait ExternalAuth: Send + Sync {
    /// Checks the token of a request.
    fn authenticate<'a>(&'a self, request: Incoming<'a>) -> BoxFuture<'a, Outcome>;

    /// Loads what checks need (keys) before the first request; requests coming meanwhile wait.
    fn warm_up(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

/// The user of a checked token (JSON), set only by [`check`].
pub const IDENTITY_HEADER: &str = "x-openecraft-access-identity";

/// Middleware of a server: refuses requests with a token the provider does not accept and
/// marks the others with the user of their token in [`IDENTITY_HEADER`], which clients
/// cannot set. Without a provider the token is ignored (the server is not behind it).
pub async fn check(State(provider): State<Option<Arc<dyn ExternalAuth>>>, mut req: Request, next: Next) -> Response {
    req.headers_mut().remove(IDENTITY_HEADER);
    let Some(provider) = provider else {
        return next.run(req).await;
    };
    let trusted_proxy = from_trusted_proxy(&req);
    let outcome = provider.authenticate(Incoming { method: req.method(), headers: req.headers(), trusted_proxy }).await;
    match outcome {
        Outcome::Absent => {}
        Outcome::Refused { status, message } => return (status, message).into_response(),
        Outcome::User(user) => match HeaderValue::from_bytes(&serde_json::to_vec(&user).unwrap_or_default()) {
            Ok(value) => {
                req.headers_mut().insert(IDENTITY_HEADER, value);
            }
            Err(_) => return (StatusCode::UNAUTHORIZED, "invalid token").into_response(),
        },
    }
    next.run(req).await
}

fn from_trusted_proxy(req: &Request) -> bool {
    let peer = req.extensions().get::<ConnectInfo<SocketAddr>>().map(|c| c.0.ip());
    peer.is_some_and(|p| req.extensions().get::<TrustedProxies>().is_some_and(|t| t.0.contains(&p)))
}

/// The user [`check`] found in the request.
pub fn access_user(headers: &HeaderMap) -> Option<ExternalUser> {
    headers.get(IDENTITY_HEADER).and_then(|v| serde_json::from_slice(v.as_bytes()).ok())
}

#[cfg(test)]
mod tests;
