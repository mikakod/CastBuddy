//! The HTTP server loop behind both listeners. Compared to `axum::serve` it
//! limits how many connections one visitor and everybody together can hold,
//! drops connections that never finish sending a request, and stops within
//! seconds even if somebody is still downloading.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::Request;
use axum::Router;
use hyper::body::Incoming;
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio_util::task::TaskTracker;
use tower::ServiceExt;

use crate::access::visitor;
use crate::state::SharedState;

/// Time to send a complete request head; also ends idle keep-alive.
const HEADER_TIMEOUT: Duration = Duration::from_secs(15);
/// Time running responses get to finish at shutdown.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);
/// Largest request head. Real ones are around 1 KB.
const MAX_HEAD: usize = 32 * 1024;

#[derive(Clone, Copy)]
pub struct Limits {
    /// Connections in total. More wait in the system's queue.
    pub total: usize,
    /// Connections per visitor; more are closed at once.
    pub per_visitor: usize,
}

/// Connections currently held per visitor.
type Held = Arc<Mutex<HashMap<IpAddr, usize>>>;

struct Slot {
    held: Held,
    who: IpAddr,
}

impl Slot {
    fn take(held: &Held, who: IpAddr, max: usize) -> Option<Self> {
        let mut map = held.lock().unwrap_or_else(|e| e.into_inner());
        let count = map.entry(who).or_insert(0);
        if *count >= max {
            return None;
        }
        *count += 1;
        Some(Self {
            held: held.clone(),
            who,
        })
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut map = self.held.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = map.get_mut(&self.who) {
            *count -= 1;
            if *count == 0 {
                map.remove(&self.who);
            }
        }
    }
}

/// Serve `app` until the daemon shuts down.
pub async fn serve(listener: TcpListener, app: Router, limits: Limits, state: SharedState) {
    let free = Arc::new(Semaphore::new(limits.total));
    let held = Held::default();
    let connections = TaskTracker::new();
    loop {
        // Reserve a place first: what does not fit waits in the system's
        // queue and costs this process nothing.
        let place = tokio::select! {
            place = free.clone().acquire_owned() => place.expect("semaphore is never closed"),
            _ = state.shutdown.cancelled() => break,
        };
        let (stream, peer) = tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok(conn) => conn,
                Err(e) => {
                    // Usually "too many open files"; do not spin on it.
                    tracing::warn!("cannot accept connections: {e}");
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    continue;
                }
            },
            _ = state.shutdown.cancelled() => break,
        };
        // A reverse proxy speaks for all of its visitors.
        let ip = peer.ip().to_canonical();
        let max = if state.proxies.trusts(ip) {
            limits.total
        } else {
            limits.per_visitor
        };
        let Some(slot) = Slot::take(&held, visitor(ip), max) else {
            tracing::debug!(target: "access", "too many connections from {ip}");
            continue;
        };
        let _ = stream.set_nodelay(true);
        let (app, state) = (app.clone(), state.clone());
        connections.spawn(async move {
            let _guards = (place, slot);
            connection(stream, peer, app, &state).await;
        });
    }
    drop(listener);
    connections.close();
    connections.wait().await;
}

async fn connection(
    stream: tokio::net::TcpStream,
    peer: SocketAddr,
    app: Router,
    state: &SharedState,
) {
    let service = hyper::service::service_fn(|request: Request<Incoming>| {
        let mut request = request.map(Body::new);
        let client = state.proxies.client_ip(request.headers(), peer.ip());
        request.extensions_mut().insert(client);
        app.clone().oneshot(request)
    });
    let mut http = hyper::server::conn::http1::Builder::new();
    http.timer(TokioTimer::new())
        .header_read_timeout(HEADER_TIMEOUT)
        .max_buf_size(MAX_HEAD);
    let mut conn = pin!(http.serve_connection(TokioIo::new(stream), service));
    tokio::select! {
        // Errors here are visitors who hang up or time out: not our problem.
        _ = conn.as_mut() => {}
        _ = state.shutdown.cancelled() => {
            conn.as_mut().graceful_shutdown();
            let _ = tokio::time::timeout(SHUTDOWN_GRACE, conn).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_are_counted_and_given_back() {
        let held = Held::default();
        let who: IpAddr = "192.0.2.1".parse().unwrap();
        let a = Slot::take(&held, who, 2).unwrap();
        let b = Slot::take(&held, who, 2).unwrap();
        assert!(Slot::take(&held, who, 2).is_none());
        drop(a);
        assert!(
            Slot::take(&held, who, 2).is_some(),
            "a closed connection frees its slot"
        );
        drop(b);
        assert!(
            held.lock().unwrap().is_empty(),
            "nothing is remembered about visitors who left"
        );
    }
}
