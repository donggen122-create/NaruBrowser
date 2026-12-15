//! The requests of `webfetch` (docs/CEF_R12_TOOLS.md, 2.1): a hop at a time,
//! each checked on its own, each made only to the addresses that were
//! checked, and none that can outlive the stop of the run.
//!
//! Every wait on the network happens on a helper thread. The caller waits
//! for it in short steps and watches the cancel token, so a stop of the run
//! ends the call at once; a helper that is left behind is told to stop and
//! ends at the deadline it was given at the latest.

use super::addr::{self, Target};
use super::MAX_BODY_BYTES;
use crate::agent_rt::clock::CancelToken;
use crate::agent_rt::gate::UserGate;
use crate::agent_rt::permission::PermissionRequest;
use reqwest::{
    blocking::Client,
    header::{ACCEPT, CONTENT_ENCODING, CONTENT_TYPE, LOCATION},
    redirect::Policy,
};
use std::io::Read;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use url::Url;

/// Redirects that are followed.
pub const MAX_REDIRECTS: usize = 5;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How often a caller that waits looks at the cancel token.
const POLL: Duration = Duration::from_millis(50);
/// How long past its deadline a helper is waited for before it is given up.
const GRACE: Duration = Duration::from_millis(1_500);
const READ_CHUNK: usize = 16 * 1024;
/// The stack of the thread that converts a page: the converter recurses as
/// deep as the page nests, which it limits itself.
const CONVERT_STACK: usize = 8 * 1024 * 1024;
pub const USER_AGENT: &str = concat!("NaruBrowser-WebFetch/", env!("CARGO_PKG_VERSION"));
const ACCEPT_VALUE: &str = "text/html,application/xhtml+xml,text/markdown;q=0.9,text/plain;q=0.8,\
     application/json;q=0.7,*/*;q=0.1";

/// How a host name is turned into addresses: the system by default, a fixed
/// table in a test.
pub type Resolver = Arc<dyn Fn(&str, u16) -> std::io::Result<Vec<SocketAddr>> + Send + Sync>;

pub fn system_resolver() -> Resolver {
    Arc::new(|host, port| (host, port).to_socket_addrs().map(Iterator::collect))
}

#[derive(Clone)]
pub struct Settings {
    /// A loopback address is allowed: a test that talks to a server of its
    /// own. `false` for the tool a session has.
    pub allow_loopback: bool,
    pub resolver: Resolver,
}

/// Why a fetch did not give a page.
#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    /// The run was stopped.
    Aborted,
    /// The time of the call ran out.
    TimedOut,
    /// The server answered with a status that is no page.
    Status { status: u16, final_url: String },
    /// Said to the model as it is.
    Text(String),
}

impl Failure {
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text(text.into())
    }
}

pub struct Fetched {
    pub final_url: Url,
    pub status: u16,
    /// The `Content-Type` as the server wrote it.
    pub content_type: Option<String>,
    pub body: Vec<u8>,
    /// More than [`MAX_BODY_BYTES`] came; the rest was not read.
    pub truncated: bool,
}

enum HopResult {
    Redirect { location: String },
    Page(Fetched),
}

/// What one request needs, owned, because a thread runs it.
struct Hop {
    url: Url,
    /// The name and the addresses it is connected to.
    pin: Option<(String, Vec<SocketAddr>)>,
    deadline: Instant,
    stop: Arc<AtomicBool>,
}

/// Runs `work` on a thread of its own and waits for it in short steps. A
/// stop of the run or the end of the deadline (with a short grace) gives the
/// thread up: `stop` is set, and nothing waits for it.
fn on_helper<T: Send + 'static>(
    cancel: &CancelToken,
    stop: &Arc<AtomicBool>,
    deadline: Instant,
    stack: Option<usize>,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, Failure> {
    let (sender, receiver) = mpsc::channel();
    let mut builder = std::thread::Builder::new().name("webfetch".into());
    if let Some(stack) = stack {
        builder = builder.stack_size(stack);
    }
    builder
        .spawn(move || {
            let _ = sender.send(work());
        })
        .map_err(|_| Failure::text("The fetch could not be started."))?;
    loop {
        match receiver.recv_timeout(POLL) {
            Ok(value) => return Ok(value),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if cancel.is_cancelled() {
                    stop.store(true, Ordering::Release);
                    return Err(Failure::Aborted);
                }
                if Instant::now() >= deadline + GRACE {
                    stop.store(true, Ordering::Release);
                    return Err(Failure::TimedOut);
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(Failure::text("The fetch ended without a result."));
            }
        }
    }
}

/// Runs `work` as [`on_helper`] does, for code that is not the network.
pub fn off_thread<T: Send + 'static>(
    cancel: &CancelToken,
    deadline: Instant,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, Failure> {
    on_helper(
        cancel,
        &Arc::new(AtomicBool::new(false)),
        deadline,
        Some(CONVERT_STACK),
        work,
    )
}

/// Reads the page at `url`, following redirects.
///
/// Every hop: the rules of the address, the names resolved once and every
/// address checked, the permission of the session for `network` access, and
/// then one `GET` that goes only to the checked addresses. `deadline` is for
/// the whole call; the time the user takes to answer a question is not
/// counted against it.
pub fn fetch(
    settings: &Settings,
    mut url: Url,
    mut deadline: Instant,
    gate: &dyn UserGate,
    cancel: &CancelToken,
) -> Result<Fetched, Failure> {
    let stop = Arc::new(AtomicBool::new(false));
    let mut redirects = 0;
    url.set_fragment(None);
    loop {
        if cancel.is_cancelled() {
            return Err(Failure::Aborted);
        }
        let (target, port) =
            addr::check_url(&url, settings.allow_loopback).map_err(Failure::text)?;
        // The session is asked before anything goes out: an address that is
        // refused is not even looked up.
        let permit = gate.permit(
            &PermissionRequest::Network { url: url.as_str() },
            Path::new(""),
        );
        // The wait for the user is not part of the time of the call.
        deadline += permit.waited;
        if let Some(refused) = permit.denied {
            return Err(Failure::text(refused));
        }
        if cancel.is_cancelled() {
            return Err(Failure::Aborted);
        }
        let pin = match target {
            Target::Ip(_) => None,
            Target::Name(host) => {
                let resolver = Arc::clone(&settings.resolver);
                let name = host.clone();
                let resolved =
                    on_helper(cancel, &stop, deadline, None, move || resolver(&name, port))?;
                let addresses =
                    resolved.map_err(|_| Failure::text("The host name could not be resolved."))?;
                let ips: Vec<IpAddr> = addresses.iter().map(SocketAddr::ip).collect();
                addr::check_resolved(&ips, settings.allow_loopback).map_err(Failure::text)?;
                Some((host, addresses))
            }
        };
        let hop = Hop {
            url: url.clone(),
            pin,
            deadline,
            stop: Arc::clone(&stop),
        };
        match on_helper(cancel, &stop, deadline, None, move || run_hop(hop))?? {
            HopResult::Page(page) => return Ok(page),
            HopResult::Redirect { location } => {
                if redirects >= MAX_REDIRECTS {
                    return Err(Failure::text(format!(
                        "The page redirected more than {MAX_REDIRECTS} times."
                    )));
                }
                let mut next = url.join(location.trim()).map_err(|_| {
                    Failure::text("The page redirected to an address that is not valid.")
                })?;
                addr::check_redirect(&url, &next).map_err(Failure::text)?;
                next.set_fragment(None);
                url = next;
                redirects += 1;
            }
        }
    }
}

/// One request and, unless it is a redirect, its body. Runs on a helper
/// thread.
fn run_hop(hop: Hop) -> Result<HopResult, Failure> {
    let remaining = hop.deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(Failure::TimedOut);
    }
    // Never through a proxy: a proxy would look the name up again by
    // itself, and the addresses that were checked would count for nothing.
    let mut builder = Client::builder()
        .redirect(Policy::none())
        .user_agent(USER_AGENT)
        .connect_timeout(remaining.min(CONNECT_TIMEOUT))
        .timeout(remaining)
        .no_proxy();
    if let Some((host, addresses)) = &hop.pin {
        // The name is not looked up again: the connection goes to the
        // addresses that were checked.
        builder = builder.resolve_to_addrs(host, addresses);
    }
    let client = builder
        .build()
        .map_err(|_| Failure::text("The network client could not be made."))?;
    // No cookie, no credential and no `Referer` are sent: the client has no
    // cookie store and adds nothing but these headers.
    let mut response = client
        .get(hop.url.clone())
        .header(ACCEPT, ACCEPT_VALUE)
        .send()
        .map_err(|error| {
            if error.is_timeout() {
                Failure::TimedOut
            } else if error.is_connect() {
                Failure::text("The server could not be reached.")
            } else {
                Failure::text("The request failed.")
            }
        })?;
    let status = response.status();
    if matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
        if let Some(location) = response
            .headers()
            .get(LOCATION)
            .and_then(|value| value.to_str().ok())
        {
            return Ok(HopResult::Redirect {
                location: location.to_owned(),
            });
        }
    }
    if response
        .headers()
        .get(CONTENT_ENCODING)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|encoding| !encoding.trim().eq_ignore_ascii_case("identity"))
    {
        return Err(Failure::text(
            "The server sent an encoded body that cannot be read.",
        ));
    }
    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    if status.as_u16() >= 400 {
        return Err(Failure::Status {
            status: status.as_u16(),
            final_url: hop.url.to_string(),
        });
    }
    // The length the server announces is not believed: the bytes that come
    // are counted.
    let mut body = Vec::new();
    let mut chunk = vec![0u8; READ_CHUNK];
    let mut truncated = false;
    loop {
        if hop.stop.load(Ordering::Acquire) {
            return Err(Failure::Aborted);
        }
        if Instant::now() >= hop.deadline {
            return Err(Failure::TimedOut);
        }
        match response.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => {
                let room = MAX_BODY_BYTES - body.len();
                if count > room {
                    body.extend_from_slice(&chunk[..room]);
                    truncated = true;
                    break;
                }
                body.extend_from_slice(&chunk[..count]);
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) if Instant::now() >= hop.deadline => return Err(Failure::TimedOut),
            Err(_) => {
                return Err(Failure::text(
                    "The connection broke while the page was read.",
                ))
            }
        }
    }
    Ok(HopResult::Page(Fetched {
        final_url: hop.url,
        status: status.as_u16(),
        content_type,
        body,
        truncated,
    }))
}
