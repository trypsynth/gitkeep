use std::{
	sync::{Arc, Mutex, PoisonError},
	time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow};
use http::{Request, StatusCode};
use octocrab::{
	Error as OctocrabError, OctoBody, Octocrab, OctocrabBuilder,
	service::middleware::retry::{RateLimitMetrics, RetryConfig},
};
use serde::de::DeserializeOwned;
use serde_json::{Value, from_str};

use crate::utils::plural;

/// How long a server may take to accept a connection, and then to send anything more, before the
/// request fails. Each request is retried a few times, so a dead server takes a few times this.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const READ_TIMEOUT: Duration = Duration::from_secs(60);

/// An API client for the forge at `base_url` (`None` for GitHub), signed in with `token` if given.
pub fn client(base_url: Option<&str>, token: Option<&str>) -> Result<Octocrab> {
	build_client(base_url, token, CONNECT_TIMEOUT, READ_TIMEOUT)
}

/// How often to retry a request that was rate limited, failed on the server, or lost its connection.
const RETRIES: usize = 3;

/// Says when a request is waiting out a rate limit, which can take GitHub up to an hour.
#[derive(Default)]
struct RateLimitNotice {
	/// When the wait last announced ends, so requests made side by side don't each announce it.
	until: Mutex<Option<Instant>>,
}

impl RateLimitMetrics for RateLimitNotice {
	fn retry_after_error(&self, _: &Request<OctoBody>, _: StatusCode, _: usize) {}

	fn rate_limited(&self, request: &Request<OctoBody>, _: StatusCode, _: usize, seconds: u64) {
		let mut until = self.until.lock().unwrap_or_else(PoisonError::into_inner);
		if until.is_none_or(|t| t <= Instant::now()) {
			*until = Some(Instant::now() + Duration::from_secs(seconds));
			drop(until);
			let host = request.uri().host().unwrap_or("The server");
			let minutes = usize::try_from(seconds.div_ceil(60)).unwrap_or(usize::MAX);
			eprintln!("{host} is limiting requests. Trying again in {}.", plural(minutes, "minute", "minutes"));
		}
	}
}

/// octocrab waits forever unless it's told not to, and by default retries a rate limit immediately.
fn build_client(base_url: Option<&str>, token: Option<&str>, connect: Duration, read: Duration) -> Result<Octocrab> {
	let retry = RetryConfig::HandleRateLimits {
		metrics: Arc::new(RateLimitNotice::default()),
		max_retries: RETRIES,
		min_wait_seconds: 60,
		retry_on_forbidden: false,
	};
	let mut builder = OctocrabBuilder::default()
		.set_connect_timeout(Some(connect))
		.set_read_timeout(Some(read))
		.add_retry_config(retry);
	if let Some(url) = base_url {
		builder = builder.base_uri(url).with_context(|| format!("'{url}' is not a valid address"))?;
	}
	let client = match token {
		Some(token) => builder.personal_token(token.to_string()).build(),
		None => builder.build(),
	};
	client.with_context(|| format!("Could not create a client for {}", base_url.unwrap_or("GitHub")))
}

/// A small JSON-over-HTTPS client for a self-hosted forge's REST API. It reuses octocrab's
/// transport (so no extra HTTP dependency is needed) but reads raw responses, so errors report
/// the forge's own status and message rather than octocrab's GitHub-specific parsing.
pub struct Http {
	host: String,
	client: Octocrab,
}

impl Http {
	pub fn new(host: &str, token: Option<&str>) -> Result<Self> {
		Ok(Self { host: host.to_string(), client: client(Some(&format!("https://{host}")), token)? })
	}

	/// A client for the test server at `url`, going by the name `host`.
	#[cfg(test)]
	pub fn for_test(host: &str, url: &str) -> Self {
		let timeout = Duration::from_millis(500);
		let client = build_client(Some(url), None, timeout, timeout).unwrap();
		Self { host: host.to_string(), client }
	}

	pub fn host(&self) -> &str {
		&self.host
	}

	async fn fetch(&self, path: &str) -> Result<(u16, String)> {
		let response =
			self.client._get(path).await.map_err(|e| anyhow!("Could not reach {}: {}", self.host, describe(&e)))?;
		let status = response.status().as_u16();
		let body = self.client.body_to_string(response).await.map_err(|e| anyhow!("{}", describe(&e)))?;
		Ok((status, body))
	}

	/// GETs `path` and parses the JSON body. A 404 is `Ok(None)`, so callers can tell "doesn't exist"
	/// apart from network or permission failures.
	pub async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<Option<T>> {
		let (status, body) = self.fetch(path).await?;
		match status {
			200..=299 => from_str(&body)
				.map(Some)
				.with_context(|| format!("{} returned an unexpected response for {path}", self.host)),
			404 => Ok(None),
			401 | 403 => Err(anyhow!(
				"{} denied the request ({}). For private repos, add a token under [hosts.\"{}\"] in the config.",
				self.host,
				error_message(status, &body),
				self.host
			)),
			_ => Err(anyhow!("Request to {} failed: {}", self.host, error_message(status, &body))),
		}
	}

	/// GETs `path` and returns only the HTTP status, for probing which API a host speaks.
	pub async fn status(&self, path: &str) -> Result<u16> {
		self.fetch(path).await.map(|(status, _)| status)
	}
}

/// Pulls a readable message out of an error response: the JSON `message` or `error` field most
/// forges send, or the status code alone.
fn error_message(status: u16, body: &str) -> String {
	from_str::<Value>(body)
		.ok()
		.and_then(|v| ["message", "error"].iter().find_map(|k| v.get(k).and_then(Value::as_str).map(str::to_string)))
		.unwrap_or_else(|| format!("HTTP {status}"))
}

/// octocrab displays some transport errors as just "GitHub"; prefer the underlying message.
pub fn describe(e: &OctocrabError) -> String {
	match e {
		OctocrabError::GitHub { source, .. } => source.message.clone(),
		other => other.to_string(),
	}
}

/// Serves canned responses on a local port for tests: `respond` maps a request path to a status and
/// JSON body. Returns the server's base URL.
#[cfg(test)]
pub fn serve(respond: impl Fn(&str) -> (u16, String) + Send + 'static) -> String {
	serve_with_headers(move |path| {
		let (status, body) = respond(path);
		(status, "", body)
	})
}

/// Like `serve`, with extra header lines, each ending in `\r\n`, between the status and the body.
#[cfg(test)]
pub fn serve_with_headers(respond: impl Fn(&str) -> (u16, &'static str, String) + Send + 'static) -> String {
	use std::{
		io::{Read as _, Write as _},
		net::TcpListener,
		thread,
	};

	let listener = TcpListener::bind("127.0.0.1:0").unwrap();
	let url = format!("http://{}", listener.local_addr().unwrap());
	thread::spawn(move || {
		for stream in listener.incoming() {
			let mut stream = stream.unwrap();
			let mut buf = [0; 4096];
			let n = stream.read(&mut buf).unwrap();
			let request = String::from_utf8_lossy(&buf[..n]);
			let (status, headers, body) = respond(request.split_whitespace().nth(1).unwrap_or_default());
			let response = format!(
				"HTTP/1.1 {status} Status\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{headers}Connection: close\r\n\r\n{body}",
				body.len()
			);
			stream.write_all(response.as_bytes()).unwrap();
		}
	});
	url
}

#[cfg(test)]
mod tests {
	use std::net::TcpListener;

	use tokio::time;

	use super::*;

	#[test]
	fn error_message_prefers_json_message() {
		assert_eq!(error_message(401, r#"{"message":"401 Unauthorized"}"#), "401 Unauthorized");
	}

	#[test]
	fn error_message_falls_back_to_error_field() {
		assert_eq!(error_message(401, r#"{"error":"invalid_token"}"#), "invalid_token");
	}

	#[test]
	fn error_message_uses_status_for_non_json() {
		assert_eq!(error_message(502, "<html>Bad Gateway</html>"), "HTTP 502");
	}

	#[tokio::test]
	async fn a_server_that_never_answers_is_an_error() {
		let listener = TcpListener::bind("127.0.0.1:0").unwrap();
		let url = format!("http://{}", listener.local_addr().unwrap());
		let http = Http::for_test("silent.example", &url);
		let answer = time::timeout(Duration::from_secs(10), http.status("/")).await;
		assert!(answer.expect("gives up by itself").is_err());
	}
}
