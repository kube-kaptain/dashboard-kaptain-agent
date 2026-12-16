//! The three paths the kubelet probes, on one small HTTP listener.
//!
//!   /startup    the agent has read its config and passed its startup checks
//!   /readiness  it has read the namespace at least once
//!   /liveness   its loop is still going round
//!
//! None of them depends on the api. An api that is down must not make the
//! agent look broken to the environment it runs in: the agent's own deploy
//! would then fail for a reason that has nothing to do with it.

use http_body_util::Full;
use hyper::body::{Bytes, Incoming};
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::net::TcpListener;

#[derive(Default)]
pub struct Health {
    started: AtomicBool,
    ready: AtomicBool,
    /// When the loop last went round, in seconds since 1970
    last_beat: AtomicU64,
    /// How long between beats before the loop counts as stuck
    stale_after_seconds: AtomicU64,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_secs())
        .unwrap_or(0)
}

impl Health {
    pub fn new(sample_period_seconds: u64) -> Arc<Health> {
        let health = Health::default();
        // Three periods, and never less than two minutes, so that one slow
        // read of a busy namespace is not taken for a hang.
        health
            .stale_after_seconds
            .store((sample_period_seconds * 3).max(120), Ordering::Relaxed);
        health.last_beat.store(now(), Ordering::Relaxed);
        Arc::new(health)
    }

    pub fn started(&self) {
        self.started.store(true, Ordering::Relaxed);
    }

    pub fn ready(&self) {
        self.ready.store(true, Ordering::Relaxed);
    }

    pub fn beat(&self) {
        self.last_beat.store(now(), Ordering::Relaxed);
    }

    fn alive(&self) -> bool {
        now().saturating_sub(self.last_beat.load(Ordering::Relaxed)) <= self.stale_after_seconds.load(Ordering::Relaxed)
    }

    fn answer(&self, path: &str) -> (StatusCode, &'static str) {
        let passing = match path {
            "/startup" => self.started.load(Ordering::Relaxed),
            "/readiness" => self.ready.load(Ordering::Relaxed),
            "/liveness" => self.alive(),
            _ => return (StatusCode::NOT_FOUND, "not found\n"),
        };
        if passing {
            (StatusCode::OK, "ok\n")
        } else {
            (StatusCode::SERVICE_UNAVAILABLE, "not yet\n")
        }
    }
}

/// Listen for probes until the process ends.
pub async fn serve(health: Arc<Health>, port: u16) -> anyhow::Result<()> {
    let listener = TcpListener::bind(("0.0.0.0", port)).await?;
    loop {
        let (stream, _) = listener.accept().await?;
        let health = health.clone();
        tokio::spawn(async move {
            let service = service_fn(move |request: Request<Incoming>| {
                let health = health.clone();
                async move {
                    let (status, body) = health.answer(request.uri().path());
                    let mut response = Response::new(Full::new(Bytes::from_static(body.as_bytes())));
                    *response.status_mut() = status;
                    Ok::<_, std::convert::Infallible>(response)
                }
            });
            // A probe that hangs up early is not worth a line in the log.
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(stream), service)
                .await;
        });
    }
}
