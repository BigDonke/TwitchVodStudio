//! One bandwidth limit shared by every video and clip download in the process.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

static LIMIT: AtomicU64 = AtomicU64::new(0);
static NEXT: Mutex<Option<Instant>> = Mutex::new(None);

/// Bytes per second for all downloads together. None or 0 turns the limit off.
pub fn set_limit(bytes_per_sec: Option<u64>) {
    LIMIT.store(bytes_per_sec.unwrap_or(0), Ordering::Relaxed);
}

pub fn limit() -> Option<u64> {
    Some(LIMIT.load(Ordering::Relaxed)).filter(|&l| l > 0)
}

/// Call after receiving `n` bytes. Each call books the time those bytes take at
/// the limit and waits for its slot, so parallel downloads share the limit.
pub async fn take(n: u64) {
    let Some(limit) = limit() else { return };
    let wait = {
        let mut next = NEXT.lock().unwrap();
        let now = Instant::now();
        // Idle time is not saved up, so there is no burst after a pause
        let start = next.map_or(now, |t| t.max(now));
        *next = Some(start + Duration::from_secs_f64(n as f64 / limit as f64));
        start - now
    };
    if !wait.is_zero() {
        tokio::time::sleep(wait).await;
    }
}
