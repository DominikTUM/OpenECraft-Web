use super::*;
use crate::cloudflare::{CloudflareAccess, Verifier, ASSERTION_HEADER};
use axum::body::Body;
use axum::routing::{get, post};
use axum::Router;
use tower::ServiceExt;
use std::net::SocketAddr;

/// A provider with a fixed answer.
struct Fake(fn() -> Outcome);

impl ExternalAuth for Fake {
    fn authenticate<'a>(&'a self, _: Incoming<'a>) -> BoxFuture<'a, Outcome> {
        Box::pin(async move { (self.0)() })
    }
}

async fn who(headers: HeaderMap) -> String {
    access_user(&headers).map(|u| format!("{}:{}", u.identity.name, u.signed_in)).unwrap_or_else(|| "nobody".into())
}

fn app(provider: Option<Arc<dyn ExternalAuth>>) -> Router {
    Router::new().route("/", get(who).post(who)).layer(axum::middleware::from_fn_with_state(provider, check))
}

async fn send(app: Router, request: axum::http::request::Builder) -> (StatusCode, String) {
    let response = app.oneshot(request.body(Body::empty()).unwrap()).await.unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 1024).await.unwrap();
    (status, String::from_utf8_lossy(&body).into_owned())
}

fn anna() -> Outcome {
    Outcome::User(ExternalUser { identity: Identity { name: "anna".into(), provider: "test".into(), groups: vec![] }, signed_in: 7 })
}

#[tokio::test]
async fn the_user_of_the_provider_is_passed_on() {
    let provider: Arc<dyn ExternalAuth> = Arc::new(Fake(anna));
    let (status, body) = send(app(Some(provider)), axum::http::Request::get("/")).await;
    assert_eq!((status, body.as_str()), (StatusCode::OK, "anna:7"));
}

#[tokio::test]
async fn a_user_set_by_the_client_is_removed() {
    let forged = r#"{"name":"root","provider":"test","groups":[],"signed_in":1}"#;
    let request = || axum::http::Request::get("/").header(IDENTITY_HEADER, forged);
    let (_, without) = send(app(None), request()).await;
    assert_eq!(without, "nobody", "no provider");
    let absent: Arc<dyn ExternalAuth> = Arc::new(Fake(|| Outcome::Absent));
    let (_, with) = send(app(Some(absent)), request()).await;
    assert_eq!(with, "nobody", "a provider without a token for the request");
}

#[tokio::test]
async fn a_refused_request_does_not_reach_the_server() {
    let provider: Arc<dyn ExternalAuth> = Arc::new(Fake(|| Outcome::Refused { status: StatusCode::UNAUTHORIZED, message: "no".into() }));
    let (status, body) = send(app(Some(provider)), axum::http::Request::get("/")).await;
    assert_eq!((status, body.as_str()), (StatusCode::UNAUTHORIZED, "no"));
}

fn cloudflare() -> Arc<dyn ExternalAuth> {
    let config = CloudflareAccess { team_domain: "team.cloudflareaccess.com".into(), audience: vec!["aud".into()], ..Default::default() };
    Arc::new(Verifier::with_fetch(config, Arc::new(|_: &str| Err("offline".to_string()))))
}

#[tokio::test]
async fn cloudflare_access_is_a_provider() {
    let (status, body) = send(app(Some(cloudflare())), axum::http::Request::get("/")).await;
    assert_eq!((status, body.as_str()), (StatusCode::OK, "nobody"), "without a token of Access the request goes on");
    let (status, _) = send(app(Some(cloudflare())), axum::http::Request::get("/").header(ASSERTION_HEADER, "x.y.z")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "a token that cannot be checked");
    let cross_site = axum::http::Request::post("/").header(ASSERTION_HEADER, "x.y.z").header("sec-fetch-site", "cross-site");
    let (status, _) = send(app(Some(cloudflare())), cross_site).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "a browser page of another origin");
}

#[tokio::test]
async fn the_old_middleware_still_works_with_a_verifier() {
    let verifier = Some(Arc::new(Verifier::with_fetch(CloudflareAccess::default(), Arc::new(|_: &str| Err("offline".to_string())))));
    let app = Router::new().route("/", post(who)).layer(axum::middleware::from_fn_with_state(verifier, crate::cloudflare::check_token));
    let (status, body) = send(app, axum::http::Request::post("/")).await;
    assert_eq!((status, body.as_str()), (StatusCode::OK, "nobody"));
}

#[test]
fn only_a_trusted_proxy_names_the_host() {
    let request = |peer: [u8; 4], trusted: &[[u8; 4]]| {
        let mut req = Request::new(axum::body::Body::empty());
        req.extensions_mut().insert(ConnectInfo(SocketAddr::from((peer, 4000))));
        req.extensions_mut().insert(TrustedProxies(trusted.iter().map(|ip| std::net::IpAddr::from(*ip)).collect()));
        req
    };
    assert!(from_trusted_proxy(&request([127, 0, 0, 1], &[[127, 0, 0, 1]])));
    assert!(!from_trusted_proxy(&request([10, 0, 0, 5], &[[127, 0, 0, 1]])));
    assert!(!from_trusted_proxy(&Request::new(axum::body::Body::empty())), "without the address of the client");
}
