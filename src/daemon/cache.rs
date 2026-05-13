use moka::future::Cache as MokaCache;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crate::protocol::CacheStats;

pub struct Cache {
    inner: MokaCache<String, String>,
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
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
        }
    }

    /// Resolve a value with single-flight: concurrent calls for the same key
    /// share the same `init` invocation. The miss counter only ticks once per
    /// dedup group; waiters get counted as hits.
    pub async fn resolve<F>(&self, key: String, init: F) -> Result<String, String>
    where
        F: Future<Output = Result<String, String>>,
    {
        let init_ran = Arc::new(AtomicBool::new(false));
        let flag = init_ran.clone();

        let result = self
            .inner
            .try_get_with(key, async move {
                flag.store(true, Ordering::Relaxed);
                init.await
            })
            .await;

        if init_ran.load(Ordering::Relaxed) {
            self.misses.fetch_add(1, Ordering::Relaxed);
        } else {
            self.hits.fetch_add(1, Ordering::Relaxed);
        }

        result.map_err(|e: Arc<String>| (*e).clone())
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
