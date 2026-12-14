//! Load on the server through its routes, for the baseline of the lock (`saas/LOCKING.md`,
//! step 0): requests are sent to the router like the editor sends them, their latencies
//! collected and reported with the times of the lock (`crate::locking`).

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use axum::Router;
use http_body_util::BodyExt;
use serde::de::DeserializeOwned;
use serde::Serialize;
use std::time::{Duration, Instant};
use tower::ServiceExt;

/// Sends a JSON request; the answer must be a success. Returns it decoded and how long it took.
pub async fn send<T: DeserializeOwned>(app: &Router, method: &str, uri: &str, body: &impl Serialize) -> (T, Duration) {
    let body = serde_json::to_string(body).unwrap();
    let started = Instant::now();
    let req = Request::builder().method(method).uri(uri).header(header::CONTENT_TYPE, "application/json").body(Body::from(body)).unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let took = started.elapsed();
    assert!(status == StatusCode::OK || status == StatusCode::CREATED, "{method} {uri}: {status} {}", String::from_utf8_lossy(&bytes));
    (serde_json::from_slice(&bytes).unwrap(), took)
}

/// Latencies of one kind of request.
#[derive(Default)]
pub struct Latencies(pub Vec<Duration>);

impl Latencies {
    pub fn add(&mut self, d: Duration) {
        self.0.push(d);
    }

    /// The latency below which `p` percent of the requests stayed (nearest rank).
    pub fn percentile(&self, p: f64) -> Duration {
        let mut sorted = self.0.clone();
        sorted.sort();
        if sorted.is_empty() {
            return Duration::ZERO;
        }
        let rank = ((p / 100.0) * sorted.len() as f64).ceil() as usize;
        sorted[rank.clamp(1, sorted.len()) - 1]
    }

    /// A line of the report: count, p50, p95, max in milliseconds.
    pub fn line(&self, what: &str) -> String {
        format!("| {what} | {} | {:.1} | {:.1} | {:.1} |", self.0.len(), ms(self.percentile(50.0)), ms(self.percentile(95.0)), ms(self.percentile(100.0)))
    }
}

pub fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

#[cfg(test)]
mod tests;
