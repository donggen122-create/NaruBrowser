//! Restartable downloads the user started on purpose, kept by Windows BITS.
//!
//! User story: the user starts a large file download in Naru and closes the
//! browser (or the PC sleeps). The partial file is not thrown away; the next
//! time Naru runs, the download picks up where it stopped. Windows keeps the
//! transfer for the user in its per-user Background Intelligent Transfer
//! Service, so this module is only the native transport: it creates, resumes,
//! pauses, reads, cancels and finalizes *one Naru job at a time, by its id*.
//!
//! What it deliberately does not do: list jobs, touch jobs of other programs
//! or other Naru profiles, take paths or file names from the page or the GUI,
//! hand credentials to BITS, upload, run notification command lines, or keep
//! a listener alive. The host records each job and drives it explicitly.
//!
//! Flow for the host (each call on a worker thread of its own):
//!
//! ```text
//! let com   = ComApartment::enter()?;                       // per thread
//! let bits  = BitsDownloads::connect(&com)?;
//! let scope = DownloadScope::new(key, profile_root, staging_dir)?;
//! let made  = bits.create(&scope, url)?;    // suspended; nothing transfers
//! /* host writes made.id into its download record, then: */
//! bits.resume(&scope, made.id)?;            // or bits.cancel(..) when recording failed
//! bits.query(&scope, id)? / pause / cancel
//! bits.finalize(&scope, id)?                // once state is Transferred
//! ```
//!
//! Every operation on an existing id first proves the job is Naru's job for
//! this profile: download type, exact title, exact profile tag, exactly one
//! file whose local name is the staging file derived from the id. Anything
//! else reads as `NotFound`, so a foreign job is neither touched nor revealed.

mod export;
pub mod store;

use std::ffi::OsStr;
use std::fs;
use std::marker::PhantomData;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::path::{Component, Path, PathBuf, Prefix};

use url::{Host, Url};
use windows::core::{Interface, GUID, HRESULT, HSTRING, IUnknown, PWSTR};
use windows::Win32::Foundation::{E_ACCESSDENIED, RPC_E_CHANGED_MODE};
use windows::Win32::Networking::BackgroundIntelligentTransferService::{
    BackgroundCopyManager, IBackgroundCopyFile, IBackgroundCopyJob, IBackgroundCopyJob4,
    IBackgroundCopyJobHttpOptions, IBackgroundCopyManager, BG_ERROR_CONTEXT,
    BG_ERROR_CONTEXT_GENERAL_TRANSPORT, BG_ERROR_CONTEXT_LOCAL_FILE, BG_ERROR_CONTEXT_NONE,
    BG_ERROR_CONTEXT_REMOTE_APPLICATION, BG_ERROR_CONTEXT_REMOTE_FILE,
    BG_E_INSUFFICIENT_RANGE_SUPPORT, BG_E_INVALID_STATE, BG_E_MISSING_FILE_SIZE,
    BG_E_NETWORK_DISCONNECTED, BG_E_NOT_FOUND, BG_HTTP_REDIRECT_POLICY_DISALLOW,
    BG_JOB_DISABLE_BRANCH_CACHE, BG_JOB_PRIORITY_FOREGROUND, BG_JOB_PROGRESS, BG_JOB_STATE,
    BG_JOB_STATE_ACKNOWLEDGED, BG_JOB_STATE_CANCELLED, BG_JOB_STATE_CONNECTING,
    BG_JOB_STATE_ERROR, BG_JOB_STATE_QUEUED, BG_JOB_STATE_SUSPENDED,
    BG_JOB_STATE_TRANSFERRED, BG_JOB_STATE_TRANSFERRING, BG_JOB_STATE_TRANSIENT_ERROR,
    BG_JOB_TYPE_DOWNLOAD, BG_NOTIFY_DISABLE, BG_SSL_ENABLE_CRL_CHECK,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoSetProxyBlanket, CoTaskMemFree, CoUninitialize,
    CLSCTX_LOCAL_SERVER, COINIT_MULTITHREADED, COLE_DEFAULT_PRINCIPAL, EOAC_NONE,
    RPC_C_AUTHN_LEVEL_PKT_PRIVACY, RPC_C_IMP_LEVEL_IMPERSONATE,
};

/// Title of every Naru job. Checked exactly before any operation.
const JOB_TITLE: &str = "Naru download";
/// Description prefix; the profile key follows it.
const JOB_TAG_PREFIX: &str = "naru-durable-download/v1;profile=";
/// Longest address handed to BITS (its own limit is 2,200 characters).
const MAX_URL_LEN: usize = 2048;
/// Local names stay inside MAX_PATH; BITS does not promise more.
const MAX_LOCAL_PATH_UNITS: usize = 259;
/// `BG_SIZE_UNKNOWN`: total not known yet.
const SIZE_UNKNOWN: u64 = u64::MAX;
/// `RPC_C_AUTHN_DEFAULT` / `RPC_C_AUTHZ_DEFAULT`.
const RPC_DEFAULT: u32 = 0xFFFF_FFFF;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// Bounded failure kinds. They carry no address, path, header, BITS message
/// or raw HRESULT, so they are safe to log and show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DurableDownloadError {
    /// The profile key is not 8–64 lower-case hex characters.
    InvalidScope,
    /// Not a public `https` address (or credentials, fragment, other scheme…).
    InvalidUrl,
    /// The staging folder is not a plain local folder under the profile.
    UnsafeStaging,
    /// COM or the BITS service could not be reached on this thread.
    Unavailable,
    /// No such job for this profile (also: a job that is not Naru's).
    NotFound,
    /// The job is in a state where this operation does not apply.
    WrongState,
    /// A redirect led outside the address policy; the job was stopped.
    RedirectRejected,
    /// BITS refused the operation for another reason.
    Failed,
}

impl std::fmt::Display for DurableDownloadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidScope => "invalid download profile scope",
            Self::InvalidUrl => "download address is not allowed",
            Self::UnsafeStaging => "download folder is not a plain local folder",
            Self::Unavailable => "Windows background transfer is unavailable",
            Self::NotFound => "download not found",
            Self::WrongState => "download is not in a state for this action",
            Self::RedirectRejected => "download was redirected to a disallowed address",
            Self::Failed => "Windows background transfer refused the action",
        })
    }
}

impl std::error::Error for DurableDownloadError {}

/// Why a transfer stopped or is retrying. Bounded and non-sensitive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DownloadFailure {
    /// The server answered with this HTTP status.
    HttpStatus(u16),
    /// The server does not support range requests, so BITS cannot resume.
    RangeUnsupported,
    /// The server sent no file size, so BITS cannot resume.
    SizeUnknown,
    /// Network or transport problem.
    Network,
    /// Writing the local file failed.
    LocalFile,
    /// The remote side failed in another way.
    Server,
    /// A redirect led outside the address policy.
    RedirectRejected,
    Other,
}

/// Ordinary download states as the host shows them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DownloadState {
    Queued,
    Connecting,
    Transferring,
    /// Suspended: newly created, paused by the user, or stopped by policy.
    Paused,
    /// BITS will retry by itself after its retry delay.
    Retrying(DownloadFailure),
    /// Stopped; `resume` retries, `cancel` discards.
    Failed(DownloadFailure),
    /// All bytes are here; `finalize` commits the file.
    Transferred,
    Finalized,
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DownloadStatus {
    pub state: DownloadState,
    /// `None` until the server reported the size.
    pub bytes_total: Option<u64>,
    pub bytes_transferred: u64,
}

/// BITS job id as the host stores it: 32 lower-case hex characters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DurableJobId(u128);

impl DurableJobId {
    pub fn parse(text: &str) -> Option<Self> {
        if text.len() != 32 || !text.bytes().all(is_lower_hex) {
            return None;
        }
        let value = u128::from_str_radix(text, 16).ok()?;
        (value != 0).then_some(Self(value))
    }

    pub fn to_hex(self) -> String {
        format!("{:032x}", self.0)
    }

    fn guid(self) -> GUID {
        GUID::from_u128(self.0)
    }

    /// The staging file name: ASCII only, derived from the id alone.
    fn staging_leaf(self) -> String {
        format!("naru-{}.download", self.to_hex())
    }
}

/// A freshly created, still suspended job. Record `id`, then `resume`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreatedDownload {
    pub id: DurableJobId,
    /// Where BITS will place the finished file (inside the staging folder).
    pub staged_file: PathBuf,
}

/// A committed download: the plain file now at `file`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FinalizedDownload {
    pub file: PathBuf,
    pub bytes: u64,
}

/// Binds jobs to one Naru profile and its native staging folder.
///
/// Both paths must come from the host's own profile layout, never from the
/// page, the GUI or IPC input.
#[derive(Clone, Debug)]
pub struct DownloadScope {
    profile_key: String,
    profile_root: PathBuf,
    staging_dir: PathBuf,
}

impl DownloadScope {
    /// `profile_key`: the profile's lower-case hex id (8–64 characters).
    /// `profile_root`: the existing profile folder (absolute, local disk).
    /// `staging_dir`: an existing folder strictly below `profile_root`.
    pub fn new(
        profile_key: &str,
        profile_root: &Path,
        staging_dir: &Path,
    ) -> Result<Self, DurableDownloadError> {
        check_profile_key(profile_key)?;
        staging_below_root(profile_root, staging_dir)?;
        let scope = Self {
            profile_key: profile_key.to_owned(),
            profile_root: profile_root.to_owned(),
            staging_dir: staging_dir.to_owned(),
        };
        scope.verify_staging()?;
        Ok(scope)
    }

    fn tag(&self) -> String {
        format!("{JOB_TAG_PREFIX}{}", self.profile_key)
    }

    pub fn staged_file(&self, id: DurableJobId) -> PathBuf {
        self.staging_dir.join(id.staging_leaf())
    }

    /// Profile root and every folder down to the staging folder are plain
    /// folders, not junctions, links or other reparse points. Folders above
    /// the profile root are the host's business (the work tree itself may
    /// sit behind a junction).
    fn verify_staging(&self) -> Result<(), DurableDownloadError> {
        let relative = staging_below_root(&self.profile_root, &self.staging_dir)?;
        let mut current = self.profile_root.clone();
        plain_dir(&current)?;
        for part in relative.components() {
            current.push(part);
            plain_dir(&current)?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// COM apartment and BITS connection
// ---------------------------------------------------------------------------

/// COM on the current thread for as long as this value lives.
///
/// Enters the multithreaded apartment and leaves it on drop when this call
/// entered it. On a thread that already lives in a single-threaded
/// apartment the existing apartment is used and left alone. Not `Send`:
/// create and drop it on the same worker thread.
pub struct ComApartment {
    entered: bool,
    _thread_bound: PhantomData<*const ()>,
}

impl ComApartment {
    pub fn enter() -> Result<Self, DurableDownloadError> {
        // SAFETY: plain per-thread initialization; balanced in `Drop` only
        // when it succeeded (S_OK or S_FALSE).
        let result = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if result.is_ok() {
            Ok(Self { entered: true, _thread_bound: PhantomData })
        } else if result == RPC_E_CHANGED_MODE {
            Ok(Self { entered: false, _thread_bound: PhantomData })
        } else {
            Err(DurableDownloadError::Unavailable)
        }
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.entered {
            // SAFETY: matches the successful `CoInitializeEx` on this thread
            // (the type is not `Send`), after every borrowed BITS proxy is
            // gone (`BitsDownloads` borrows this value).
            unsafe { CoUninitialize() };
        }
    }
}

/// The user's BITS queue, seen through Naru's narrow operations.
///
/// Borrows the [`ComApartment`] so every proxy is released before COM is
/// left; not `Send`, so it stays on the thread that made it.
pub struct BitsDownloads<'com> {
    manager: IBackgroundCopyManager,
    _apartment: PhantomData<&'com ComApartment>,
    _thread_bound: PhantomData<*const ()>,
}

impl<'com> BitsDownloads<'com> {
    pub fn connect(_apartment: &'com ComApartment) -> Result<Self, DurableDownloadError> {
        // SAFETY: COM is initialized on this thread for 'com.
        let manager: IBackgroundCopyManager =
            unsafe { CoCreateInstance(&BackgroundCopyManager, None, CLSCTX_LOCAL_SERVER) }
                .map_err(|_| DurableDownloadError::Unavailable)?;
        Ok(Self {
            manager: impersonating(manager)?,
            _apartment: PhantomData,
            _thread_bound: PhantomData,
        })
    }

    /// Creates a suspended HTTP(S) GET job for `url` into the scope's
    /// staging folder. Nothing transfers until [`Self::resume`]. If any step
    /// fails, the half-made job is cancelled again.
    pub fn create(
        &self,
        scope: &DownloadScope,
        url: &str,
    ) -> Result<CreatedDownload, DurableDownloadError> {
        let url = check_download_url(url)?;
        scope.verify_staging()?;

        let mut guid = GUID::zeroed();
        let mut job: Option<IBackgroundCopyJob> = None;
        // SAFETY: valid out pointers; the title lives across the call.
        unsafe {
            self.manager
                .CreateJob(&HSTRING::from(JOB_TITLE), BG_JOB_TYPE_DOWNLOAD, &mut guid, &mut job)
        }
        .map_err(|_| DurableDownloadError::Failed)?;
        let job = job.ok_or(DurableDownloadError::Failed)?;
        // From here on every early return cancels the half-made job. The
        // guard holds the same proxy pointer, so it shares the blanket.
        let pending = DiscardOnDrop(Some(job.clone()));
        let job = impersonating(job)?;

        let id = DurableJobId(guid.to_u128());
        if id.0 == 0 {
            return Err(DurableDownloadError::Failed);
        }
        let staged_file = scope.staged_file(id);
        if staged_file.as_os_str().encode_wide().count() > MAX_LOCAL_PATH_UNITS {
            return Err(DurableDownloadError::UnsafeStaging);
        }

        configure(&job, scope)?;
        // SAFETY: both strings live across the call.
        unsafe {
            job.AddFile(
                &HSTRING::from(url.as_str()),
                &HSTRING::from(staged_file.as_os_str()),
            )
        }
        .map_err(|_| DurableDownloadError::Failed)?;

        // The job is now complete and suspended; keep it.
        pending.keep();
        Ok(CreatedDownload { id, staged_file })
    }

    /// Starts or continues the transfer (also retries a failed one).
    /// Already running jobs are left as they are.
    pub fn resume(&self, scope: &DownloadScope, id: DurableJobId) -> Result<(), DurableDownloadError> {
        let owned = self.open_owned(scope, id)?;
        if !owned.remote_allowed() {
            owned.stop_quietly();
            return Err(DurableDownloadError::RedirectRejected);
        }
        match owned.state()? {
            BG_JOB_STATE_QUEUED | BG_JOB_STATE_CONNECTING | BG_JOB_STATE_TRANSFERRING => {
                return Ok(())
            }
            BG_JOB_STATE_SUSPENDED | BG_JOB_STATE_ERROR | BG_JOB_STATE_TRANSIENT_ERROR => {}
            _ => return Err(DurableDownloadError::WrongState),
        }
        scope.verify_staging()?;
        // SAFETY: owned, impersonating job proxy.
        unsafe { owned.job.Resume() }.map_err(|e| bits_error(&e))
    }

    /// Pauses the transfer; the partial file stays.
    pub fn pause(&self, scope: &DownloadScope, id: DurableJobId) -> Result<(), DurableDownloadError> {
        let owned = self.open_owned(scope, id)?;
        // SAFETY: owned, impersonating job proxy.
        unsafe { owned.job.Suspend() }.map_err(|e| bits_error(&e))
    }

    /// State and byte counts. Stops (pauses) the job if a redirect led
    /// outside the address policy and then reports it as failed.
    pub fn query(
        &self,
        scope: &DownloadScope,
        id: DurableJobId,
    ) -> Result<DownloadStatus, DurableDownloadError> {
        let owned = self.open_owned(scope, id)?;
        let mut progress = BG_JOB_PROGRESS::default();
        // SAFETY: valid out pointer.
        unsafe { owned.job.GetProgress(&mut progress) }.map_err(|e| bits_error(&e))?;
        let bytes_total = (progress.BytesTotal != SIZE_UNKNOWN).then_some(progress.BytesTotal);

        let state = if !owned.remote_allowed() {
            owned.stop_quietly();
            DownloadState::Failed(DownloadFailure::RedirectRejected)
        } else {
            match owned.state()? {
                BG_JOB_STATE_QUEUED => DownloadState::Queued,
                BG_JOB_STATE_CONNECTING => DownloadState::Connecting,
                BG_JOB_STATE_TRANSFERRING => DownloadState::Transferring,
                BG_JOB_STATE_SUSPENDED => DownloadState::Paused,
                BG_JOB_STATE_TRANSIENT_ERROR => DownloadState::Retrying(owned.failure()),
                BG_JOB_STATE_ERROR => DownloadState::Failed(owned.failure()),
                BG_JOB_STATE_TRANSFERRED => DownloadState::Transferred,
                BG_JOB_STATE_ACKNOWLEDGED => DownloadState::Finalized,
                BG_JOB_STATE_CANCELLED => DownloadState::Cancelled,
                _ => DownloadState::Failed(DownloadFailure::Other),
            }
        };
        Ok(DownloadStatus { state, bytes_total, bytes_transferred: progress.BytesTransferred })
    }

    /// Discards the job and its partial file.
    pub fn cancel(&self, scope: &DownloadScope, id: DurableJobId) -> Result<(), DurableDownloadError> {
        let owned = self.open_owned(scope, id)?;
        // SAFETY: owned, impersonating job proxy.
        unsafe { owned.job.Cancel() }.map_err(|e| bits_error(&e))
    }

    /// Commits a transferred job: BITS renames its temporary file to the
    /// staging file, which is then checked to be a plain file. The host
    /// moves it to its final place afterwards.
    pub fn finalize(
        &self,
        scope: &DownloadScope,
        id: DurableJobId,
    ) -> Result<FinalizedDownload, DurableDownloadError> {
        let owned = self.open_owned(scope, id)?;
        if owned.state()? != BG_JOB_STATE_TRANSFERRED {
            return Err(DurableDownloadError::WrongState);
        }
        if !owned.remote_allowed() {
            // Bytes from a disallowed place are not committed.
            // SAFETY: owned, impersonating job proxy.
            let _ = unsafe { owned.job.Cancel() };
            return Err(DurableDownloadError::RedirectRejected);
        }
        scope.verify_staging()?;
        // SAFETY: owned, impersonating job proxy.
        unsafe { owned.job.Complete() }.map_err(|e| bits_error(&e))?;

        let file = scope.staged_file(id);
        let metadata = match fs::symlink_metadata(&file) {
            Ok(meta) if meta.is_file() && !is_reparse(&meta) => meta,
            _ => {
                let _ = fs::remove_file(&file);
                return Err(DurableDownloadError::UnsafeStaging);
            }
        };
        let remote_url = owned.remote_url_string().unwrap_or_default();
        finalize_zone_identifier_or_remove(&file, &remote_url)?;
        Ok(FinalizedDownload { file, bytes: metadata.len() })
    }

    /// Looks the job up by id and proves it belongs to this scope.
    fn open_owned(&self, scope: &DownloadScope, id: DurableJobId) -> Result<OwnedJob, DurableDownloadError> {
        let guid = id.guid();
        // SAFETY: valid GUID pointer.
        let job = unsafe { self.manager.GetJob(&guid) }.map_err(|e| bits_error(&e))?;
        let job = impersonating(job)?;
        let foreign = DurableDownloadError::NotFound;

        // SAFETY: owned proxy; returned strings are freed by `take_wide`.
        unsafe {
            if job.GetType().map_err(|_| foreign)? != BG_JOB_TYPE_DOWNLOAD {
                return Err(foreign);
            }
            let title = take_wide(job.GetDisplayName().map_err(|_| foreign)?);
            if title != wide(JOB_TITLE) {
                return Err(foreign);
            }
            let tag = take_wide(job.GetDescription().map_err(|_| foreign)?);
            if tag != wide(&scope.tag()) {
                return Err(foreign);
            }
        }
        let file = single_file(&job).ok_or(foreign)?;
        // SAFETY: owned proxy; the string is freed by `take_wide`.
        let local = take_wide(unsafe { file.GetLocalName() }.map_err(|_| foreign)?);
        let expected: Vec<u16> = scope.staged_file(id).as_os_str().encode_wide().collect();
        if !same_path_text(&local, &expected) {
            return Err(foreign);
        }
        Ok(OwnedJob { job, file })
    }
}

// ---------------------------------------------------------------------------
// Job internals
// ---------------------------------------------------------------------------

/// A job proven to be ours, with its single file.
struct OwnedJob {
    job: IBackgroundCopyJob,
    file: IBackgroundCopyFile,
}

impl OwnedJob {
    fn state(&self) -> Result<BG_JOB_STATE, DurableDownloadError> {
        // SAFETY: owned proxy.
        unsafe { self.job.GetState() }.map_err(|e| bits_error(&e))
    }

    /// Also validate the saved job's remote name when reconnecting to it.
    fn remote_allowed(&self) -> bool {
        self.remote_url_string()
            .is_some_and(|text| check_download_url(&text).is_ok())
    }

    fn remote_url_string(&self) -> Option<String> {
        // SAFETY: owned proxy; the string is freed by `take_wide`.
        let remote = unsafe { self.file.GetRemoteName() }.ok()?;
        let remote = take_wide(remote);
        String::from_utf16(&remote).ok()
    }

    fn stop_quietly(&self) {
        // SAFETY: owned proxy; suspending a suspended job is harmless.
        let _ = unsafe { self.job.Suspend() };
    }

    fn failure(&self) -> DownloadFailure {
        // SAFETY: owned proxies and valid out pointers.
        unsafe {
            let Ok(error) = self.job.GetError() else {
                return DownloadFailure::Other;
            };
            let Ok(error) = impersonating(error) else {
                return DownloadFailure::Other;
            };
            let mut context = BG_ERROR_CONTEXT_NONE;
            let mut code = HRESULT(0);
            if error.GetError(&mut context, &mut code).is_err() {
                return DownloadFailure::Other;
            }
            classify_failure(context, code.0)
        }
    }
}

/// Cancels a half-made job unless `keep` was called, so a failed `create`
/// leaves nothing in the user's BITS queue.
struct DiscardOnDrop(Option<IBackgroundCopyJob>);

impl DiscardOnDrop {
    fn keep(mut self) {
        self.0 = None;
    }
}

impl Drop for DiscardOnDrop {
    fn drop(&mut self) {
        if let Some(job) = self.0.take() {
            // SAFETY: the job was created on this thread and is not shared.
            let _ = unsafe { job.Cancel() };
        }
    }
}

/// Strict per-job settings: title/tag, foreground priority, no
/// notifications or command lines, no peer/branch caching, CRL checks, no
/// ignored certificate errors, and no HTTP redirects.
/// Naru supplies neither HTTP credentials nor browser cookies to the job.
fn configure(job: &IBackgroundCopyJob, scope: &DownloadScope) -> Result<(), DurableDownloadError> {
    let failed = |_| DurableDownloadError::Failed;
    // SAFETY: impersonating proxies of our own suspended job.
    unsafe {
        job.SetDescription(&HSTRING::from(scope.tag())).map_err(failed)?;
        job.SetPriority(BG_JOB_PRIORITY_FOREGROUND).map_err(failed)?;
        job.SetNotifyFlags(BG_NOTIFY_DISABLE).map_err(failed)?;

        let job4 = impersonating(job.cast::<IBackgroundCopyJob4>().map_err(failed)?)?;
        job4.SetPeerCachingFlags(BG_JOB_DISABLE_BRANCH_CACHE).map_err(failed)?;

        let http = impersonating(job.cast::<IBackgroundCopyJobHttpOptions>().map_err(failed)?)?;
        http.SetSecurityFlags(BG_SSL_ENABLE_CRL_CHECK | BG_HTTP_REDIRECT_POLICY_DISALLOW)
            .map_err(failed)?;
    }
    Ok(())
}

/// The one file of the job; `None` when there is not exactly one.
fn single_file(job: &IBackgroundCopyJob) -> Option<IBackgroundCopyFile> {
    // SAFETY: owned proxies and valid out pointers.
    unsafe {
        let files = impersonating(job.EnumFiles().ok()?).ok()?;
        if files.GetCount().ok()? != 1 {
            return None;
        }
        let mut slot: [Option<IBackgroundCopyFile>; 1] = [None];
        let mut fetched = 0u32;
        files.Next(&mut slot, &mut fetched).ok()?;
        if fetched != 1 {
            return None;
        }
        impersonating(slot[0].take()?).ok()
    }
}

/// Lets BITS act as the calling user on this proxy (needed for the local
/// file), without touching process-wide COM security.
fn impersonating<T: Interface>(proxy: T) -> Result<T, DurableDownloadError> {
    let raw = proxy.as_raw();
    // SAFETY: every COM interface pointer is a valid IUnknown pointer; the
    // borrow does not outlive `proxy`.
    unsafe {
        let unknown = IUnknown::from_raw_borrowed(&raw).ok_or(DurableDownloadError::Unavailable)?;
        CoSetProxyBlanket(
            unknown,
            RPC_DEFAULT,
            RPC_DEFAULT,
            COLE_DEFAULT_PRINCIPAL,
            RPC_C_AUTHN_LEVEL_PKT_PRIVACY,
            RPC_C_IMP_LEVEL_IMPERSONATE,
            None,
            EOAC_NONE,
        )
    }
    .map_err(|_| DurableDownloadError::Unavailable)?;
    Ok(proxy)
}

/// Copies and frees a BITS-allocated string.
fn take_wide(text: PWSTR) -> Vec<u16> {
    if text.is_null() {
        return Vec::new();
    }
    // SAFETY: BITS returned a NUL-terminated CoTaskMem string; freed once.
    unsafe {
        let copy = text.as_wide().to_vec();
        CoTaskMemFree(Some(text.0 as *const _));
        copy
    }
}

fn wide(text: &str) -> Vec<u16> {
    OsStr::new(text).encode_wide().collect()
}

/// Same path text; drive letters and ASCII case may differ.
fn same_path_text(a: &[u16], b: &[u16]) -> bool {
    let lower = |c: u16| if (b'A' as u16..=b'Z' as u16).contains(&c) { c + 32 } else { c };
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| lower(*x) == lower(*y))
}

fn bits_error(error: &windows::core::Error) -> DurableDownloadError {
    match error.code().0 {
        BG_E_NOT_FOUND => DurableDownloadError::NotFound,
        code if code == E_ACCESSDENIED.0 => DurableDownloadError::NotFound,
        BG_E_INVALID_STATE => DurableDownloadError::WrongState,
        _ => DurableDownloadError::Failed,
    }
}

fn classify_failure(context: BG_ERROR_CONTEXT, code: i32) -> DownloadFailure {
    let raw = code as u32;
    // BG_E_HTTP_ERROR_xxx is 0x8019_0000 + status.
    if raw & 0xFFFF_0000 == 0x8019_0000 {
        return DownloadFailure::HttpStatus((raw & 0xFFFF) as u16);
    }
    match code {
        BG_E_INSUFFICIENT_RANGE_SUPPORT => return DownloadFailure::RangeUnsupported,
        BG_E_MISSING_FILE_SIZE => return DownloadFailure::SizeUnknown,
        BG_E_NETWORK_DISCONNECTED => return DownloadFailure::Network,
        _ => {}
    }
    match context {
        BG_ERROR_CONTEXT_LOCAL_FILE => DownloadFailure::LocalFile,
        BG_ERROR_CONTEXT_REMOTE_FILE | BG_ERROR_CONTEXT_REMOTE_APPLICATION => DownloadFailure::Server,
        BG_ERROR_CONTEXT_GENERAL_TRANSPORT => DownloadFailure::Network,
        _ => DownloadFailure::Other,
    }
}

// ---------------------------------------------------------------------------
// Pure checks (unit-tested)
// ---------------------------------------------------------------------------

fn is_lower_hex(byte: u8) -> bool {
    byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)
}

fn check_profile_key(key: &str) -> Result<(), DurableDownloadError> {
    if (8..=64).contains(&key.len()) && key.bytes().all(is_lower_hex) {
        Ok(())
    } else {
        Err(DurableDownloadError::InvalidScope)
    }
}

/// Address policy: public `https` without credentials or fragment. Debug
/// builds also accept `http` to a literal loopback address with a port,
/// for the local test server only. Returns the normalized address that is
/// handed to BITS.
pub fn check_download_url(raw: &str) -> Result<Url, DurableDownloadError> {
    let bad = DurableDownloadError::InvalidUrl;
    // The url crate silently drops tabs/newlines and turns `\` into `/`;
    // refuse such input instead of guessing.
    if raw.is_empty()
        || raw.len() > MAX_URL_LEN
        || raw.chars().any(|c| c.is_control() || c.is_whitespace() || c == '\\' || c == '#')
    {
        return Err(bad);
    }
    let url = Url::parse(raw).map_err(|_| bad)?;
    if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
        return Err(bad);
    }
    if url.as_str().len() > MAX_URL_LEN {
        return Err(bad);
    }
    let host = url.host().ok_or(bad)?;
    match url.scheme() {
        "https" if public_host(&host) => Ok(url),
        "http" if cfg!(debug_assertions) && test_loopback(&host) && url.port().is_some() => Ok(url),
        _ => Err(bad),
    }
}

fn public_host(host: &Host<&str>) -> bool {
    match host {
        Host::Domain(name) => {
            let name = name.trim_end_matches('.');
            name.contains('.')
                && name != "localhost"
                && !name.ends_with(".localhost")
                && !name.ends_with(".local")
        }
        Host::Ipv4(ip) => public_v4(*ip),
        Host::Ipv6(ip) => public_v6(*ip),
    }
}

fn test_loopback(host: &Host<&str>) -> bool {
    matches!(host, Host::Ipv4(ip) if *ip == Ipv4Addr::LOCALHOST)
        || matches!(host, Host::Ipv6(ip) if *ip == Ipv6Addr::LOCALHOST)
}

fn public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_documentation()
        || a == 0
        || (a == 100 && (b & 0xC0) == 64)
        || (a == 192 && b == 0 && c == 0)
        || (a == 198 && (b & 0xFE) == 18)
        || a >= 240)
}

fn public_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return public_v4(v4);
    }
    let s = ip.segments();
    !(ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_multicast()
        || (s[0] & 0xFE00) == 0xFC00
        || (s[0] & 0xFFC0) == 0xFE80
        || (s[0] == 0x2001 && s[1] == 0x0DB8))
}

/// `staging` lies strictly below `root`; both are absolute local-disk paths
/// (`C:\…`) made of plain names. Returns the part below the root.
fn staging_below_root(root: &Path, staging: &Path) -> Result<PathBuf, DurableDownloadError> {
    let bad = DurableDownloadError::UnsafeStaging;
    if !local_disk_path(root) || !local_disk_path(staging) {
        return Err(bad);
    }
    let relative = staging.strip_prefix(root).map_err(|_| bad)?;
    if relative.as_os_str().is_empty()
        || !relative.components().all(|part| matches!(part, Component::Normal(_)))
    {
        return Err(bad);
    }
    Ok(relative.to_owned())
}

fn local_disk_path(path: &Path) -> bool {
    let mut parts = path.components();
    matches!(parts.next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)))
        && matches!(parts.next(), Some(Component::RootDir))
        && parts.all(|part| matches!(part, Component::Normal(_)))
}

fn is_reparse(metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_symlink() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

fn plain_dir(path: &Path) -> Result<(), DurableDownloadError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() && !is_reparse(&metadata) => Ok(()),
        _ => Err(DurableDownloadError::UnsafeStaging),
    }
}

/// Formats the Windows Mark-of-the-Web (`Zone.Identifier`) Alternate Data Stream payload
/// with `ZoneId=3` (Internet Zone), stripping query parameters, fragments, credentials,
/// and control characters from `HostUrl` so pre-signed download tokens never leak to disk.
pub fn format_zone_identifier_ads(source_url: &str) -> String {
    let sanitized_origin = Url::parse(source_url.trim())
        .ok()
        .and_then(|url| {
            let scheme = url.scheme().to_ascii_lowercase();
            if !matches!(scheme.as_str(), "https" | "http") {
                return None;
            }
            let host = url.host_str()?;
            if host.is_empty()
                || host
                    .chars()
                    .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '\r' | '\n'))
            {
                return None;
            }
            Some(match url.port() {
                Some(port) => format!("{scheme}://{host}:{port}/"),
                None => format!("{scheme}://{host}/"),
            })
        });
    match sanitized_origin {
        Some(origin) => format!("[ZoneTransfer]\r\nZoneId=3\r\nHostUrl={origin}\r\n"),
        None => "[ZoneTransfer]\r\nZoneId=3\r\n".to_owned(),
    }
}

/// Stamps Mark-of-the-Web (`Zone.Identifier` ADS) and immediately unlinks `file_path`
/// on any error so an unmarked downloaded executable/document never remains on disk (`A-H5`).
fn finalize_zone_identifier_or_remove(
    file_path: &Path,
    source_url: &str,
) -> Result<(), DurableDownloadError> {
    if let Err(err) = write_zone_identifier_ads(file_path, source_url) {
        let _ = fs::remove_file(file_path);
        return Err(err);
    }
    Ok(())
}

/// Stamps the NTFS `:Zone.Identifier` Alternate Data Stream (`ZoneId=3`) onto `file_path`,
/// holding `base_file` open with `FILE_SHARE_READ | FILE_SHARE_WRITE` (no delete sharing)
/// across ADS creation + `sync_all()` and cross-checking `GetFileInformationByHandle`
/// volume serial + file index between `base_file` and the ADS stream (`A-M4`).
pub fn write_zone_identifier_ads(
    file_path: &Path,
    source_url: &str,
) -> Result<(), DurableDownloadError> {
    use std::io::Write;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
        FILE_SHARE_WRITE,
    };

    const FILE_NAMED_STREAMS_FLAG: u32 = 0x0004_0000;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetVolumeInformationByHandleW(
            hFile: *mut std::ffi::c_void,
            lpVolumeNameBuffer: *mut u16,
            nVolumeNameSize: u32,
            lpVolumeSerialNumber: *mut u32,
            lpMaximumComponentLength: *mut u32,
            lpFileSystemFlags: *mut u32,
            lpFileSystemNameBuffer: *mut u16,
            nFileSystemNameSize: u32,
        ) -> i32;
    }

    if !file_path.is_absolute()
        || file_path
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return Err(DurableDownloadError::UnsafeStaging);
    }
    let Some(file_name) = file_path.file_name().and_then(|n| n.to_str()) else {
        return Err(DurableDownloadError::UnsafeStaging);
    };
    if file_name.is_empty() || file_name.contains(':') || file_name.chars().any(char::is_control) {
        return Err(DurableDownloadError::UnsafeStaging);
    }

    // Open `base_file` WITHOUT `FILE_SHARE_DELETE` and hold it open until the ADS is
    // synced so `file_path` cannot be deleted, renamed, or swapped for a reparse point!
    let base_file = fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(file_path)
        .map_err(|_| DurableDownloadError::UnsafeStaging)?;

    let mut base_info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(base_file.as_raw_handle()), &mut base_info) }
        .map_err(|_| DurableDownloadError::UnsafeStaging)?;
    if (base_info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0
        || (base_info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0
        || base_info.nNumberOfLinks != 1
    {
        return Err(DurableDownloadError::UnsafeStaging);
    }

    let mut vol_flags = 0u32;
    let vol_ok = unsafe {
        GetVolumeInformationByHandleW(
            base_file.as_raw_handle(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut vol_flags,
            std::ptr::null_mut(),
            0,
        )
    };
    if vol_ok == 0 {
        return Err(DurableDownloadError::Failed);
    }
    if (vol_flags & FILE_NAMED_STREAMS_FLAG) == 0 {
        // Non-NTFS development volumes without named streams cannot store ADS.
        return Ok(());
    }

    let mut ads_os = file_path.as_os_str().to_os_string();
    ads_os.push(":Zone.Identifier");
    let ads_path = PathBuf::from(ads_os);
    let payload = format_zone_identifier_ads(source_url);

    let mut stream = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(&ads_path)
        .map_err(|_| DurableDownloadError::Failed)?;

    let mut stream_info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(stream.as_raw_handle()), &mut stream_info) }
        .map_err(|_| DurableDownloadError::UnsafeStaging)?;
    if (stream_info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0
        || stream_info.dwVolumeSerialNumber != base_info.dwVolumeSerialNumber
        || stream_info.nFileIndexHigh != base_info.nFileIndexHigh
        || stream_info.nFileIndexLow != base_info.nFileIndexLow
    {
        return Err(DurableDownloadError::UnsafeStaging);
    }

    stream
        .write_all(payload.as_bytes())
        .map_err(|_| DurableDownloadError::Failed)?;
    stream
        .sync_all()
        .map_err(|_| DurableDownloadError::Failed)?;
    drop(stream);
    drop(base_file);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_public_https() {
        let url = check_download_url("https://example.com/files/a.zip?x=1").unwrap();
        assert_eq!(url.as_str(), "https://example.com/files/a.zip?x=1");
        assert!(check_download_url("https://93.184.216.34/a").is_ok());
    }

    #[test]
    fn rejects_other_schemes_credentials_and_fragments() {
        for raw in [
            "ftp://example.com/a",
            "file:///C:/Windows/win.ini",
            "C:\\Users\\a.txt",
            "data:text/plain,hi",
            "https://user:pw@example.com/a",
            "https://user@example.com/a",
            "https://example.com/a#part",
            "https://example.com/a b",
            "https://example.com/a\tb",
            "https:\\\\example.com\\a",
            "",
        ] {
            assert_eq!(check_download_url(raw), Err(DurableDownloadError::InvalidUrl), "{raw}");
        }
        let long = format!("https://example.com/{}", "a".repeat(MAX_URL_LEN));
        assert!(check_download_url(&long).is_err());
    }

    #[test]
    fn rejects_non_public_hosts() {
        for raw in [
            "https://localhost/a",
            "https://dev.localhost/a",
            "https://printer.local/a",
            "https://intranet/a",
            "https://127.0.0.1/a",
            "https://10.0.0.1/a",
            "https://192.168.1.1/a",
            "https://172.16.0.1/a",
            "https://169.254.1.1/a",
            "https://100.64.0.1/a",
            "https://0.0.0.0/a",
            "https://[::1]/a",
            "https://[fe80::1]/a",
            "https://[fd00::1]/a",
            "https://[::ffff:10.0.0.1]/a",
        ] {
            assert_eq!(check_download_url(raw), Err(DurableDownloadError::InvalidUrl), "{raw}");
        }
    }

    #[test]
    fn http_only_for_debug_loopback_test_server() {
        assert!(check_download_url("http://example.com/a").is_err());
        assert!(check_download_url("http://127.0.0.1/a").is_err(), "port required");
        assert!(check_download_url("http://10.0.0.1:8080/a").is_err());
        assert_eq!(
            check_download_url("http://127.0.0.1:8080/a").is_ok(),
            cfg!(debug_assertions)
        );
        assert_eq!(check_download_url("http://[::1]:8080/a").is_ok(), cfg!(debug_assertions));
    }

    #[test]
    fn profile_key_is_lower_hex() {
        assert!(check_profile_key("0123abcd").is_ok());
        assert!(check_profile_key(&"f".repeat(64)).is_ok());
        for key in ["", "abc", "0123ABCD", "0123abcg", "../../..", &"a".repeat(65)] {
            assert_eq!(check_profile_key(key), Err(DurableDownloadError::InvalidScope));
        }
    }

    #[test]
    fn job_id_round_trips_and_names_an_ascii_leaf() {
        let id = DurableJobId::parse("0123456789abcdef0123456789abcdef").unwrap();
        assert_eq!(id.to_hex(), "0123456789abcdef0123456789abcdef");
        assert_eq!(DurableJobId(id.guid().to_u128()), id);
        let leaf = id.staging_leaf();
        assert_eq!(leaf, "naru-0123456789abcdef0123456789abcdef.download");
        assert!(leaf.is_ascii());
        for bad in [
            "",
            "00000000000000000000000000000000",
            "0123456789ABCDEF0123456789ABCDEF",
            "0123456789abcdef0123456789abcde",
            "{0123456789abcdef0123456789abcde}",
        ] {
            assert_eq!(DurableJobId::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn staging_must_be_plain_names_below_the_profile() {
        let root = Path::new(r"D:\naru\profiles\p1");
        assert_eq!(
            staging_below_root(root, Path::new(r"D:\naru\profiles\p1\downloads\durable")).unwrap(),
            PathBuf::from(r"downloads\durable")
        );
        for staging in [
            r"D:\naru\profiles\p1",
            r"D:\naru\profiles\p2\downloads",
            r"D:\naru\profiles\p1\..\p2",
            r"downloads",
            r"\\server\share\p1\downloads",
            r"\\?\D:\naru\profiles\p1\downloads",
        ] {
            assert_eq!(
                staging_below_root(root, Path::new(staging)),
                Err(DurableDownloadError::UnsafeStaging),
                "{staging}"
            );
        }
        assert!(staging_below_root(Path::new(r"naru\p1"), Path::new(r"naru\p1\d")).is_err());
    }

    #[test]
    fn path_text_ignores_only_ascii_case() {
        assert!(same_path_text(&wide(r"d:\A\naru-1.download"), &wide(r"D:\a\naru-1.download")));
        assert!(!same_path_text(&wide(r"D:\a\x"), &wide(r"D:\a\y")));
        assert!(!same_path_text(&wide("D:\\강"), &wide("D:\\동")));
    }

    #[test]
    fn failures_are_bounded_categories() {
        assert_eq!(
            classify_failure(BG_ERROR_CONTEXT_REMOTE_FILE, 0x8019_0194u32 as i32),
            DownloadFailure::HttpStatus(404)
        );
        assert_eq!(
            classify_failure(BG_ERROR_CONTEXT_REMOTE_FILE, BG_E_INSUFFICIENT_RANGE_SUPPORT),
            DownloadFailure::RangeUnsupported
        );
        assert_eq!(
            classify_failure(BG_ERROR_CONTEXT_LOCAL_FILE, E_ACCESSDENIED.0),
            DownloadFailure::LocalFile
        );
        assert_eq!(classify_failure(BG_ERROR_CONTEXT_NONE, -1), DownloadFailure::Other);
    }

    #[test]
    fn zone_identifier_ads_strips_sensitive_query_and_persists_on_ntfs() {
        let formatted = format_zone_identifier_ads(
            "https://cdn.example.com:8443/releases/setup.exe?sig=super_secret_token#frag",
        );
        assert_eq!(
            formatted,
            "[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=https://cdn.example.com:8443/\r\n"
        );
        assert!(!formatted.contains("super_secret_token"));
        assert_eq!(
            format_zone_identifier_ads("not-a-valid-url"),
            "[ZoneTransfer]\r\nZoneId=3\r\n"
        );

        let dir = crate::agent_rt::test_support::TestDir::new();
        let downloaded = dir.path().join("installer.exe");
        fs::write(&downloaded, b"MZ-payload").unwrap();
        write_zone_identifier_ads(
            &downloaded,
            "https://downloads.example.org/v1/installer.exe?token=secret123",
        )
        .expect("stamp Zone.Identifier ADS on NTFS");

        let mut ads_os = downloaded.as_os_str().to_os_string();
        ads_os.push(":Zone.Identifier");
        let ads_content = fs::read_to_string(PathBuf::from(ads_os)).expect("read Zone.Identifier");
        assert_eq!(
            ads_content,
            "[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=https://downloads.example.org/\r\n"
        );
        assert_eq!(fs::read(&downloaded).unwrap(), b"MZ-payload");

        // Rejects colon/stream injection in target filename
        let bad = dir.path().join("installer.exe:evil");
        assert_eq!(
            write_zone_identifier_ads(&bad, "https://downloads.example.org/a"),
            Err(DurableDownloadError::UnsafeStaging)
        );

        // `finalize_zone_identifier_or_remove` MUST unlink unmarked files on ADS failure (`A-H5`)!
        // Trigger ADS failure via hardlink (`nNumberOfLinks == 2` rejected by `write_zone_identifier_ads`).
        let unmarked = dir.path().join("unmarked.exe");
        let extra_link = dir.path().join("extra-link.exe");
        fs::write(&unmarked, b"MZ-unmarked").unwrap();
        fs::hard_link(&unmarked, &extra_link).unwrap();
        assert_eq!(
            finalize_zone_identifier_or_remove(&unmarked, "https://downloads.example.org/u.exe"),
            Err(DurableDownloadError::UnsafeStaging)
        );
        assert!(
            !unmarked.exists(),
            "failed MoTW stamping must immediately remove the staged download path"
        );
        fs::remove_file(&extra_link).unwrap();
    }
}
