use super::*;
use ring::rand::SystemRandom;
use ring::signature::{RsaKeyPair, RSA_PKCS1_SHA256};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

const KEY: &[u8] = include_bytes!("test-key.der");
const AUD: &str = "8addb740819b4c45c81ee17d2c93abe980713b1d1d4616ed0efef08968873997";
const NOW: u64 = 1_800_000_000;

fn config() -> CloudflareAccess {
    CloudflareAccess { team_domain: "team.cloudflareaccess.com".into(), audience: vec![AUD.into()], groups_claim: "groups".into(), ..Default::default() }
}

fn pair() -> RsaKeyPair {
    RsaKeyPair::from_der(KEY).unwrap()
}

/// The certs answer of the team with the test key under `kid`.
fn certs(kid: &str) -> String {
    let public = ring::rsa::PublicKeyComponents::<Vec<u8>>::from(pair().public());
    let b64 = |b: &[u8]| URL_SAFE_NO_PAD.encode(b);
    json!({ "keys": [
        { "kid": "ec", "kty": "EC", "crv": "P-256" },
        { "kid": kid, "kty": "RSA", "alg": "RS256", "n": b64(&public.n), "e": b64(&public.e) }
    ] })
    .to_string()
}

fn sign(header: Value, claims: Value) -> String {
    let b64 = |v: &Value| URL_SAFE_NO_PAD.encode(v.to_string());
    let input = format!("{}.{}", b64(&header), b64(&claims));
    let key = pair();
    let mut sig = vec![0; key.public().modulus_len()];
    key.sign(&RSA_PKCS1_SHA256, &SystemRandom::new(), input.as_bytes(), &mut sig).unwrap();
    format!("{input}.{}", URL_SAFE_NO_PAD.encode(sig))
}

fn claims() -> Value {
    json!({ "aud": [AUD], "email": "Anna@Example.com", "exp": NOW + 600, "iat": NOW, "nbf": NOW, "iss": "https://team.cloudflareaccess.com",
            "type": "app", "sub": "7335d417", "custom": { "groups": ["Engineering", " Quality "] } })
}

fn token(claims: Value) -> String {
    sign(json!({ "alg": "RS256", "kid": "k1", "typ": "JWT" }), claims)
}

fn keys() -> KeySet {
    KeySet::parse(&certs("k1")).unwrap()
}

#[test]
fn a_user_token_gives_the_email_and_the_qualified_groups() {
    let id = verify(&config(), &keys(), &token(claims()), NOW).unwrap();
    assert_eq!(id, Identity { name: "anna@example.com".into(), provider: "cf".into(), groups: vec!["cf:Engineering".into(), "cf:Quality".into()] });
}

#[test]
fn a_service_token_gives_its_client_id() {
    let c = json!({ "aud": AUD, "common_name": "abc.access", "sub": "", "exp": NOW + 600, "iat": NOW, "iss": "https://team.cloudflareaccess.com/", "type": "app" });
    let id = verify(&config(), &keys(), &token(c), NOW).unwrap();
    assert_eq!((id.name.as_str(), id.groups.len()), ("abc.access", 0));
}

#[test]
fn groups_need_the_configured_claim() {
    let id = verify(&CloudflareAccess { groups_claim: String::new(), ..config() }, &keys(), &token(claims()), NOW).unwrap();
    assert!(id.groups.is_empty());
    let mut c = claims();
    c["custom"] = json!({ "groups": "Wiring" });
    assert_eq!(verify(&config(), &keys(), &token(c), NOW).unwrap().groups, ["cf:Wiring"]);
}

#[test]
fn tokens_with_wrong_claims_are_refused() {
    let refused = |change: &dyn Fn(&mut Value), now: u64| {
        let mut c = claims();
        change(&mut c);
        verify(&config(), &keys(), &token(c), now).unwrap_err()
    };
    assert_eq!(refused(&|_| {}, NOW + 600 + LEEWAY_SECS + 1), invalid("token expired"));
    assert!(verify(&config(), &keys(), &token(claims()), NOW + 600 + LEEWAY_SECS).is_ok(), "clock differences are tolerated");
    assert_eq!(refused(&|c| c["nbf"] = json!(NOW + 3600), NOW), invalid("token not valid yet"));
    assert_eq!(refused(&|c| c["aud"] = json!(["other"]), NOW), invalid("token of another application"));
    assert_eq!(refused(&|c| c["iss"] = json!("https://evil.cloudflareaccess.com"), NOW), invalid("token of another team"));
    assert_eq!(refused(&|c| c["type"] = json!("org"), NOW), invalid("not an application token"));
    assert_eq!(refused(&|c| c["exp"] = Value::Null, NOW), invalid("token without expiry"));
    assert_eq!(refused(&|c| c["email"] = Value::Null, NOW), invalid("token without email or service token"));
}

#[test]
fn forged_tokens_are_refused() {
    let good = token(claims());
    let (signed, _) = good.rsplit_once('.').unwrap();
    let other = token(json!({ "email": "boss@example.com" }));
    let forged = format!("{signed}.{}", other.rsplit_once('.').unwrap().1);
    assert_eq!(verify(&config(), &keys(), &forged, NOW), Err(invalid("wrong signature")));
    let none = format!("{}.{}.", URL_SAFE_NO_PAD.encode(json!({ "alg": "none", "kid": "k1" }).to_string()), signed.split('.').nth(1).unwrap());
    assert_eq!(verify(&config(), &keys(), &none, NOW), Err(invalid("token not signed with RS256")));
    assert_eq!(verify(&config(), &keys(), "abc", NOW), Err(invalid("not a JSON web token")));
    let unknown = sign(json!({ "alg": "RS256", "kid": "k2" }), claims());
    assert_eq!(verify(&config(), &keys(), &unknown, NOW), Err(TokenError::UnknownKey("k2".into())));
}

#[test]
fn settings_are_checked() {
    assert!(config().check().is_ok());
    assert_eq!(CloudflareAccess { team_domain: "https://Team.cloudflareaccess.com/".into(), ..config() }.certs_url(), "https://team.cloudflareaccess.com/cdn-cgi/access/certs");
    assert!(CloudflareAccess { team_domain: String::new(), ..config() }.check().is_err());
    assert!(CloudflareAccess { team_domain: "team.example/x".into(), ..config() }.check().is_err());
    assert!(CloudflareAccess { audience: vec![" ".into()], ..config() }.check().is_err());
    assert!(CloudflareAccess { id: "a:b".into(), ..config() }.check().is_err());
    assert_eq!(config().provider().kind, KIND);
    assert!(KeySet::parse(r#"{"keys":[]}"#).is_err());
}

#[tokio::test]
async fn the_verifier_fetches_keys_once_for_unknown_ids() {
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let fetch: Fetch = Arc::new(move |url: &str| {
        assert_eq!(url, "https://team.cloudflareaccess.com/cdn-cgi/access/certs");
        counted.fetch_add(1, Ordering::SeqCst);
        Ok(certs("k1"))
    });
    let v = Verifier::with_fetch(config(), fetch);
    let mut c = claims();
    c["exp"] = json!(crate::unix_now() + 600);
    c["nbf"] = json!(crate::unix_now());
    assert_eq!(v.identify(&token(c.clone())).await.unwrap().name, "anna@example.com");
    assert_eq!(v.identify(&token(c.clone())).await.unwrap().name, "anna@example.com");
    assert_eq!(calls.load(Ordering::SeqCst), 1, "known keys are kept");
    let unknown = sign(json!({ "alg": "RS256", "kid": "k9" }), c);
    assert_eq!(v.identify(&unknown).await, Err(TokenError::UnknownKey("k9".into())));
    assert_eq!(calls.load(Ordering::SeqCst), 1, "no new fetch within 30 seconds");
}

fn valid_claims() -> Value {
    let mut c = claims();
    c["exp"] = json!(crate::unix_now() + 600);
    c["nbf"] = json!(crate::unix_now());
    c
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn requests_wait_for_the_keys_being_fetched() {
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let fetch: Fetch = Arc::new(move |_: &str| {
        counted.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(200));
        Ok(certs("k1"))
    });
    let v = Arc::new(Verifier::with_fetch(config(), fetch));
    let t = token(valid_claims());
    let tasks: Vec<_> = (0..8)
        .map(|_| {
            let (v, t) = (v.clone(), t.clone());
            tokio::spawn(async move { v.identify(&t).await })
        })
        .collect();
    for task in tasks {
        assert_eq!(task.await.unwrap().unwrap().name, "anna@example.com", "no request is refused while the keys arrive");
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn the_keys_are_fetched_at_the_start() {
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let fetch: Fetch = Arc::new(move |_: &str| {
        counted.fetch_add(1, Ordering::SeqCst);
        Ok(certs("k1"))
    });
    let v = Verifier::with_fetch(config(), fetch);
    v.prefetch().await;
    v.prefetch().await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(v.identify(&token(valid_claims())).await.unwrap().name, "anna@example.com");
    assert_eq!(calls.load(Ordering::SeqCst), 1, "the first token needs no fetch");
}

#[tokio::test]
async fn unreachable_keys_refuse_the_token() {
    let v = Verifier::with_fetch(config(), Arc::new(|_: &str| Err("offline".to_string())));
    assert!(matches!(v.identify(&token(claims())).await, Err(TokenError::Invalid(e)) if e.contains("offline")));
}

#[test]
fn the_sign_in_time_is_read_from_the_token() {
    assert_eq!(issued_at(&token(claims())), NOW);
    assert_eq!(issued_at("not a token"), 0);
}

#[test]
fn requests_from_pages_of_other_origins_are_cross_site() {
    let headers = |pairs: &[(&'static str, &str)]| {
        let mut h = HeaderMap::new();
        for (name, value) in pairs {
            h.insert(*name, HeaderValue::from_str(value).unwrap());
        }
        h
    };
    assert!(!cross_site(&headers(&[]), false), "desktop clients and the command line");
    assert!(!cross_site(&headers(&[("sec-fetch-site", "same-origin"), ("origin", "https://evil.example")]), false));
    assert!(!cross_site(&headers(&[("sec-fetch-site", "none")]), false));
    assert!(cross_site(&headers(&[("sec-fetch-site", "same-site")]), false), "a page of a sibling subdomain");
    assert!(cross_site(&headers(&[("sec-fetch-site", "cross-site")]), false));
    assert!(!cross_site(&headers(&[("origin", "https://parts.example"), ("host", "parts.example")]), false));
    assert!(cross_site(&headers(&[("origin", "https://evil.example"), ("host", "parts.example")]), false));
    assert!(cross_site(&headers(&[("origin", "null"), ("host", "parts.example")]), false));
    // A proxy that rewrites Host (cloudflared's httpHostHeader, nginx proxy_set_header).
    let proxied = headers(&[("origin", "https://parts.example"), ("host", "localhost:8090"), ("x-forwarded-host", "parts.example")]);
    assert!(!cross_site(&proxied, true), "the host the browser asked for, named by a trusted proxy");
    assert!(cross_site(&proxied, false), "anybody else may send X-Forwarded-Host");
    let evil = headers(&[("origin", "https://evil.example"), ("host", "localhost:8090"), ("x-forwarded-host", "parts.example")]);
    assert!(cross_site(&evil, true));
}
