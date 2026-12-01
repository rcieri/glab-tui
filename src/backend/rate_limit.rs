//! Concurrency bounding, request pacing and rate-limit retries for `gh` and
//! `glab` subprocess calls.
//!
//! [`RATE_LIMITER`] is the one [`ApiRateLimiter`] of the process.
//! [`ApiRateLimiter::pace_request`] hands out one of
//! [`MAX_CONCURRENT_REQUESTS`] slots and spaces the starts of consecutive
//! requests by at least [`MIN_INTER_REQUEST_DELAY`].
//!
//! `run_glab_bounded`, `GhBackend::run_gh_bounded` and both backends'
//! `raw_api` run each call through [`execute_with_retry`], which:
//!
//! - holds a slot for the duration of one attempt only, and releases it
//!   before any backoff sleep, so a request backing off leaves its slot to
//!   the others,
//! - retries a failure [`is_rate_limit_error`] recognizes from its text (a
//!   `429` HTTP status such as `HTTP 429` or `GET <url>: 429`, never bare
//!   digits like `#429`; `rate limit` written with a space, `_`, `-` or
//!   nothing between the words, `abuse detection`, `abuse-rate-limits`,
//!   `too many requests`, `retry-after`, `try again later`, `please wait`)
//!   up to [`MAX_RATE_LIMIT_RETRIES`] times, with exponential backoff from
//!   [`BASE_BACKOFF_DURATION`] plus a jitter mixed from the thread id,
//! - returns any other error at once, so the UI shows the real failure.
//!
//! A Terminal-tab re-run (`backend::logged_command::rerun`) takes a slot
//! through [`ApiRateLimiter::pace_request`] and is not retried. The diff
//! view's comment edit and delete run their `gh api` / `glab api` call
//! outside the limiter.
//!
//! Bulk operations (merging, editing or marking many items, the background
//! tab prefetch) call [`pace_bulk_operation`] before each item, which waits
//! [`BULK_PACING_DELAY`], to stay under secondary rate limits.

use anyhow::Result;
use std::sync::LazyLock;
use tokio::sync::{Mutex, Semaphore};
use tokio::time::{Duration, Instant};

/// Maximum concurrent CLI subprocesses allowed in flight across the entire application.
///
/// This limit is shared across both `GhBackend` and `GlabBackend`. A large concurrent
/// GitLab paginated fetch can temporarily occupy all slots; at the default `api_per_page = 100`
/// this is typically a single request per tab, so starvation is rare in practice.
pub const MAX_CONCURRENT_REQUESTS: usize = 8;

/// Minimum delay between starting consecutive requests to prevent secondary / abuse rate limits.
pub const MIN_INTER_REQUEST_DELAY: Duration = Duration::from_millis(50);

/// Pacing interval for sequential bulk operations (bulk edit, bulk merge, bulk retry).
pub const BULK_PACING_DELAY: Duration = Duration::from_millis(100);

/// Maximum retry attempts when rate limited.
pub const MAX_RATE_LIMIT_RETRIES: u32 = 3;

/// Base backoff duration before retrying rate-limited calls.
pub const BASE_BACKOFF_DURATION: Duration = Duration::from_millis(500);

/// Centralized rate limiter and concurrency bounding for CLI subprocess calls.
pub struct ApiRateLimiter {
    semaphore: Semaphore,
    last_request_time: Mutex<Option<Instant>>,
}

impl ApiRateLimiter {
    pub const fn new() -> Self {
        Self {
            semaphore: Semaphore::const_new(MAX_CONCURRENT_REQUESTS),
            last_request_time: Mutex::const_new(None),
        }
    }

    /// Acquire a concurrency permit and enforce minimum inter-request burst delay.
    ///
    /// This is **start-time pacing**: the delay is measured between when requests are
    /// *issued*, not when they *complete*. Up to `MAX_CONCURRENT_REQUESTS` subprocesses
    /// may be in flight simultaneously once they have each passed through this gate,
    /// which prevents burst issuance while allowing legitimate concurrent activity.
    pub async fn pace_request(&self) -> tokio::sync::SemaphorePermit<'_> {
        let permit = self.semaphore.acquire().await.expect("semaphore closed");
        let mut last = self.last_request_time.lock().await;
        let now = Instant::now();
        if let Some(prev) = *last {
            let elapsed = now.saturating_duration_since(prev);
            if elapsed < MIN_INTER_REQUEST_DELAY {
                tokio::time::sleep(MIN_INTER_REQUEST_DELAY - elapsed).await;
            }
        }
        *last = Some(Instant::now());
        permit
    }
}

pub static RATE_LIMITER: LazyLock<ApiRateLimiter> = LazyLock::new(ApiRateLimiter::new);

/// Text that directly precedes an HTTP status in `gh`/`glab` errors: `HTTP 429`,
/// `status code: 429`, and the GitLab client's `GET <url>: 429 <message>`.
const HTTP_STATUS_PREFIXES: &[&str] = &[
    "http ",
    "http/1.1 ",
    "http/2 ",
    "status ",
    "status code ",
    ": ",
];

fn mentions_http_429(lower: &str) -> bool {
    lower.match_indices("429").any(|(start, status)| {
        let is_whole_number =
            !lower[start + status.len()..].starts_with(|c: char| c.is_ascii_alphanumeric());
        is_whole_number
            && HTTP_STATUS_PREFIXES
                .iter()
                .any(|prefix| lower[..start].ends_with(prefix))
    })
}

/// Checks if an error string or stderr output indicates rate limiting, HTTP
/// 429, or abuse detection.
pub fn is_rate_limit_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    mentions_http_429(&lower)
        || lower.contains("rate limit")
        || lower.contains("ratelimit")
        || lower.contains("rate_limit")
        || lower.contains("rate-limit")
        || lower.contains("secondary rate limit")
        || lower.contains("abuse detection")
        || lower.contains("abuse-rate-limits")
        || lower.contains("too many requests")
        || lower.contains("retry-after")
        || lower.contains("try again later")
        || lower.contains("please wait")
}

fn calculate_jitter(attempt: u32) -> Duration {
    // Mix the current thread ID into the jitter so concurrent tasks retrying after
    // the same 429 window don't all produce the same delay (which would cause a
    // thundering-herd on the next attempt). `ThreadId::as_u64` is nightly-only,
    // so we derive a stable hash from its Debug representation instead.
    let thread_hash: u32 = format!("{:?}", std::thread::current().id())
        .bytes()
        .fold(0u32, |acc, b| acc.wrapping_mul(31).wrapping_add(b as u32));
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(42);
    let mixed = nanos
        .wrapping_add(thread_hash)
        .wrapping_add(attempt.wrapping_mul(7919));
    let jitter_ms = (mixed % 200) as u64;
    Duration::from_millis(jitter_ms)
}

/// Execute an async operation with rate limiter pacing and exponential backoff on rate limits.
pub async fn execute_with_retry<F, Fut, T>(op: F) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T>>,
{
    execute_with_retry_on(&RATE_LIMITER, op).await
}

async fn execute_with_retry_on<F, Fut, T>(limiter: &ApiRateLimiter, mut op: F) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T>>,
{
    let mut attempt = 0;
    let mut backoff = BASE_BACKOFF_DURATION;

    loop {
        // The permit covers the subprocess only, so a request backing off
        // leaves its concurrency slot to the others.
        let result = {
            let _permit = limiter.pace_request().await;
            op().await
        };
        match result {
            Ok(res) => return Ok(res),
            Err(e) => {
                let err_msg = e.to_string();
                if attempt < MAX_RATE_LIMIT_RETRIES && is_rate_limit_error(&err_msg) {
                    attempt += 1;
                    let delay = backoff + calculate_jitter(attempt);
                    tokio::time::sleep(delay).await;
                    backoff *= 2;
                    continue;
                }
                return Err(e);
            }
        }
    }
}

/// Paces sequential bulk operations to avoid triggering secondary rate limits.
pub async fn pace_bulk_operation() {
    tokio::time::sleep(BULK_PACING_DELAY).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_rate_limit_error() {
        assert!(is_rate_limit_error("HTTP 429: Too Many Requests"));
        assert!(is_rate_limit_error("API rate limit exceeded for user"));
        assert!(is_rate_limit_error(
            "You have exceeded a secondary rate limit. Please wait a few minutes."
        ));
        assert!(is_rate_limit_error("abuse detection mechanism triggered"));
        assert!(is_rate_limit_error("Please try again later."));
        assert!(is_rate_limit_error("retry-after: 60"));
        assert!(!is_rate_limit_error("404 Not Found"));
        assert!(!is_rate_limit_error("GraphQL error: syntax error"));
        assert!(!is_rate_limit_error("remote repository not found"));
        assert!(is_rate_limit_error("gh: Request failed (HTTP 429)"));
        assert!(is_rate_limit_error(
            "GET https://gitlab.example.com/api/v4/projects/1/issues: 429 failed to parse unknown error format: Retry later"
        ));
        assert!(is_rate_limit_error("unexpected status code: 429"));
    }

    #[test]
    fn digits_429_outside_an_http_status_are_not_a_rate_limit() {
        assert!(!is_rate_limit_error("issue #429 not found"));
        assert!(!is_rate_limit_error("glab mr view 429: 404 Not Found"));
        assert!(!is_rate_limit_error("syntax error at line 429"));
        assert!(!is_rate_limit_error("commit 4291abc not found"));
        assert!(!is_rate_limit_error("HTTP 4290 unknown"));
    }

    #[tokio::test]
    async fn backoff_sleep_releases_the_concurrency_permit() {
        let limiter = ApiRateLimiter::new();
        let (first_failure_tx, first_failure_rx) = tokio::sync::oneshot::channel();
        let mut first_failure_tx = Some(first_failure_tx);
        let retrying = execute_with_retry_on(&limiter, || {
            let signal = first_failure_tx.take();
            async move {
                if let Some(signal) = signal {
                    let _ = signal.send(());
                    anyhow::bail!("HTTP 429: Too Many Requests");
                }
                Ok(())
            }
        });
        let permits_during_backoff = async {
            first_failure_rx.await.unwrap();
            // The failing attempt and the start of its backoff sleep run in the
            // same poll of `retrying`, so the loop is asleep by the time this resumes.
            limiter.semaphore.available_permits()
        };

        let (result, permits) = tokio::join!(retrying, permits_during_backoff);

        result.unwrap();
        assert_eq!(permits, MAX_CONCURRENT_REQUESTS);
    }

    #[tokio::test]
    async fn test_execute_with_retry_succeeds_immediately() {
        let count = std::sync::atomic::AtomicUsize::new(0);
        let res = execute_with_retry(|| async {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok::<_, anyhow::Error>(42)
        })
        .await;

        assert_eq!(res.unwrap(), 42);
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn test_execute_with_retry_retries_on_rate_limit() {
        let count = std::sync::atomic::AtomicUsize::new(0);
        let res = execute_with_retry(|| async {
            let prev = count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if prev == 0 {
                anyhow::bail!("HTTP 429: Too Many Requests");
            }
            Ok::<_, anyhow::Error>("success")
        })
        .await;

        assert_eq!(res.unwrap(), "success");
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn test_execute_with_retry_fails_immediately_on_non_rate_limit() {
        let count = std::sync::atomic::AtomicUsize::new(0);
        let res: Result<()> = execute_with_retry(|| async {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            anyhow::bail!("Resource not found");
        })
        .await;

        assert!(res.is_err());
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1);
    }
}
