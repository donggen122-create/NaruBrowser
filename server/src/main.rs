mod api;
mod state;
mod store;
pub mod tls;

use std::{
    env, io,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use hyper::{server::conn::http1, service::service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::{
    net::TcpListener,
    sync::{OwnedSemaphorePermit, Semaphore},
    time::timeout,
};

use api::App;
use store::Store;

pub(crate) const CONNECTION_LIMIT: usize = 32;

#[tokio::main]
async fn main() -> io::Result<()> {
    #[cfg(windows)]
    {
        let allow_insecure_dev = env::args().any(|a| a == "--allow-insecure-filesystem-for-dev")
            || env::var("NARU_SERVER_ALLOW_INSECURE_FILESYSTEM_FOR_DEV")
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false);
        if allow_insecure_dev {
            tls::set_allow_insecure_dev_fs(true);
            eprintln!(
                "WARNING: Running with --allow-insecure-filesystem-for-dev (NTFS DACL checks bypassed for dev)"
            );
        }
    }
    let config = Config::from_env()?;
    let listener = TcpListener::bind(config.bind).await?;
    let local = listener.local_addr()?;
    let bootstrap = optional_env("NARU_SERVER_BOOTSTRAP_SECRET")?;
    let app = Arc::new(App::new(
        Store::open(&config.data_dir, bootstrap.as_deref())?,
        local,
        config.host,
    ));
    eprintln!("naru-server listening on {local}");
    serve(listener, app, None).await
}

pub(crate) async fn serve(
    listener: TcpListener,
    app: Arc<App>,
    mut shutdown: Option<tokio::sync::oneshot::Receiver<()>>,
) -> io::Result<()> {
    let connections = Arc::new(Semaphore::new(CONNECTION_LIMIT));
    let draining = Arc::new(Semaphore::new(CONNECTION_LIMIT * 2));
    loop {
        // Keep excess connections in the OS backlog when both pools are full. A newly
        // available service slot can accept immediately even if every rejection peer stalls.
        let admission = tokio::select! {
            biased;
            _ = async {
                if let Some(rx) = shutdown.as_mut() {
                    let _ = rx.await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                break Ok(());
            }
            slot = connections.clone().acquire_owned() => Admission::Serve(slot.expect("open semaphore")),
            slot = draining.clone().acquire_owned() => Admission::Reject(slot.expect("open semaphore")),
        };
        let (stream, peer_addr) = tokio::select! {
            biased;
            _ = async {
                if let Some(rx) = shutdown.as_mut() {
                    let _ = rx.await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                break Ok(());
            }
            res = listener.accept() => res?,
        };
        let permit = match admission {
            Admission::Serve(permit) => permit,
            Admission::Reject(drain) => match connections.clone().try_acquire_owned() {
                Ok(permit) => permit,
                Err(_) => {
                    reject_overload(stream, drain);
                    continue;
                }
            },
        };
        let app = app.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let service = service_fn(move |mut request| {
                request.extensions_mut().insert(peer_addr);
                api::respond(app.clone(), request)
            });
            let connection = http1::Builder::new()
                .keep_alive(false)
                .max_headers(32)
                .max_buf_size(16_384)
                .timer(TokioTimer::new())
                .header_read_timeout(Duration::from_secs(5))
                .serve_connection(TokioIo::new(stream), service);

            let initial_epoch = tls::global_revocation_registry().epoch();
            let mut conn = std::pin::pin!(connection);
            let mut interval = tokio::time::interval(Duration::from_millis(100));
            let mut shutting_down = false;

            let _ = timeout(Duration::from_secs(15), async {
                loop {
                    tokio::select! {
                        res = &mut conn => {
                            let _ = res;
                            break;
                        }
                        _ = interval.tick() => {
                            if !shutting_down && tls::global_revocation_registry().epoch() != initial_epoch {
                                conn.as_mut().graceful_shutdown();
                                shutting_down = true;
                            }
                        }
                    }
                }
            })
            .await;
        });
    }
}

pub(crate) enum Admission {
    Serve(OwnedSemaphorePermit),
    Reject(OwnedSemaphorePermit),
}

/// Accepted sockets are nonblocking. The small fixed response fits the initial TCP send buffer.
/// The accept loop never waits for an overloaded peer to read or finish its headers.
pub(crate) fn reject_overload(stream: tokio::net::TcpStream, drain: OwnedSemaphorePermit) {
    use std::io::Write;
    const RESPONSE: &[u8] = b"HTTP/1.1 503 Service Unavailable\r\nConnection: close\r\nRetry-After: 1\r\nCache-Control: private, no-store\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\nContent-Type: application/json\r\nContent-Length: 29\r\n\r\n{\"error\":\"server_overloaded\"}";
    let Ok(mut socket) = stream.into_std() else {
        return;
    };
    if socket.write_all(RESPONSE).is_err() || socket.shutdown(std::net::Shutdown::Write).is_err() {
        return;
    }
    // Windows sends RST when a socket with unread request data is dropped. After sending FIN,
    // let the requester read its 503 and close. Bound both the number and lifetime of drains.
    tokio::spawn(async move {
        let _permit = drain;
        if let Ok(stream) = tokio::net::TcpStream::from_std(socket) {
            let _ = timeout(Duration::from_millis(250), async {
                let mut buf = [0u8; 2048];
                for _ in 0..32 {
                    stream.readable().await?;
                    match stream.try_read(&mut buf) {
                        Ok(0) => break,
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                        Err(e) => return Err(e),
                        Ok(_) => {}
                    }
                }
                Ok::<_, io::Error>(())
            })
            .await;
        }
    });
}

struct Config {
    bind: SocketAddr,
    data_dir: PathBuf,
    host: Option<String>,
}

impl Config {
    fn from_env() -> io::Result<Self> {
        let bind = optional_env("NARU_SERVER_BIND")?
            .unwrap_or_else(|| "127.0.0.1:48730".to_owned())
            .parse()
            .map_err(|_| invalid_config("NARU_SERVER_BIND must be an IP socket address"))?;
        let host = optional_env("NARU_SERVER_HOST")?;
        let plaintext = optional_env("NARU_SERVER_ALLOW_PLAINTEXT_REMOTE")?;
        validate_listener(bind, host.as_deref(), plaintext.as_deref())?;
        let data_dir = match env::var_os("NARU_SERVER_DATA_DIR") {
            Some(path) => PathBuf::from(path),
            None => default_data_directory()?,
        };
        if data_dir.as_os_str().is_empty() {
            return Err(invalid_config("NARU_SERVER_DATA_DIR is empty"));
        }
        Ok(Self {
            bind,
            data_dir,
            host,
        })
    }
}

#[cfg(not(windows))]
fn default_data_directory() -> io::Result<PathBuf> {
    Ok(Path::new(env!("CARGO_MANIFEST_DIR")).join("data"))
}
#[cfg(windows)]
fn default_data_directory() -> io::Result<PathBuf> {
    let local = env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or_else(|| {
            invalid_config("set NARU_SERVER_DATA_DIR to a private data directory on NTFS")
        })?;
    let current = env::current_dir()?;
    choose_data_directory(
        local.join("NaruBrowser/BetaServer/data"),
        &[
            current.join("server/data"),
            current.join("data"),
            Path::new(env!("CARGO_MANIFEST_DIR")).join("data"),
        ],
    )
}

#[cfg(windows)]
fn choose_data_directory(default: PathBuf, previous: &[PathBuf]) -> io::Result<PathBuf> {
    fn contains_data(dir: &Path, names: &[&str]) -> io::Result<bool> {
        for name in names {
            match dir.join(name).symlink_metadata() {
                Ok(_) => return Ok(true),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        Ok(false)
    }
    if !contains_data(&default, &["store.sqlite3", "state.json"])? {
        for path in previous {
            if path != &default
                && contains_data(
                    path,
                    &[
                        "store.sqlite3",
                        "state.json",
                        "state.lock",
                        "state.pending",
                        "store.initializing",
                        "store.sqlite3-wal",
                    ],
                )?
            {
                return Err(io::Error::new(io::ErrorKind::InvalidInput,
                    format!("existing server data at {}: set NARU_SERVER_DATA_DIR to its protected NTFS location",path.display())));
            }
        }
    }
    Ok(default)
}

fn validate_listener(
    bind: SocketAddr,
    host: Option<&str>,
    plaintext: Option<&str>,
) -> io::Result<()> {
    if host.is_some_and(|value| {
        value.contains('@') || value.parse::<hyper::http::uri::Authority>().is_err()
    }) {
        return Err(invalid_config("NARU_SERVER_HOST must be a host authority"));
    }
    if !bind.ip().is_loopback() && (plaintext != Some("1") || host.is_none()) {
        return Err(invalid_config(
            "non-loopback bind requires NARU_SERVER_ALLOW_PLAINTEXT_REMOTE=1 and NARU_SERVER_HOST",
        ));
    }
    Ok(())
}

fn optional_env(name: &str) -> io::Result<Option<String>> {
    match env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(env::VarError::NotUnicode(_)) => Err(invalid_config("invalid environment encoding")),
    }
}

fn invalid_config(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

#[cfg(test)]
#[test]
fn non_loopback_requires_explicit_plaintext_and_host() {
    let remote = "0.0.0.0:48730".parse().unwrap();
    assert!(validate_listener(remote, None, None).is_err());
    assert!(validate_listener(remote, Some("naru.test"), None).is_err());
    assert!(validate_listener(remote, None, Some("1")).is_err());
    assert!(validate_listener(remote, Some("x@naru.test"), Some("1")).is_err());
    assert!(validate_listener(remote, Some("naru.test"), Some("1")).is_ok());
}

#[cfg(windows)]
#[test]
fn default_directory_requires_explicit_choice_for_preexisting_data() {
    let root = store::test_data_dir();
    let previous = root.join("old");
    let default = root.join("new");
    std::fs::create_dir_all(&previous).unwrap();
    assert_eq!(
        choose_data_directory(default.clone(), std::slice::from_ref(&previous)).unwrap(),
        default
    );
    std::fs::write(previous.join("state.lock"), []).unwrap();
    let err = choose_data_directory(default.clone(), std::slice::from_ref(&previous)).unwrap_err();
    assert!(err.to_string().contains("NARU_SERVER_DATA_DIR"));
    assert!(!default.exists());
    std::fs::create_dir_all(&default).unwrap();
    std::fs::write(default.join("store.sqlite3"), b"fixture").unwrap();
    assert_eq!(
        choose_data_directory(default.clone(), &[previous]).unwrap(),
        default
    );
}
