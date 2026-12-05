use std::error::Error;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crate::protocol::envelope::Body;
use crate::protocol::protocol_error::Code;
use crate::protocol::response::Payload as ResponsePayload;
use crate::{
    DaemonRuntime, Engine, FrameError, PROTOCOL_VERSION, protocol, read_envelope, write_envelope,
};

static TERMINATING: AtomicBool = AtomicBool::new(false);

/// Upper bound for connection threads carried by one daemon process.
const MAX_CONNECTIONS: usize = 64;
const ACCEPT_POLL_TIMEOUT: Duration = Duration::from_millis(100);
/// Delay after the last disconnect that leaves room for a reconnect or a queued request.
const CLIENT_IDLE_GRACE: Duration = Duration::from_millis(200);

#[derive(Debug)]
pub enum ServerError {
    RuntimeDirectory(io::Error),
    UnsafeRuntimeDirectory,
    Lock(io::Error),
    LockBusy,
    AlreadyRunning,
    InvalidSocketPath,
    UnsafeSocket,
    Socket(io::Error),
    UnsupportedPlatform,
    WorkerSpawn(io::Error),
}

impl fmt::Display for ServerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RuntimeDirectory(error) => {
                write!(formatter, "could not prepare runtime directory: {error}")
            }
            Self::UnsafeRuntimeDirectory => write!(
                formatter,
                "runtime directory must be an owned directory with mode 0700"
            ),
            Self::Lock(error) => write!(formatter, "could not acquire daemon lock: {error}"),
            Self::LockBusy => write!(
                formatter,
                "daemon lock is held but its socket is unavailable"
            ),
            Self::AlreadyRunning => write!(formatter, "a beanKey daemon is already running"),
            Self::InvalidSocketPath => write!(formatter, "socket path must be beankey/daemon.sock"),
            Self::UnsafeSocket => write!(
                formatter,
                "existing socket path is not an owned Unix domain socket"
            ),
            Self::Socket(error) => write!(formatter, "daemon socket failed: {error}"),
            Self::UnsupportedPlatform => {
                write!(
                    formatter,
                    "peer credential verification is unsupported on this platform"
                )
            }
            Self::WorkerSpawn(error) => {
                write!(formatter, "could not start a connection worker: {error}")
            }
        }
    }
}

impl Error for ServerError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::RuntimeDirectory(error)
            | Self::Lock(error)
            | Self::Socket(error)
            | Self::WorkerSpawn(error) => Some(error),
            _ => None,
        }
    }
}

/// The published listener and the socket path it owns.
///
/// The process lock is deliberately not part of this endpoint so shutdown can
/// remove the socket, drain connections, and commit learning before the lock is
/// released. The listener is declared first so it closes before the socket path
/// is unlinked when the endpoint is dropped.
struct RuntimeEndpoint {
    listener: UnixListener,
    _socket: PublishedSocket,
}

impl RuntimeEndpoint {
    fn bind(socket_path: PathBuf, uid: u32) -> Result<Self, ServerError> {
        let listener = UnixListener::bind(&socket_path).map_err(ServerError::Socket)?;
        let metadata = match configure_socket(&listener, &socket_path, uid) {
            Ok(metadata) => metadata,
            Err(error) => {
                // The listener already published the socket, so remove the
                // half-configured entry instead of leaving a stale path behind.
                let _ = fs::remove_file(&socket_path);
                return Err(error);
            }
        };
        Ok(Self {
            listener,
            _socket: PublishedSocket {
                path: socket_path,
                device: metadata.dev(),
                inode: metadata.ino(),
            },
        })
    }
}

/// Unlinks the socket this server published, leaving foreign paths untouched.
struct PublishedSocket {
    path: PathBuf,
    device: u64,
    inode: u64,
}

impl Drop for PublishedSocket {
    fn drop(&mut self) {
        let Ok(metadata) = fs::symlink_metadata(&self.path) else {
            return;
        };
        if metadata.file_type().is_socket()
            && metadata.dev() == self.device
            && metadata.ino() == self.inode
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn configure_socket(
    listener: &UnixListener,
    socket_path: &Path,
    uid: u32,
) -> Result<fs::Metadata, ServerError> {
    fs::set_permissions(socket_path, fs::Permissions::from_mode(0o600))
        .map_err(ServerError::Socket)?;
    let metadata = fs::symlink_metadata(socket_path).map_err(ServerError::Socket)?;
    if !metadata.file_type().is_socket()
        || metadata.uid() != uid
        || metadata.mode() & 0o777 != 0o600
    {
        return Err(ServerError::UnsafeSocket);
    }
    listener
        .set_nonblocking(true)
        .map_err(ServerError::Socket)?;
    Ok(metadata)
}

/// Keeps the process-wide daemon lock held for the whole server lifetime.
///
/// `DaemonServer` declares its endpoint before this lock, so dropping a server
/// without `run()` still closes the listener and removes the socket before the
/// process lock is released.
struct ProcessLock {
    _runtime_directory: File,
    _lock: File,
}

/// Holds the process lock during resource initialization without publishing a socket.
/// Dropping an unused reservation releases the lock.
pub struct DaemonServerReservation {
    socket_path: PathBuf,
    runtime_directory: File,
    lock: File,
    uid: u32,
}

impl DaemonServerReservation {
    /// Publishes the listener only once the runtime is ready, retaining the same lock.
    pub fn bind(self, runtime: DaemonRuntime) -> Result<DaemonServer, ServerError> {
        let Self {
            socket_path,
            runtime_directory,
            lock,
            uid,
        } = self;
        Ok(DaemonServer {
            endpoint: RuntimeEndpoint::bind(socket_path, uid)?,
            lock: ProcessLock {
                _runtime_directory: runtime_directory,
                _lock: lock,
            },
            runtime,
            uid,
        })
    }
}

pub struct DaemonServer {
    /// Declared before `lock` so dropping a server without `run()` closes the
    /// listener and removes the socket while the process lock is still held.
    endpoint: RuntimeEndpoint,
    /// Released only after the endpoint is closed, inference is cancelled, the
    /// connection workers are drained, and learning is committed.
    lock: ProcessLock,
    runtime: DaemonRuntime,
    uid: u32,
}

impl DaemonServer {
    pub fn reserve(
        runtime_root: impl AsRef<Path>,
        relative_socket: impl AsRef<Path>,
    ) -> Result<DaemonServerReservation, ServerError> {
        let relative_socket = relative_socket.as_ref();
        if relative_socket != Path::new("beankey/daemon.sock") {
            return Err(ServerError::InvalidSocketPath);
        }
        let uid = effective_uid();
        let runtime_directory_path = runtime_root.as_ref().join(
            relative_socket
                .parent()
                .expect("validated socket has a parent"),
        );
        let runtime_directory = prepare_runtime_directory(&runtime_directory_path, uid)?;
        let socket_path = runtime_root.as_ref().join(relative_socket);
        let lock = open_lock(&runtime_directory_path.join("daemon.lock"), uid)?;
        acquire_lock(&lock, &socket_path)?;
        remove_stale_socket(&socket_path, uid)?;
        Ok(DaemonServerReservation {
            socket_path,
            runtime_directory,
            lock,
            uid,
        })
    }

    pub fn bind(
        runtime: DaemonRuntime,
        runtime_root: impl AsRef<Path>,
        relative_socket: impl AsRef<Path>,
    ) -> Result<Self, ServerError> {
        Self::reserve(runtime_root, relative_socket)?.bind(runtime)
    }

    pub fn run(self) -> Result<(), ServerError> {
        // A previous run in this process must not leave the accept loop disabled.
        TERMINATING.store(false, Ordering::Release);
        install_signal_handlers();
        let active_clients = Arc::new(AtomicUsize::new(0));
        let mut accepted_client = false;
        let mut idle_since: Option<Instant> = None;
        let mut workers = Vec::new();

        while !TERMINATING.load(Ordering::Acquire) {
            reap_workers(&mut workers);
            if accepted_client && active_clients.load(Ordering::Acquire) == 0 {
                let since = *idle_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= CLIENT_IDLE_GRACE {
                    break;
                }
            } else {
                idle_since = None;
            }
            // Poll instead of sleeping so an idle daemon wakes only for a new
            // connection, a signal, or the shutdown grace deadline.
            if !wait_for_accept(&self.endpoint.listener, ACCEPT_POLL_TIMEOUT)
                .map_err(ServerError::Socket)?
            {
                continue;
            }
            let (stream, _) = match self.endpoint.listener.accept() {
                Ok(accepted) => accepted,
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::Interrupted
                            | io::ErrorKind::ConnectionAborted
                            | io::ErrorKind::WouldBlock
                    ) =>
                {
                    // A signal or a client that vanished before being accepted
                    // must not stop the daemon.
                    continue;
                }
                Err(error) if is_descriptor_exhaustion(&error) => {
                    eprintln!("beankey-daemon: accept failed; retrying: {error}");
                    thread::sleep(Duration::from_millis(100));
                    continue;
                }
                Err(error) => return Err(ServerError::Socket(error)),
            };
            if active_clients.load(Ordering::Acquire) >= MAX_CONNECTIONS {
                eprintln!(
                    "beankey-daemon: closing a connection because {MAX_CONNECTIONS} clients are already connected"
                );
                continue;
            }
            if let Err(error) = stream.set_nonblocking(false) {
                eprintln!("beankey-daemon: could not prepare a client connection: {error}");
                continue;
            }
            match peer_uid(&stream) {
                Ok(uid) if uid == self.uid => {}
                Ok(_) => continue,
                Err(error) => {
                    eprintln!("beankey-daemon: could not verify a client peer: {error}");
                    continue;
                }
            }
            accepted_client = true;
            idle_since = None;
            active_clients.fetch_add(1, Ordering::AcqRel);
            let engine = self.runtime.for_connection();
            let descriptor = stream.as_raw_fd();
            engine.watch_connection(move || connection_is_alive(descriptor));
            let clients = Arc::clone(&active_clients);
            let spawned = thread::Builder::new()
                .name("beankey-connection".into())
                .spawn(move || {
                    let _active_client = ActiveClient(clients);
                    serve_connection(stream, engine);
                });
            match spawned {
                Ok(worker) => workers.push(worker),
                Err(error) => {
                    // The closure and its stream are dropped, closing the connection.
                    active_clients.fetch_sub(1, Ordering::AcqRel);
                    eprintln!(
                        "beankey-daemon: {}; the connection was closed",
                        ServerError::WorkerSpawn(error)
                    );
                }
            }
        }

        // Stop accepting: close the listener and remove the socket before
        // draining in-flight requests. `self.lock` intentionally stays held so
        // no new daemon can start while this one is still draining.
        drop(self.endpoint);
        // A SIGTERM/SIGINT must abort a decode that is already running; later
        // bursts of every connection observe the same shutdown flag.
        self.runtime.cancel_all_zenz_inference();
        for worker in workers {
            if worker.join().is_err() {
                eprintln!("beankey-daemon: a connection worker panicked; continuing");
            }
        }
        // A signal or disconnect can end the daemon with staged learning, so flush it.
        if let Err(error) = self.runtime.commit_learning() {
            eprintln!("beankey-daemon: learning memory commit failed during shutdown: {error}");
        }
        // The process lock is released only now that the socket is gone and
        // every worker has been drained and its learning committed.
        drop(self.lock);
        Ok(())
    }
}

fn is_descriptor_exhaustion(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(code) if code == libc::EMFILE || code == libc::ENFILE)
}

struct ActiveClient(Arc<AtomicUsize>);

impl Drop for ActiveClient {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn reap_workers(workers: &mut Vec<thread::JoinHandle<()>>) {
    let mut index = 0;
    while index < workers.len() {
        if workers[index].is_finished() {
            if workers.swap_remove(index).join().is_err() {
                // One broken connection must not orphan the live clients that
                // this accept loop is still serving.
                eprintln!("beankey-daemon: a connection worker panicked; continuing");
            }
        } else {
            index += 1;
        }
    }
}

fn prepare_runtime_directory(path: &Path, uid: u32) -> Result<File, ServerError> {
    match fs::symlink_metadata(path) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let mut builder = fs::DirBuilder::new();
            builder.mode(0o700);
            if let Err(error) = builder.create(path)
                && error.kind() != io::ErrorKind::AlreadyExists
            {
                return Err(ServerError::RuntimeDirectory(error));
            }
        }
        Err(error) => return Err(ServerError::RuntimeDirectory(error)),
    }
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .map_err(ServerError::RuntimeDirectory)?;
    let metadata = directory
        .metadata()
        .map_err(ServerError::RuntimeDirectory)?;
    if !metadata.is_dir() || metadata.uid() != uid {
        return Err(ServerError::UnsafeRuntimeDirectory);
    }
    directory
        .set_permissions(fs::Permissions::from_mode(0o700))
        .map_err(ServerError::RuntimeDirectory)?;
    let metadata = directory
        .metadata()
        .map_err(ServerError::RuntimeDirectory)?;
    if metadata.mode() & 0o777 != 0o700 {
        return Err(ServerError::UnsafeRuntimeDirectory);
    }
    Ok(directory)
}

fn open_lock(path: &Path, uid: u32) -> Result<File, ServerError> {
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .map_err(ServerError::Lock)?;
    let metadata = lock.metadata().map_err(ServerError::Lock)?;
    if !metadata.is_file() || metadata.uid() != uid {
        return Err(ServerError::Lock(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "lock is not an owned regular file",
        )));
    }
    lock.set_permissions(fs::Permissions::from_mode(0o600))
        .map_err(ServerError::Lock)?;
    Ok(lock)
}

fn acquire_lock(lock: &File, socket_path: &Path) -> Result<(), ServerError> {
    // SAFETY: flock only inspects the valid descriptor and does not retain pointers.
    let result = unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if result == 0 {
        return record_process_id(lock);
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::EWOULDBLOCK) {
        return if UnixStream::connect(socket_path).is_ok() {
            Err(ServerError::AlreadyRunning)
        } else {
            Err(ServerError::LockBusy)
        };
    }
    Err(ServerError::Lock(error))
}

/// Publishes the owning process ID so external tooling such as `beankey setup`
/// can stop a running daemon without guessing.
fn record_process_id(lock: &File) -> Result<(), ServerError> {
    let mut lock = lock;
    lock.set_len(0).map_err(ServerError::Lock)?;
    lock.seek(SeekFrom::Start(0)).map_err(ServerError::Lock)?;
    lock.write_all(format!("{}\n", std::process::id()).as_bytes())
        .map_err(ServerError::Lock)?;
    lock.flush().map_err(ServerError::Lock)?;
    lock.sync_data().map_err(ServerError::Lock)
}

fn remove_stale_socket(path: &Path, uid: u32) -> Result<(), ServerError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(ServerError::Socket(error)),
    };
    if !metadata.file_type().is_socket() || metadata.uid() != uid {
        return Err(ServerError::UnsafeSocket);
    }
    if UnixStream::connect(path).is_ok() {
        return Err(ServerError::AlreadyRunning);
    }
    fs::remove_file(path).map_err(ServerError::Socket)
}

fn serve_connection(mut stream: UnixStream, mut engine: Engine) {
    if stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .is_err()
        || stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .is_err()
    {
        return;
    }
    while !TERMINATING.load(Ordering::Acquire) {
        match wait_for_readable(&stream, Duration::from_millis(100)) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(_) => break,
        }
        let request = match read_envelope(&mut stream) {
            Ok(request) => request,
            Err(FrameError::Io(error)) if error.kind() == io::ErrorKind::UnexpectedEof => break,
            Err(error) => {
                let response = frame_error_envelope(error);
                let _ = write_envelope(&mut stream, &response);
                break;
            }
        };
        let response = engine.handle(request);
        if write_envelope(&mut stream, &response).is_err() {
            break;
        }
    }
    // Dropping this exclusively owned registry disposes every session, including
    // a successful StartSession whose response could not be written. Flush the
    // learning staged by those sessions before the memory handle is dropped.
    if let Err(error) = engine.commit_learning() {
        eprintln!(
            "beankey-daemon: learning memory commit failed after a client disconnected: {error}"
        );
    }
    // Stop inference queued for this connection; other connections keep running.
    engine.cancel_zenz_inference();
}

fn wait_for_accept(listener: &UnixListener, timeout: Duration) -> io::Result<bool> {
    wait_for_ready(listener.as_raw_fd(), timeout)
}

fn wait_for_readable(stream: &UnixStream, timeout: Duration) -> io::Result<bool> {
    wait_for_ready(stream.as_raw_fd(), timeout)
}

fn wait_for_ready(descriptor: RawFd, timeout: Duration) -> io::Result<bool> {
    let timeout = i32::try_from(timeout.as_millis()).unwrap_or(i32::MAX);
    let mut descriptor = libc::pollfd {
        fd: descriptor,
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        // SAFETY: poll receives one initialized descriptor for the duration of the call.
        let result = unsafe { libc::poll(&raw mut descriptor, 1, timeout) };
        if result > 0 {
            return Ok(true);
        }
        if result == 0 {
            return Ok(false);
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

/// Detects a client that closed its socket while an inference burst was running.
fn connection_is_alive(descriptor: RawFd) -> bool {
    let mut byte = [0_u8];
    // SAFETY: The descriptor belongs to this connection, and MSG_PEEK leaves the
    // received data in the socket queue for the request loop.
    let result = unsafe {
        libc::recv(
            descriptor,
            byte.as_mut_ptr().cast(),
            byte.len(),
            libc::MSG_PEEK | libc::MSG_DONTWAIT,
        )
    };
    if result > 0 {
        return true;
    }
    if result == 0 {
        return false;
    }
    matches!(
        io::Error::last_os_error().kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
    )
}

fn frame_error_envelope(error: FrameError) -> protocol::Envelope {
    let code = match error {
        FrameError::UnsupportedVersion(_) => Code::UnsupportedVersion,
        FrameError::MessageTooLarge(_) => Code::MessageTooLarge,
        _ => Code::InvalidPayload,
    };
    protocol::Envelope {
        protocol_version: PROTOCOL_VERSION,
        request_id: 0,
        session_id: String::new(),
        body: Some(Body::Response(protocol::Response {
            payload: Some(ResponsePayload::ProtocolError(protocol::ProtocolError {
                code: code as i32,
                message: error.to_string(),
            })),
        })),
    }
}

#[cfg(target_os = "linux")]
fn peer_uid(stream: &UnixStream) -> Result<u32, ServerError> {
    // SAFETY: The kernel initializes the fixed-size credential structure for this socket.
    unsafe {
        let mut credential: libc::ucred = std::mem::zeroed();
        let mut length = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        let result = libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut credential).cast(),
            &raw mut length,
        );
        if result != 0 {
            return Err(ServerError::Socket(io::Error::last_os_error()));
        }
        Ok(credential.uid)
    }
}

#[cfg(target_os = "macos")]
fn peer_uid(stream: &UnixStream) -> Result<u32, ServerError> {
    // SAFETY: getpeereid writes the effective peer IDs to the two valid output pointers.
    unsafe {
        let mut uid: libc::uid_t = 0;
        let mut gid: libc::gid_t = 0;
        if libc::getpeereid(stream.as_raw_fd(), &raw mut uid, &raw mut gid) != 0 {
            return Err(ServerError::Socket(io::Error::last_os_error()));
        }
        Ok(uid)
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn peer_uid(_stream: &UnixStream) -> Result<u32, ServerError> {
    Err(ServerError::UnsupportedPlatform)
}

fn effective_uid() -> u32 {
    // SAFETY: geteuid takes no arguments and has no failure mode.
    unsafe { libc::geteuid() }
}

extern "C" fn request_termination(_signal: libc::c_int) {
    TERMINATING.store(true, Ordering::Release);
}

fn install_signal_handlers() {
    // SAFETY: The handler only performs a lock-free atomic store, and this is a
    // standalone process that installs the handlers once on its main thread.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = request_termination as *const () as libc::sighandler_t;
        libc::sigemptyset(&raw mut action.sa_mask);
        action.sa_flags = 0;
        for signal in [libc::SIGTERM, libc::SIGINT] {
            libc::sigaction(signal, &raw const action, std::ptr::null_mut());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixListener;
    use std::sync::Mutex;

    use tempfile::TempDir;

    use super::protocol::envelope::Body;
    use super::protocol::request::Payload;
    use super::protocol::response::Payload as ResponsePayload;
    use super::*;

    /// `TERMINATING` is process-wide, so tests that observe or change it must
    /// not overlap with each other.
    static SERVER_STATE_LOCK: Mutex<()> = Mutex::new(());

    fn server_state_lock() -> std::sync::MutexGuard<'static, ()> {
        SERVER_STATE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn dictionary_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../converter/assets/dictionary/azookeyKanaKanji/Dictionary")
    }

    struct BlockingModel {
        entered: std::sync::mpsc::Sender<()>,
        release: std::sync::mpsc::Receiver<()>,
        blocked_once: bool,
        active: Arc<AtomicUsize>,
        peak: Arc<AtomicUsize>,
        drops: Arc<AtomicUsize>,
    }

    impl Drop for BlockingModel {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl beankey_converter::ZenzLanguageModel for BlockingModel {
        fn vocabulary_size(&self) -> usize {
            3
        }
        fn eos_token(&self) -> i32 {
            2
        }
        fn tokenize(
            &mut self,
            _text: &str,
            _add_special: bool,
        ) -> Result<Vec<i32>, beankey_converter::ZenzInferenceError> {
            Ok(vec![1])
        }
        fn token_to_piece(
            &mut self,
            _token: i32,
        ) -> Result<Vec<u8>, beankey_converter::ZenzInferenceError> {
            Ok(b"x".to_vec())
        }
        fn next_logits(
            &mut self,
            _tokens: &[i32],
        ) -> Result<Vec<f32>, beankey_converter::ZenzInferenceError> {
            let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(active, Ordering::SeqCst);
            if !self.blocked_once {
                self.blocked_once = true;
                self.entered.send(()).unwrap();
                self.release.recv().unwrap();
            }
            self.active.fetch_sub(1, Ordering::SeqCst);
            Ok(vec![0.0, 10.0, 0.0])
        }
    }

    fn request(id: u64, payload: Payload) -> protocol::Envelope {
        protocol::Envelope {
            protocol_version: PROTOCOL_VERSION,
            request_id: id,
            session_id: "same-external-id".into(),
            body: Some(Body::Request(protocol::Request {
                payload: Some(payload),
            })),
        }
    }

    fn start_request(id: u64) -> protocol::Envelope {
        request(id, Payload::StartSession(protocol::StartSession::default()))
    }

    fn assert_state(stream: &mut UnixStream, id: u64) -> protocol::StateResponse {
        let reply = read_envelope(stream).expect("independent connection must make progress");
        assert_eq!(reply.request_id, id);
        assert_eq!(reply.session_id, "same-external-id");
        match reply.body {
            Some(Body::Response(response)) => match response.payload {
                Some(ResponsePayload::StateResponse(state)) => state,
                other => panic!("unexpected response: {other:?}"),
            },
            other => panic!("unexpected envelope body: {other:?}"),
        }
    }

    #[test]
    fn blocked_model_does_not_lock_other_connections_and_keeps_request_order() {
        let _lock = server_state_lock();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let template = DaemonRuntime::open_with_zenz_model(
            dictionary_root(),
            Box::new(BlockingModel {
                entered: entered_tx,
                release: release_rx,
                blocked_once: false,
                active: Arc::clone(&active),
                peak: Arc::clone(&peak),
                drops: Arc::new(AtomicUsize::new(0)),
            }),
        )
        .unwrap();
        let (mut a, server_a) = UnixStream::pair().unwrap();
        let (mut b, server_b) = UnixStream::pair().unwrap();
        a.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        b.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let engine_a = template.for_connection();
        let engine_b = template.for_connection();
        let worker_a = thread::spawn(move || serve_connection(server_a, engine_a));
        let worker_b = thread::spawn(move || serve_connection(server_b, engine_b));
        write_envelope(&mut a, &start_request(1)).unwrap();
        assert_state(&mut a, 1);
        write_envelope(
            &mut a,
            &request(
                2,
                Payload::KeyEvent(protocol::KeyEvent {
                    action: protocol::UserAction::Input as i32,
                    input: "はし".into(),
                    ..Default::default()
                }),
            ),
        )
        .unwrap();
        // A later request on this same session must not overtake the blocked input.
        write_envelope(
            &mut a,
            &request(3, Payload::ResetSession(protocol::ResetSession {})),
        )
        .unwrap();
        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(active.load(Ordering::SeqCst), 1);

        // Identical external IDs belong to different connection-owned registries.
        write_envelope(&mut b, &start_request(1)).unwrap();
        assert_state(&mut b, 1);
        write_envelope(
            &mut b,
            &request(2, Payload::ResetSession(protocol::ResetSession {})),
        )
        .unwrap();
        assert!(assert_state(&mut b, 2).preedit.is_empty());
        write_envelope(
            &mut b,
            &request(3, Payload::EndSession(protocol::EndSession::default())),
        )
        .unwrap();
        assert_state(&mut b, 3);
        write_envelope(&mut b, &start_request(4)).unwrap();
        assert_state(&mut b, 4);
        write_envelope(
            &mut b,
            &request(
                5,
                Payload::KeyEvent(protocol::KeyEvent {
                    action: protocol::UserAction::Input as i32,
                    input: "ねこ".into(),
                    ..Default::default()
                }),
            ),
        )
        .unwrap();
        release_tx.send(()).unwrap();
        assert_eq!(assert_state(&mut a, 2).preedit, "はし");
        assert!(assert_state(&mut a, 3).preedit.is_empty());
        assert_eq!(assert_state(&mut b, 5).preedit, "ねこ");
        assert_eq!(
            peak.load(Ordering::SeqCst),
            1,
            "native model calls must serialize"
        );

        // Disconnect A must dispose A only, and must not change B's composition.
        drop(a);
        worker_a.join().unwrap();
        write_envelope(
            &mut b,
            &request(
                6,
                Payload::KeyEvent(protocol::KeyEvent {
                    action: protocol::UserAction::Enter as i32,
                    ..Default::default()
                }),
            ),
        )
        .unwrap();
        assert_eq!(assert_state(&mut b, 6).commit, "ねこ");
        drop(b);
        worker_b.join().unwrap();
    }

    #[test]
    fn releases_the_connection_engine_when_the_response_cannot_be_written() {
        let _lock = server_state_lock();
        let drops = Arc::new(AtomicUsize::new(0));
        let (entered, _) = std::sync::mpsc::channel();
        let (_, release) = std::sync::mpsc::channel();
        let mut engine = Engine::open_with_zenz_model(
            dictionary_root(),
            Box::new(BlockingModel {
                entered,
                release,
                blocked_once: false,
                active: Arc::new(AtomicUsize::new(0)),
                peak: Arc::new(AtomicUsize::new(0)),
                drops: Arc::clone(&drops),
            }),
        )
        .unwrap();
        let start = start_request(1);
        // Verify the same request succeeds before making its response unwritable.
        assert!(matches!(
            engine.handle(start.clone()).body,
            Some(Body::Response(protocol::Response {
                payload: Some(ResponsePayload::StateResponse(_)),
            }))
        ));
        let (mut client, server) = UnixStream::pair().unwrap();
        // Keep the peer object open for Darwin's SO_RCVTIMEO, but disallow replies.
        client.shutdown(std::net::Shutdown::Read).unwrap();
        write_envelope(&mut client, &start_request(2)).unwrap();
        client.shutdown(std::net::Shutdown::Write).unwrap();
        serve_connection(server, engine);
        assert_eq!(
            drops.load(Ordering::SeqCst),
            1,
            "connection resources and sessions must be dropped"
        );
    }

    #[test]
    fn malformed_frame_closes_only_its_connection() {
        let _lock = server_state_lock();
        use std::io::{Read, Write};

        let template = DaemonRuntime::open(dictionary_root()).unwrap();
        let (mut bad, server_bad) = UnixStream::pair().unwrap();
        let (mut healthy, server_healthy) = UnixStream::pair().unwrap();
        bad.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        healthy
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let bad_engine = template.for_connection();
        let healthy_engine = template.for_connection();
        let bad_worker = thread::spawn(move || serve_connection(server_bad, bad_engine));
        let healthy_worker =
            thread::spawn(move || serve_connection(server_healthy, healthy_engine));
        write_envelope(&mut healthy, &start_request(1)).unwrap();
        assert_state(&mut healthy, 1);
        let mut malformed = vec![0x80; 9];
        malformed.push(0x02); // The tenth byte cannot represent bits above u64.
        bad.write_all(&malformed).unwrap();
        let failure = read_envelope(&mut bad).unwrap();
        assert!(matches!(
            failure.body,
            Some(Body::Response(protocol::Response {
                payload: Some(ResponsePayload::ProtocolError(error)),
            })) if error.code == Code::InvalidPayload as i32
        ));
        assert_eq!(bad.read(&mut [0]).unwrap(), 0);
        bad_worker.join().unwrap();
        write_envelope(
            &mut healthy,
            &request(2, Payload::ResetSession(protocol::ResetSession {})),
        )
        .unwrap();
        assert_state(&mut healthy, 2);
        drop(healthy);
        healthy_worker.join().unwrap();
    }

    #[test]
    fn reaps_a_panicked_worker_and_keeps_serving_later_clients() {
        let _lock = server_state_lock();
        let template = DaemonRuntime::open(dictionary_root()).unwrap();
        let panicked = thread::spawn(|| panic!("synthetic connection worker panic"));
        while !panicked.is_finished() {
            thread::yield_now();
        }
        let mut workers = vec![panicked];
        reap_workers(&mut workers);
        assert!(workers.is_empty());

        let (mut client, server) = UnixStream::pair().unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let worker = thread::spawn(move || serve_connection(server, template.for_connection()));
        write_envelope(&mut client, &start_request(1)).unwrap();
        assert_state(&mut client, 1);
        drop(client);
        worker.join().unwrap();
    }

    #[test]
    fn sigint_stops_the_accept_loop_after_resetting_the_terminating_flag() {
        let _lock = server_state_lock();
        // A stale flag from an earlier run in this process must not skip the loop.
        TERMINATING.store(true, Ordering::Release);
        let root = TempDir::new().unwrap();
        let socket = root.path().join("beankey/daemon.sock");
        let server = DaemonServer::bind(
            DaemonRuntime::open(dictionary_root()).unwrap(),
            root.path(),
            "beankey/daemon.sock",
        )
        .unwrap();
        let (done, stopped) = std::sync::mpsc::channel();
        let worker = thread::spawn(move || {
            done.send(server.run()).unwrap();
        });
        let mut client = UnixStream::connect(&socket).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        write_envelope(&mut client, &start_request(1)).unwrap();
        assert_state(&mut client, 1);

        // SAFETY: the installed handler only performs a lock-free atomic store.
        unsafe {
            libc::raise(libc::SIGINT);
        }
        let result = stopped
            .recv_timeout(Duration::from_secs(10))
            .expect("SIGINT did not stop the daemon");
        assert!(result.is_ok());
        worker.join().unwrap();
        assert!(TERMINATING.load(Ordering::Acquire));
        assert!(!socket.exists());
        TERMINATING.store(false, Ordering::Release);
    }

    #[test]
    fn keeps_the_process_lock_until_the_drain_finishes() {
        let _lock = server_state_lock();
        let root = TempDir::new().unwrap();
        let socket = root.path().join("beankey/daemon.sock");
        let (entered, entered_rx) = std::sync::mpsc::channel();
        let (release, release_rx) = std::sync::mpsc::channel();
        let runtime = DaemonRuntime::open_with_zenz_model(
            dictionary_root(),
            Box::new(BlockingModel {
                entered,
                release: release_rx,
                blocked_once: false,
                active: Arc::new(AtomicUsize::new(0)),
                peak: Arc::new(AtomicUsize::new(0)),
                drops: Arc::new(AtomicUsize::new(0)),
            }),
        )
        .unwrap();
        let server = DaemonServer::bind(runtime, root.path(), "beankey/daemon.sock").unwrap();
        let (done, finished) = std::sync::mpsc::channel();
        let runner = thread::spawn(move || {
            done.send(server.run()).unwrap();
        });

        let mut client = UnixStream::connect(&socket).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        write_envelope(&mut client, &start_request(1)).unwrap();
        assert_state(&mut client, 1);
        write_envelope(
            &mut client,
            &request(
                2,
                Payload::KeyEvent(protocol::KeyEvent {
                    action: protocol::UserAction::Input as i32,
                    input: "はし".into(),
                    ..Default::default()
                }),
            ),
        )
        .unwrap();
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("zenz inference did not start");

        // SAFETY: the installed handler only performs a lock-free atomic store.
        unsafe {
            libc::raise(libc::SIGINT);
        }

        // Wait for shutdown to close the listener and remove the socket. The
        // worker is still blocked inside the model, so `run` is draining it and
        // cannot have released the lock yet.
        let deadline = Instant::now() + Duration::from_secs(10);
        while socket.exists() {
            assert!(
                Instant::now() < deadline,
                "shutdown did not remove the socket"
            );
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            matches!(
                DaemonServer::reserve(root.path(), "beankey/daemon.sock"),
                Err(ServerError::LockBusy)
            ),
            "the process lock must stay held while connection workers drain"
        );

        release.send(()).unwrap();
        let result = finished
            .recv_timeout(Duration::from_secs(10))
            .expect("the daemon did not finish draining");
        assert!(result.is_ok());
        runner.join().unwrap();
        drop(client);

        let reservation = DaemonServer::reserve(root.path(), "beankey/daemon.sock").unwrap();
        drop(reservation);
        assert!(!socket.exists());
        TERMINATING.store(false, Ordering::Release);
    }

    #[test]
    fn reserves_the_lock_without_publishing_an_unready_socket() {
        let root = TempDir::new().unwrap();
        let socket = root.path().join("beankey/daemon.sock");
        let reservation = DaemonServer::reserve(root.path(), "beankey/daemon.sock").unwrap();
        assert!(!socket.exists());
        assert!(matches!(
            DaemonServer::reserve(root.path(), "beankey/daemon.sock"),
            Err(ServerError::LockBusy)
        ));
        let endpoint =
            RuntimeEndpoint::bind(reservation.socket_path.clone(), reservation.uid).unwrap();
        assert!(UnixStream::connect(&socket).is_ok());
        assert!(matches!(
            DaemonServer::reserve(root.path(), "beankey/daemon.sock"),
            Err(ServerError::AlreadyRunning)
        ));
        drop(endpoint);
        assert!(!socket.exists());
        drop(reservation);

        let unused = DaemonServer::reserve(root.path(), "beankey/daemon.sock").unwrap();
        drop(unused);
        assert!(DaemonServer::reserve(root.path(), "beankey/daemon.sock").is_ok());
        assert!(!socket.exists());
    }

    #[test]
    fn records_the_owning_process_id_in_the_daemon_lock() {
        let root = TempDir::new().unwrap();
        let reservation = DaemonServer::reserve(root.path(), "beankey/daemon.sock").unwrap();

        let recorded = fs::read_to_string(root.path().join("beankey/daemon.lock")).unwrap();
        assert_eq!(recorded, format!("{}\n", std::process::id()));
        drop(reservation);
    }

    #[test]
    fn replaces_only_an_owned_stale_socket_and_sets_private_modes() {
        let root = TempDir::new().unwrap();
        let runtime = root.path().join("beankey");
        fs::create_dir(&runtime).unwrap();
        let stale_path = runtime.join("daemon.sock");
        drop(UnixListener::bind(&stale_path).unwrap());

        let reservation = DaemonServer::reserve(root.path(), "beankey/daemon.sock").unwrap();
        let endpoint =
            RuntimeEndpoint::bind(reservation.socket_path.clone(), reservation.uid).unwrap();
        let directory = fs::metadata(&runtime).unwrap();
        let socket = fs::symlink_metadata(&stale_path).unwrap();
        assert_eq!(directory.mode() & 0o777, 0o700);
        assert_eq!(socket.mode() & 0o777, 0o600);
        assert!(matches!(
            DaemonServer::reserve(root.path(), "beankey/daemon.sock"),
            Err(ServerError::AlreadyRunning)
        ));
        drop(endpoint);
        assert!(!stale_path.exists());
        drop(reservation);
    }

    #[test]
    fn refuses_to_remove_a_non_socket_runtime_path() {
        let root = TempDir::new().unwrap();
        let runtime = root.path().join("beankey");
        fs::create_dir(&runtime).unwrap();
        File::create(runtime.join("daemon.sock")).unwrap();

        assert!(matches!(
            DaemonServer::reserve(root.path(), "beankey/daemon.sock"),
            Err(ServerError::UnsafeSocket)
        ));
        assert!(runtime.join("daemon.sock").is_file());
    }

    #[test]
    fn rejects_socket_paths_outside_the_canonical_runtime_location() {
        let root = TempDir::new().unwrap();
        let runtime = DaemonRuntime::open(dictionary_root()).unwrap();
        assert!(matches!(
            DaemonServer::bind(runtime, root.path(), "../daemon.sock"),
            Err(ServerError::InvalidSocketPath)
        ));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn reads_the_uid_of_a_darwin_unix_socket_peer() {
        let (stream, _peer) = UnixStream::pair().unwrap();

        assert_eq!(peer_uid(&stream).unwrap(), effective_uid());
    }

    #[test]
    fn detects_a_peer_that_closed_its_socket() {
        let (client, server) = UnixStream::pair().unwrap();
        assert!(connection_is_alive(server.as_raw_fd()));
        drop(client);
        assert!(!connection_is_alive(server.as_raw_fd()));
    }

    #[test]
    fn flushes_learning_when_a_client_disconnects_without_end_session() {
        let _lock = server_state_lock();
        let state = TempDir::new().unwrap();
        let template = DaemonRuntime::open_with_learning(dictionary_root(), state.path()).unwrap();
        let (mut client, server) = UnixStream::pair().unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let engine = template.for_connection();
        let worker = thread::spawn(move || serve_connection(server, engine));

        write_envelope(&mut client, &start_request(1)).unwrap();
        assert_state(&mut client, 1);
        write_envelope(
            &mut client,
            &request(
                2,
                Payload::KeyEvent(protocol::KeyEvent {
                    action: protocol::UserAction::Input as i32,
                    input: "はし".into(),
                    ..Default::default()
                }),
            ),
        )
        .unwrap();
        assert_state(&mut client, 2);
        write_envelope(
            &mut client,
            &request(
                3,
                Payload::KeyEvent(protocol::KeyEvent {
                    action: protocol::UserAction::Enter as i32,
                    ..Default::default()
                }),
            ),
        )
        .unwrap();
        assert!(!assert_state(&mut client, 3).commit.is_empty());
        assert!(!state.path().join("memory.louds").exists());

        // Disconnect without EndSession; the connection worker must flush learning.
        drop(client);
        worker.join().unwrap();
        assert!(state.path().join("memory.louds").exists());
        let staged = fs::read_dir(state.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.ends_with(".2"))
            .collect::<Vec<_>>();
        assert!(staged.is_empty(), "staged files survived: {staged:?}");
    }

    #[test]
    fn closes_connections_above_the_configured_limit() {
        let _lock = server_state_lock();
        use std::io::Read;

        let runtime = TempDir::new().unwrap();
        let socket = runtime.path().join("beankey/daemon.sock");
        let server = DaemonServer::bind(
            DaemonRuntime::open(dictionary_root()).unwrap(),
            runtime.path(),
            "beankey/daemon.sock",
        )
        .unwrap();
        let worker = thread::spawn(move || server.run().unwrap());
        let mut clients = Vec::new();
        for _ in 0..MAX_CONNECTIONS {
            let mut stream = UnixStream::connect(&socket).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            write_envelope(&mut stream, &start_request(1)).unwrap();
            assert_state(&mut stream, 1);
            clients.push(stream);
        }

        let mut extra = UnixStream::connect(&socket).unwrap();
        extra
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut byte = [0_u8; 1];
        assert_eq!(
            extra.read(&mut byte).unwrap(),
            0,
            "over-capacity connection must be closed instead of served"
        );

        drop(extra);
        drop(clients);
        worker.join().unwrap();
        assert!(!socket.exists());
        TERMINATING.store(false, Ordering::Release);
    }
}
