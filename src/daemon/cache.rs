use moka::future::Cache as MokaCache;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::{watch, Mutex};

use crate::protocol::{CacheStats, Resolution};

struct InFlight {
    lease_id: u64,
    started_at: Instant,
    result_tx: watch::Sender<Option<Resolution>>,
}

pub enum ResolveAction {
    Resolved(String),
    ResolveRequired {
        lease_id: u64,
    },
    Wait {
        lease_id: u64,
        result_rx: watch::Receiver<Option<Resolution>>,
    },
}

pub struct Cache {
    inner: MokaCache<String, String>,
    in_flight: Mutex<HashMap<String, InFlight>>,
    next_lease_id: AtomicU64,
    hits: AtomicU64,
    misses: AtomicU64,
}

impl Cache {
    pub fn new(max_entries: u64, ttl_seconds: u64) -> Self {
        let inner = MokaCache::builder()
            .max_capacity(max_entries)
            .time_to_live(Duration::from_secs(ttl_seconds))
            .build();

        Self {
            inner,
            in_flight: Mutex::new(HashMap::new()),
            next_lease_id: AtomicU64::new(1),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
        }
    }

    pub async fn begin_resolve(&self, key: &str, timeout: Duration) -> ResolveAction {
        if let Some(value) = self.inner.get(key).await {
            self.hits.fetch_add(1, Ordering::Relaxed);
            return ResolveAction::Resolved(value);
        }

        let mut in_flight = self.in_flight.lock().await;

        if let Some(value) = self.inner.get(key).await {
            self.hits.fetch_add(1, Ordering::Relaxed);
            return ResolveAction::Resolved(value);
        }

        if in_flight
            .get(key)
            .is_some_and(|entry| entry.started_at.elapsed() >= timeout)
        {
            in_flight.remove(key);
        }

        if let Some(entry) = in_flight.get(key) {
            self.hits.fetch_add(1, Ordering::Relaxed);
            return ResolveAction::Wait {
                lease_id: entry.lease_id,
                result_rx: entry.result_tx.subscribe(),
            };
        }

        let lease_id = self.next_lease_id.fetch_add(1, Ordering::Relaxed);
        let (result_tx, _result_rx) = watch::channel(None);
        in_flight.insert(
            key.to_string(),
            InFlight {
                lease_id,
                started_at: Instant::now(),
                result_tx,
            },
        );
        self.misses.fetch_add(1, Ordering::Relaxed);

        ResolveAction::ResolveRequired { lease_id }
    }

    pub async fn wait_for_resolution(
        &self,
        key: &str,
        lease_id: u64,
        mut result_rx: watch::Receiver<Option<Resolution>>,
        timeout: Duration,
    ) -> Resolution {
        let wait = async {
            loop {
                if let Some(resolution) = result_rx.borrow().clone() {
                    return resolution;
                }
                if result_rx.changed().await.is_err() {
                    return Resolution::Error {
                        message: "resolution owner disconnected".to_string(),
                    };
                }
            }
        };

        match tokio::time::timeout(timeout, wait).await {
            Ok(resolution) => resolution,
            Err(_) => {
                self.expire_lease(key, lease_id).await;
                Resolution::Error {
                    message: format!("op read timed out after {:?}", timeout),
                }
            }
        }
    }

    pub async fn complete_resolution(
        &self,
        key: &str,
        lease_id: u64,
        resolution: Resolution,
    ) -> bool {
        let mut in_flight = self.in_flight.lock().await;
        let lease_matches = in_flight
            .get(key)
            .is_some_and(|entry| entry.lease_id == lease_id);

        if !lease_matches {
            return false;
        }

        if let Resolution::Success { value } = &resolution {
            self.inner.insert(key.to_string(), value.clone()).await;
        }

        if let Some(entry) = in_flight.remove(key) {
            entry.result_tx.send_replace(Some(resolution));
        }

        true
    }

    async fn expire_lease(&self, key: &str, lease_id: u64) {
        let mut in_flight = self.in_flight.lock().await;
        if in_flight
            .get(key)
            .is_some_and(|entry| entry.lease_id == lease_id)
        {
            in_flight.remove(key);
        }
    }

    pub fn clear(&self) {
        self.inner.invalidate_all();
        self.hits.store(0, Ordering::Relaxed);
        self.misses.store(0, Ordering::Relaxed);
    }

    pub fn stats(&self) -> CacheStats {
        let hits = self.hits.load(Ordering::Relaxed);
        let misses = self.misses.load(Ordering::Relaxed);
        let total = hits + misses;

        CacheStats {
            entries: self.inner.entry_count(),
            hits,
            misses,
            hit_rate: if total > 0 {
                hits as f64 / total as f64
            } else {
                0.0
            },
        }
    }
}
