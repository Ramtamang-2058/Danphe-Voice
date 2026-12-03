//! Shared helpers for provider adapters.

use std::time::{Duration, Instant};

use danphe_core::{CancelToken, Cancelled};

/// Join a base URL and a path without producing duplicate slashes.
pub(crate) fn join_url(base_url: &str, path: &str) -> String {
    format!(
        "{}/{}",
        base_url.trim_end_matches('/'),
        path.trim_start_matches('/')
    )
}

/// Build the blocking HTTP client used by all network providers.
pub(crate) fn http_client(timeout: Duration) -> Result<reqwest::blocking::Client, reqwest::Error> {
    reqwest::blocking::Client::builder()
        .timeout(timeout)
        .connect_timeout(timeout.min(Duration::from_secs(10)))
        .user_agent(concat!("danphe-voice/", env!("CARGO_PKG_VERSION")))
        .build()
}

/// Attach a bearer token when one is configured.
pub(crate) fn with_auth(
    request: reqwest::blocking::RequestBuilder,
    api_key: &str,
) -> reqwest::blocking::RequestBuilder {
    if api_key.is_empty() {
        request
    } else {
        request.bearer_auth(api_key)
    }
}

/// Keep error bodies short enough for logs.
pub(crate) fn truncate_body(body: &str) -> String {
    const LIMIT: usize = 500;
    if body.len() <= LIMIT {
        body.to_string()
    } else {
        let mut end = LIMIT - '…'.len_utf8();
        while end > 0 && !body.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}…", &body[..end])
    }
}

/// Sleep in small slices so cancellation is observed promptly.
pub(crate) fn sleep_interruptible(
    duration: Duration,
    cancel: &CancelToken,
) -> Result<(), Cancelled> {
    let deadline = Instant::now() + duration;
    loop {
        cancel.check()?;
        let now = Instant::now();
        if now >= deadline {
            return Ok(());
        }
        let remaining = deadline.saturating_duration_since(now);
        std::thread::sleep(remaining.min(Duration::from_millis(10)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_urls() {
        assert_eq!(
            join_url("http://localhost:8080/v1/", "/audio/transcriptions"),
            "http://localhost:8080/v1/audio/transcriptions"
        );
    }

    #[test]
    fn truncates_on_char_boundary() {
        let body = "é".repeat(400);
        let truncated = truncate_body(&body);
        assert!(truncated.len() <= 502);
        assert!(truncated.ends_with('…'));
    }
}
