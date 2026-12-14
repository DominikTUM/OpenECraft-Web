use super::*;
use crate::routes::{router, AppState};
use crate::sessions::Sessions;
use crate::store::Store;
use crate::users::Users;
use crate::views::Views;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use http_body_util::BodyExt;
use openecraft_auth::cloudflare::{CloudflareAccess, Fetch, Verifier, ASSERTION_HEADER, IDENTITY_HEADER};
use openecraft_auth::{AccessFile, Throttle};
use openecraft_core::collab::{Grant, ProjectRight, ServerInfo, Subject};
use ring::rand::SystemRandom;
use ring::signature::{RsaKeyPair, RSA_PKCS1_SHA256};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

const KEY: &[u8] = include_bytes!("../../../crates/openecraft-auth/src/cloudflare/test-key.der");
const AUD: &str = "aud-projects";

fn verifier() -> Verifier {
    let public = ring::rsa::PublicKeyComponents::<Vec<u8>>::from(RsaKeyPair::from_der(KEY).unwrap().public());
    let certs = json!({ "keys": [{ "kid": "k1", "kty": "RSA", "n": URL_SAFE_NO_PAD.encode(&public.n), "e": URL_SAFE_NO_PAD.encode(&public.e) }] }).to_string();
    let fetch: Fetch = Arc::new(move |_: &str| Ok(certs.clone()));
    let config = CloudflareAccess { team_domain: "team.cloudflareaccess.com".into(), audience: vec![AUD.into()], groups_claim: "groups".into(), ..Default::default() };
    Verifier::with_fetch(config, fetch)
}

fn token(email: &str, groups: &[&str]) -> String {
    let now = openecraft_auth::unix_now();
    let claims = json!({ "aud": [AUD], "email": email, "exp": now + 600, "iat": now, "iss": "https://team.cloudflareaccess.com", "type": "app", "custom": { "groups": groups } });
    let b64 = |v: &Value| URL_SAFE_NO_PAD.encode(v.to_string());
    let input = format!("{}.{}", b64(&json!({ "alg": "RS256", "kid": "k1" })), b64(&claims));
    let key = RsaKeyPair::from_der(KEY).unwrap();
    let mut signature = vec![0; key.public().modulus_len()];
    key.sign(&RSA_PKCS1_SHA256, &SystemRandom::new(), input.as_bytes(), &mut signature).unwrap();
    format!("{input}.{}", URL_SAFE_NO_PAD.encode(signature))
}

fn state() -> AppState {
    let mut access = AccessFile::in_memory(Default::default());
    access.config.policy.grants.push(Grant::new(Subject::Group("cf:Engineering".into()), "viewer", ""));
    let server = crate::routes::Server { store: Box::new(Store::in_memory()), sessions: Sessions::default(), views: Views::default() };
    let auth = crate::routes::Auth { users: Users::default(), access, throttle: Throttle::default() };
    AppState { server: Arc::new(Mutex::new(server)), auth: Arc::new(Mutex::new(auth)), token: None, web: false, legal: Arc::default(), external: Some(Arc::new(verifier())), trusted_proxies: Default::default() }
}

async fn call(app: &Router, uri: &str, headers: &[(&str, &str)]) -> (StatusCode, String) {
    send(app, "GET", uri, headers).await
}

async fn send(app: &Router, method: &str, uri: &str, headers: &[(&str, &str)]) -> (StatusCode, String) {
    let mut req = Request::builder().method(method).uri(uri);
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let resp = app.clone().oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
    let status = resp.status();
    (status, String::from_utf8_lossy(&resp.into_body().collect().await.unwrap().to_bytes()).to_string())
}

#[tokio::test]
async fn the_user_of_an_access_token_gets_an_account_with_the_groups_and_their_grants() {
    let state = state();
    let app = router(state.clone());
    let t = token("Anna@Example.com", &["Engineering"]);
    let (status, body) = call(&app, "/api/v1/info", &[(ASSERTION_HEADER, &t)]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let info: ServerInfo = serde_json::from_str(&body).unwrap();
    let user: ProjectUser = info.user.unwrap();
    assert_eq!((user.name.as_str(), user.provider.as_str(), user.role), ("anna@example.com", "cf", None));
    assert_eq!(user.groups, ["cf:Engineering"]);
    assert!(info.access.allows("Plant 1", ProjectRight::View), "the grant to the group applies");
    let other = token("bert@example.com", &["Sales"]);
    let (_, body) = call(&app, "/api/v1/info", &[(ASSERTION_HEADER, &other)]).await;
    assert!(!serde_json::from_str::<ServerInfo>(&body).unwrap().access.allows("Plant 1", ProjectRight::View), "no grant, no projects");
    assert_eq!(state.auth.lock().unwrap().users.accounts.len(), 2);
}

#[tokio::test]
async fn a_server_behind_access_is_not_open_and_the_identity_cannot_be_forged() {
    let app = router(state());
    let (status, _) = call(&app, "/api/v1/projects", &[]).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "Access alone makes the server private");
    let (status, _) = call(&app, "/api/v1/projects", &[(ASSERTION_HEADER, "not-a-token")]).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let forged = json!({ "name": "root", "provider": "cf", "groups": ["cf:Engineering"] }).to_string();
    let (status, _) = call(&app, "/api/v1/projects", &[(IDENTITY_HEADER, &forged)]).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "only the middleware sets the identity");
}

#[tokio::test]
async fn an_access_user_cannot_take_the_name_of_a_local_account() {
    let state = state();
    state.auth.lock().unwrap().users.set_admin("anna@example.com", "local-password").unwrap();
    let app = router(state);
    let (status, _) = call(&app, "/api/v1/projects", &[(ASSERTION_HEADER, &token("anna@example.com", &[]))]).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn pages_of_other_sites_cannot_lock_pages_as_the_access_user() {
    let app = router(state());
    let t = token("anna@example.com", &["Engineering"]);
    let (status, body) = send(&app, "POST", "/api/v1/projects/demo/lock", &[(ASSERTION_HEADER, &t), ("sec-fetch-site", "cross-site")]).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(body.contains("cross-site request refused"), "{body}");
    let (_, body) = send(&app, "POST", "/api/v1/projects/demo/lock", &[(ASSERTION_HEADER, &t), ("sec-fetch-site", "same-origin")]).await;
    assert!(!body.contains("cross-site"), "the server's own pages: {body}");
}
