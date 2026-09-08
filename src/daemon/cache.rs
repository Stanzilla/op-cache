use moka::{future::Cache as MokaCache, notification::RemovalCause};
use std::collections::HashMap;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{watch, Mutex, Semaphore};

use crate::config::Config;
use crate::protocol::{CacheKey, CacheStats, FailureKind, Resolution};

struct InFlight {
    lease_id: u64,
    result_tx: watch::Sender<Option<Resolution>>,
}

pub enum ResolveAction {
    Ready(Resolution),
    Owner {
        lease_id: u64,
        result_rx: watch::Receiver<Option<Resolution>>,
    },
    Wait(watch::Receiver<Option<Resolution>>),
}

pub struct Cache {
    values: MokaCache<CacheKey, String>,
    failures: MokaCache<CacheKey, Resolution>,
    in_flight: Mutex<HashMap<CacheKey, InFlight>>,
    next_lease_id: AtomicU64,
    stats: Mutex<CacheStats>,
    evictions: Arc<AtomicU64>,
    expirations: Arc<AtomicU64>,
    failure_retry_seconds: u64,
    pub backend_slots: Semaphore,
}

impl Cache {
    pub fn new(config: &Config) -> Self {
        let evictions = Arc::new(AtomicU64::new(0));
        let expirations = Arc::new(AtomicU64::new(0));
        let eviction_count = evictions.clone();
        let expiration_count = expirations.clone();
        let values = MokaCache::builder()
            .max_capacity(config.max_entries)
            .time_to_live(Duration::from_secs(config.ttl_seconds))
            .eviction_listener(move |_, _, cause| match cause {
                RemovalCause::Size => {
                    eviction_count.fetch_add(1, Ordering::Relaxed);
                }
                RemovalCause::Expired => {
                    expiration_count.fetch_add(1, Ordering::Relaxed);
                }
                _ => {}
            })
            .build();
        Self {
            values,
            failures: MokaCache::builder()
                .max_capacity(config.max_entries)
                .time_to_live(Duration::from_secs(config.failure_retry_seconds))
                .build(),
            in_flight: Mutex::new(HashMap::new()),
            next_lease_id: AtomicU64::new(1),
            stats: Mutex::new(CacheStats::default()),
            evictions,
            expirations,
            failure_retry_seconds: config.failure_retry_seconds,
            backend_slots: Semaphore::new(config.max_concurrent_reads),
        }
    }

    pub async fn begin(&self, key: &CacheKey) -> ResolveAction {
        // This lock also covers insertion and invalidation, making clear a boundary
        // that no older lease can cross to repopulate the cache.
        let mut pending = self.in_flight.lock().await;
        if let Some(value) = self.values.get(key).await {
            self.stats.lock().await.hits += 1;
            return ResolveAction::Ready(Resolution::Success { value });
        }
        if let Some(error) = self.failures.get(key).await {
            self.stats.lock().await.cooldown_hits += 1;
            return ResolveAction::Ready(error);
        }
        if let Some(entry) = pending.get(key) {
            self.stats.lock().await.coalesced += 1;
            return ResolveAction::Wait(entry.result_tx.subscribe());
        }
        let lease_id = self.next_lease_id.fetch_add(1, Ordering::Relaxed);
        let (result_tx, result_rx) = watch::channel(None);
        pending.insert(
            key.clone(),
            InFlight {
                lease_id,
                result_tx,
            },
        );
        self.stats.lock().await.misses += 1;
        ResolveAction::Owner {
            lease_id,
            result_rx,
        }
    }

    pub async fn backend_started(&self) {
        self.stats.lock().await.backend_calls += 1;
    }

    pub async fn complete(&self, key: &CacheKey, lease_id: u64, resolution: Resolution) -> bool {
        let mut pending = self.in_flight.lock().await;
        if pending
            .get(key)
            .is_none_or(|entry| entry.lease_id != lease_id)
        {
            return false;
        }
        let mut stats = self.stats.lock().await;
        match &resolution {
            Resolution::Success { value } => {
                // One-time passwords must never outlive their current use.
                if !key
                    .reference
                    .split('?')
                    .nth(1)
                    .is_some_and(|query| query.split('&').any(|part| part == "attribute=otp"))
                {
                    self.values.insert(key.clone(), value.clone()).await;
                }
                stats.last_success_unix_seconds = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .ok()
                    .map(|time| time.as_secs());
            }
            Resolution::Error { kind, .. } => {
                match kind {
                    FailureKind::Timeout => {
                        stats.timeouts += 1;
                        stats.failures += 1;
                    }
                    FailureKind::Backend => stats.failures += 1,
                    FailureKind::Cancelled => stats.cancellations += 1,
                    _ => {}
                }
                if self.failure_retry_seconds > 0
                    && matches!(kind, FailureKind::Backend | FailureKind::Timeout)
                {
                    self.failures.insert(key.clone(), resolution.clone()).await;
                }
            }
        }
        if let Some(entry) = pending.remove(key) {
            entry.result_tx.send_replace(Some(resolution));
        }
        true
    }

    pub async fn cancel(&self, key: &CacheKey, lease_id: u64) {
        self.complete(
            key,
            lease_id,
            Resolution::error(
                FailureKind::Cancelled,
                "resolution owner disconnected or cancelled",
            ),
        )
        .await;
    }

    pub async fn invalidate(&self, key: Option<&CacheKey>) {
        let mut pending = self.in_flight.lock().await;
        let invalidated = Resolution::error(
            FailureKind::Invalidated,
            "resolution invalidated; retry the requested reference",
        );
        if let Some(key) = key {
            self.values.invalidate(key).await;
            self.failures.invalidate(key).await;
            if let Some(entry) = pending.remove(key) {
                entry.result_tx.send_replace(Some(invalidated));
            }
        } else {
            self.values.invalidate_all();
            self.failures.invalidate_all();
            for (_, entry) in pending.drain() {
                entry.result_tx.send_replace(Some(invalidated.clone()));
            }
        }
    }

    pub async fn stats(&self) -> CacheStats {
        let pending = self.in_flight.lock().await;
        self.values.run_pending_tasks().await;
        let mut stats = self.stats.lock().await.clone();
        stats.entries = self.values.entry_count();
        stats.in_flight = pending.len();
        stats.evictions = self.evictions.load(Ordering::Relaxed);
        stats.expirations = self.expirations.load(Ordering::Relaxed);
        let requests = stats.hits + stats.misses + stats.coalesced + stats.cooldown_hits;
        stats.hit_rate = if requests == 0 {
            0.0
        } else {
            stats.hits as f64 / requests as f64
        };
        stats
    }
}

pub async fn wait_for_result(mut receiver: watch::Receiver<Option<Resolution>>) -> Resolution {
    loop {
        if let Some(result) = receiver.borrow().clone() {
            return result;
        }
        if receiver.changed().await.is_err() {
            return Resolution::error(FailureKind::Cancelled, "resolution owner disconnected");
        }
    }
}
