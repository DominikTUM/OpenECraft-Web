use super::*;
use ring::rand::SystemRandom;
use ring::signature::{RsaKeyPair, RSA_PKCS1_SHA256};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};

const KEY: &[u8] = include_bytes!("../cloudflare/test-key.der");
const ISSUER: &str = "https://auth.example.com";
const NOW: u64 = 1_800_000_000;

fn config() -> OidcConfig {
    OidcConfig { issuer: ISSUER.into(), audience: vec!["project-1".into()], groups_claim: "urn:zitadel:iam:org:project:roles".into(), ..Default::default() }
}

fn pair() -> RsaKeyPair {
    RsaKeyPair::from_der(KEY).unwrap()
}

/// The JWK set with the test key under `kid`.
fn jwks(kid: &str) -> String {
    let public = ring::rsa::PublicKeyComponents::<Vec<u8>>::from(pair().public());
    let b64 = |b: &[u8]| URL_SAFE_NO_PAD.encode(b);
    json!({ "keys": [{ "kid": kid, "kty": "RSA", "alg": "RS256", "n": b64(&public.n), "e": b64(&public.e) }] }).to_string()
}

fn token(claims: Value) -> String {
    let b64 = |v: &Value| URL_SAFE_NO_PAD.encode(v.to_string());
    let input = format!("{}.{}", b64(&json!({ "alg": "RS256", "kid": "k1", "typ": "JWT" })), b64(&claims));
    let key = pair();
    let mut sig = vec![0; key.public().modulus_len()];
    key.sign(&RSA_PKCS1_SHA256, &SystemRandom::new(), input.as_bytes(), &mut sig).unwrap();
    format!("{input}.{}", URL_SAFE_NO_PAD.encode(sig))
}

fn claims() -> Value {
    json!({ "iss": ISSUER, "aud": ["other", "project-1"], "sub": "u-1", "email": "Anna@Example.com", "email_verified": true,
            "exp": NOW + 600, "iat": NOW, "nbf": NOW,
            "urn:zitadel:iam:org:project:roles": { "editor": { "org-1": "example.com" }, "viewer": { "org-1": "example.com" } } })
}

fn live(mut c: Value) -> Value {
    c["exp"] = json!(crate::unix_now() + 600);
    c["iat"] = json!(crate::unix_now());
    c["nbf"] = json!(crate::unix_now());
    c
}

/// Answers the discovery document and the keys, counting the requests.
fn provider(calls: Arc<AtomicUsize>) -> OidcAuth {
    let fetch: Fetch = Arc::new(move |url: &str| {
        calls.fetch_add(1, Ordering::SeqCst);
        match url {
            "https://auth.example.com/.well-known/openid-configuration" => Ok(json!({ "issuer": ISSUER, "jwks_uri": "https://auth.example.com/keys" }).to_string()),
            "https://auth.example.com/keys" => Ok(jwks("k1")),
            other => Err(format!("unexpected {other}")),
        }
    });
    OidcAuth::with_fetch(config(), fetch)
}

fn request(authorization: Option<&str>) -> HeaderMap {
    let mut headers = HeaderMap::new();
    if let Some(a) = authorization {
        headers.insert(AUTHORIZATION, a.parse().unwrap());
    }
    headers
}

async fn authenticate(auth: &OidcAuth, headers: &HeaderMap) -> Outcome {
    auth.authenticate(Incoming { method: &axum::http::Method::GET, headers, trusted_proxy: false }).await
}

#[test]
fn settings_are_checked() {
    assert!(config().check().is_ok());
    assert!(OidcConfig { id: "a:b".into(), ..config() }.check().is_err());
    assert!(OidcConfig { issuer: "http://auth.example.com".into(), ..config() }.check().is_err(), "no plain http");
    assert!(OidcConfig { issuer: "http://localhost:8080".into(), ..config() }.check().is_ok(), "a provider on this machine");
    assert!(OidcConfig { issuer: "http://localhost.evil.example".into(), ..config() }.check().is_err());
    assert!(OidcConfig { audience: vec![" ".into()], ..config() }.check().is_err());
    assert!(OidcConfig { jwks_url: "http://keys.example.com".into(), ..config() }.check().is_err());
    assert_eq!(config().provider().kind, KIND);
}

#[test]
fn the_identity_comes_from_the_claims() {
    let user = identity(&config(), &claims()).unwrap();
    assert_eq!((user.identity.name.as_str(), user.identity.provider.as_str(), user.signed_in), ("anna@example.com", "oidc", NOW));
    assert_eq!(user.identity.groups, ["oidc:editor", "oidc:viewer"], "the keys of the roles object");
    let list = OidcConfig { groups_claim: "groups".into(), ..config() };
    let mut c = claims();
    c["groups"] = json!(["Engineering", " ", " Quality "]);
    assert_eq!(identity(&list, &c).unwrap().identity.groups, ["oidc:Engineering", "oidc:Quality"]);
    c["groups"] = json!("Wiring");
    assert_eq!(identity(&list, &c).unwrap().identity.groups, ["oidc:Wiring"]);
    assert!(identity(&OidcConfig { groups_claim: String::new(), ..config() }, &claims()).unwrap().identity.groups.is_empty());
}

#[test]
fn the_user_name_claim_can_be_chosen_and_falls_back_to_the_subject() {
    let by_name = OidcConfig { name_claim: "preferred_username".into(), ..config() };
    let mut c = claims();
    c["preferred_username"] = json!("Anna.K");
    assert_eq!(identity(&by_name, &c).unwrap().identity.name, "Anna.K", "kept as it is");
    c["email"] = Value::Null;
    assert_eq!(identity(&config(), &c).unwrap().identity.name, "u-1");
    c["sub"] = Value::Null;
    assert_eq!(identity(&config(), &c), Err(invalid("token without user")));
}

#[test]
fn an_unverified_email_is_no_identity() {
    let mut c = claims();
    c["email_verified"] = json!(false);
    assert_eq!(identity(&config(), &c), Err(invalid("email address not verified")));
    c["email_verified"] = Value::Null;
    assert!(identity(&config(), &c).is_ok(), "a provider that does not say");
}

#[test]
fn issuer_audience_and_times_are_checked() {
    let refused = |change: &dyn Fn(&mut Value), now: u64| {
        let mut c = claims();
        change(&mut c);
        check_claims(&config(), &c, now).unwrap_err()
    };
    assert!(check_claims(&config(), &claims(), NOW).is_ok());
    assert!(check_claims(&config(), &claims(), NOW + 600 + LEEWAY_SECS).is_ok(), "clock differences are tolerated");
    assert_eq!(refused(&|_| {}, NOW + 600 + LEEWAY_SECS + 1), invalid("token expired"));
    assert_eq!(refused(&|c| c["nbf"] = json!(NOW + 3600), NOW), invalid("token not valid yet"));
    assert_eq!(refused(&|c| c["exp"] = Value::Null, NOW), invalid("token without expiry"));
    assert_eq!(refused(&|c| c["aud"] = json!("other"), NOW), invalid("token of another application"));
    assert_eq!(refused(&|c| c.as_object_mut().unwrap().remove("aud").map(drop).unwrap_or(()), NOW), invalid("token of another application"));
    assert_eq!(refused(&|c| c["iss"] = json!("https://evil.example.com"), NOW), invalid("token of another provider"));
    let mut slash = claims();
    slash["iss"] = json!("https://auth.example.com/");
    assert!(check_claims(&config(), &slash, NOW).is_ok(), "a trailing slash does not matter");
    let mut upper = claims();
    upper["iss"] = json!("https://AUTH.example.com");
    assert!(check_claims(&config(), &upper, NOW).is_err(), "the issuer is compared exactly");
}

#[tokio::test]
async fn a_token_is_checked_with_the_keys_of_the_discovery_document() {
    let calls = Arc::new(AtomicUsize::new(0));
    let auth = provider(calls.clone());
    let user = auth.identify(&token(live(claims()))).await.unwrap();
    assert_eq!(user.identity.name, "anna@example.com");
    assert_eq!(calls.load(Ordering::SeqCst), 2, "the document and the keys");
    auth.identify(&token(live(claims()))).await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2, "the keys are kept");
}

#[tokio::test]
async fn the_keys_can_be_given_without_discovery() {
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = seen.clone();
    let fetch: Fetch = Arc::new(move |url: &str| {
        log.lock().unwrap().push(url.to_string());
        Ok(jwks("k1"))
    });
    let auth = OidcAuth::with_fetch(OidcConfig { jwks_url: "https://keys.example.com/jwks".into(), ..config() }, fetch);
    auth.identify(&token(live(claims()))).await.unwrap();
    assert_eq!(*seen.lock().unwrap(), ["https://keys.example.com/jwks"]);
}

#[tokio::test]
async fn keys_at_a_plain_http_address_are_not_fetched() {
    let fetch: Fetch = Arc::new(|url: &str| {
        assert!(url.ends_with("openid-configuration"), "only the document is fetched, not {url}");
        Ok(json!({ "jwks_uri": "http://evil.example.com/keys" }).to_string())
    });
    let auth = OidcAuth::with_fetch(config(), fetch);
    assert!(matches!(auth.identify(&token(live(claims()))).await, Err(TokenError::Invalid(e)) if e.contains("no https address")));
}

#[tokio::test]
async fn a_token_with_a_wrong_signature_or_claims_is_refused() {
    let auth = provider(Arc::default());
    let good = token(live(claims()));
    let (head, rest) = good.split_once('.').unwrap();
    let (_, sig) = rest.split_once('.').unwrap();
    let mut other = live(claims());
    other["email"] = json!("root@example.com");
    let forged = format!("{head}.{}.{sig}", URL_SAFE_NO_PAD.encode(other.to_string()));
    assert_eq!(auth.identify(&forged).await, Err(invalid("wrong signature")));
    let mut expired = claims();
    expired["exp"] = json!(1_000);
    expired["nbf"] = json!(500);
    assert_eq!(auth.identify(&token(expired)).await, Err(invalid("token expired")));
}

#[tokio::test]
async fn only_json_web_tokens_of_the_bearer_header_are_looked_at() {
    let auth = provider(Arc::default());
    let jwt = token(live(claims()));
    assert!(matches!(authenticate(&auth, &request(Some(&format!("Bearer {jwt}")))).await, Outcome::User(u) if u.identity.name == "anna@example.com"));
    assert!(matches!(authenticate(&auth, &request(Some(&format!("bearer  {jwt}")))).await, Outcome::User(_)), "scheme in any case");
    for other in [None, Some("Bearer 8f2c1d"), Some("Bearer a.b.c"), Some("Basic YTpi"), Some(&format!("Token {jwt}")[..])] {
        assert_eq!(authenticate(&auth, &request(other)).await, Outcome::Absent, "{other:?} is left to the server");
    }
}

#[tokio::test]
async fn a_bad_json_web_token_is_refused() {
    let auth = provider(Arc::default());
    let mut c = live(claims());
    c["aud"] = json!("someone else");
    let outcome = authenticate(&auth, &request(Some(&format!("Bearer {}", token(c))))).await;
    assert!(matches!(outcome, Outcome::Refused { status: StatusCode::UNAUTHORIZED, .. }), "{outcome:?}");
}

#[tokio::test]
async fn the_keys_are_fetched_at_the_start() {
    let calls = Arc::new(AtomicUsize::new(0));
    let auth = provider(calls.clone());
    ExternalAuth::warm_up(&auth).await;
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    auth.identify(&token(live(claims()))).await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2, "the first token needs no fetch");
}
