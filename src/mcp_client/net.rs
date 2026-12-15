//! The one way Naru sends an HTTP request to an MCP server or to one of its
//! OAuth endpoints (the specification, 3.13): only to `https` or to this
//! computer, and a redirect is never followed.

use super::{
    model::{is_loopback_host, secure_url, HTTPS_REQUIRED},
    Failure, FailureKind,
};
use reqwest::{
    blocking::{Client, RequestBuilder, Response},
    redirect::Policy,
    Method,
};
use std::{
    io::Read,
    sync::OnceLock,
    time::{Duration, Instant},
};
use url::Url;

pub(super) const REDIRECT_REFUSED: &str =
    "MCP·OAuth 주소의 리디렉션은 따라가지 않습니다. 최종 HTTPS 주소를 쓰세요.";
pub(super) const UNREACHABLE: &str = "MCP 서버에 연결할 수 없습니다.";
const CLIENT_FAILED: &str = "네트워크 작업을 시작하지 못했습니다.";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub(super) const USER_AGENT: &str = concat!("naru-browser-mcp/", env!("CARGO_PKG_VERSION"));

/// The HTTP clients of the MCP client, made on first use and shared by
/// every connection.
#[derive(Default)]
pub(super) struct Net {
    /// For this computer: never through a proxy.
    direct: OnceLock<Option<Client>>,
    proxied: OnceLock<Option<Client>>,
}

impl Net {
    fn client(&self, url: &Url) -> Result<&Client, Failure> {
        let direct = url.host_str().is_some_and(is_loopback_host);
        let slot = if direct { &self.direct } else { &self.proxied };
        slot.get_or_init(|| {
            let mut builder = Client::builder()
                .redirect(Policy::none())
                .connect_timeout(CONNECT_TIMEOUT)
                .user_agent(USER_AGENT);
            if direct {
                builder = builder.no_proxy();
            }
            builder.build().ok()
        })
        .as_ref()
        .ok_or_else(|| Failure::other(CLIENT_FAILED))
    }

    /// A request to `url` that ends, body included, within `timeout`.
    pub(super) fn request(
        &self,
        method: Method,
        url: &Url,
        timeout: Duration,
    ) -> Result<RequestBuilder, Failure> {
        if !secure_url(url) {
            return Err(Failure::other(HTTPS_REQUIRED));
        }
        if timeout.is_zero() {
            return Err(Failure::timeout());
        }
        Ok(self
            .client(url)?
            .request(method, url.clone())
            .timeout(timeout))
    }

    /// Sends the request. The text of a failure never comes from the error
    /// itself: that names the address, and the address may hold a key.
    pub(super) fn send(&self, request: RequestBuilder) -> Result<Response, Failure> {
        let response = request.send().map_err(|error| {
            if error.is_timeout() {
                Failure::timeout()
            } else {
                Failure::new(FailureKind::Network, UNREACHABLE)
            }
        })?;
        if response.status().is_redirection() {
            return Err(Failure::other(REDIRECT_REFUSED));
        }
        Ok(response)
    }
}

/// What a body that could not be read to its end is.
pub(super) enum BodyFault {
    TooLarge,
    Timeout,
    Broken,
}

/// At most `limit` bytes of a body; more is [`BodyFault::TooLarge`].
pub(super) fn read_body(
    response: &mut Response,
    limit: usize,
    deadline: Instant,
) -> Result<Vec<u8>, BodyFault> {
    let mut body = Vec::new();
    match response.take(limit as u64 + 1).read_to_end(&mut body) {
        Ok(_) if body.len() > limit => Err(BodyFault::TooLarge),
        Ok(_) => Ok(body),
        Err(_) if Instant::now() >= deadline => Err(BodyFault::Timeout),
        Err(_) => Err(BodyFault::Broken),
    }
}

/// The start of a body, for the text of an error: read as far as `limit`
/// bytes, whatever happens after.
pub(super) fn read_prefix(response: &mut Response, limit: usize) -> String {
    let mut body = Vec::new();
    let _ = response.take(limit as u64).read_to_end(&mut body);
    String::from_utf8_lossy(&body).into_owned()
}
