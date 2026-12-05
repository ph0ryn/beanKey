use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::Command;
use std::thread;

use beankey_daemon::protocol::envelope::Body;
use beankey_daemon::protocol::protocol_error::Code;
use beankey_daemon::protocol::request::Payload;
use beankey_daemon::protocol::response::Payload as ResponsePayload;
use beankey_daemon::{
    DaemonRuntime, DaemonServer, PROTOCOL_VERSION, protocol, read_envelope, write_envelope,
};
use prost::Message;
use tempfile::TempDir;

fn dictionary_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../converter/assets/dictionary/azookeyKanaKanji/Dictionary")
}

fn envelope(request_id: u64, payload: Payload) -> protocol::Envelope {
    protocol::Envelope {
        protocol_version: PROTOCOL_VERSION,
        request_id,
        session_id: "shared-external-id".into(),
        body: Some(Body::Request(protocol::Request {
            payload: Some(payload),
        })),
    }
}

fn request(stream: &mut UnixStream, envelope: protocol::Envelope) -> protocol::StateResponse {
    write_envelope(stream, &envelope).unwrap();
    match read_envelope(stream).unwrap().body.unwrap() {
        Body::Response(response) => match response.payload.unwrap() {
            ResponsePayload::StateResponse(state) => state,
            ResponsePayload::ProtocolError(error) => {
                panic!("protocol error: {}", error.message)
            }
        },
        _ => panic!("unexpected daemon response body"),
    }
}

#[test]
fn serves_isolated_connections_and_exits_after_the_last_disconnect() {
    let runtime = TempDir::new().unwrap();
    let socket = runtime.path().join("beankey/daemon.sock");
    let server = DaemonServer::bind(
        DaemonRuntime::open(dictionary_root()).unwrap(),
        runtime.path(),
        "beankey/daemon.sock",
    )
    .unwrap();
    let worker = thread::spawn(move || server.run().unwrap());
    let mut first = UnixStream::connect(&socket).unwrap();
    let mut second = UnixStream::connect(&socket).unwrap();

    for stream in [&mut first, &mut second] {
        request(
            stream,
            envelope(
                1,
                Payload::StartSession(protocol::StartSession {
                    surrounding_text: None,
                }),
            ),
        );
    }
    let first_state = request(
        &mut first,
        envelope(
            2,
            Payload::KeyEvent(protocol::KeyEvent {
                action: protocol::UserAction::Input as i32,
                input: "あ".into(),
                ..Default::default()
            }),
        ),
    );
    let second_state = request(
        &mut second,
        envelope(
            2,
            Payload::KeyEvent(protocol::KeyEvent {
                action: protocol::UserAction::Input as i32,
                input: "い".into(),
                ..Default::default()
            }),
        ),
    );
    assert_eq!(first_state.preedit, "あ");
    assert_eq!(second_state.preedit, "い");

    drop(first);
    drop(second);
    worker.join().unwrap();
    assert!(!socket.exists());
}

#[test]
fn duplicate_launch_checks_the_lock_before_opening_resources() {
    let runtime = TempDir::new().unwrap();
    let socket = runtime.path().join("beankey/daemon.sock");
    let owner = DaemonServer::bind(
        DaemonRuntime::open(dictionary_root()).unwrap(),
        runtime.path(),
        "beankey/daemon.sock",
    )
    .unwrap();
    let config = runtime.path().join("config.toml");
    fs::write(&config, "").unwrap();
    beankey_daemon::DaemonConfig::load(&config).unwrap();
    let learning = runtime.path().join("learning");
    let models = runtime.path().join("models");
    let launch = || {
        Command::new(env!("CARGO_BIN_EXE_beankey-daemon"))
            .arg("--config")
            .arg(&config)
            .arg("--runtime-root")
            .arg(runtime.path())
            .arg("--learning-directory")
            .arg(&learning)
            .arg("--models-directory")
            .arg(&models)
            .output()
            .unwrap()
    };
    let duplicate = launch();
    assert!(
        duplicate.status.success(),
        "duplicate daemon opened resources: {}",
        String::from_utf8_lossy(&duplicate.stderr)
    );
    assert!(!learning.exists());
    assert!(UnixStream::connect(&socket).is_ok());
    drop(owner);
    assert!(!socket.exists());

    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .open(runtime.path().join("beankey/daemon.lock"))
        .unwrap();
    // SAFETY: flock receives this live file descriptor and retains no pointers.
    assert_eq!(
        unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
        0
    );
    let initializing_duplicate = launch();
    assert!(!initializing_duplicate.status.success());
    assert!(
        String::from_utf8_lossy(&initializing_duplicate.stderr)
            .contains("daemon lock is held but its socket is unavailable"),
        "initializing duplicate opened resources: {}",
        String::from_utf8_lossy(&initializing_duplicate.stderr)
    );
    assert!(!learning.exists());
    assert!(!socket.exists());
}

#[test]
fn rejects_a_v1_envelope_with_an_unsupported_version_error() {
    let runtime = TempDir::new().unwrap();
    let socket = runtime.path().join("beankey/daemon.sock");
    let server = DaemonServer::bind(
        DaemonRuntime::open(dictionary_root()).unwrap(),
        runtime.path(),
        "beankey/daemon.sock",
    )
    .unwrap();
    let worker = thread::spawn(move || server.run().unwrap());
    let mut stream = UnixStream::connect(&socket).unwrap();
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .unwrap();

    // A v1 peer frames an Envelope with protocol_version = 1 even though the
    // v2 daemon only decodes v2 bodies.
    let v1 = protocol::Envelope {
        protocol_version: 1,
        request_id: 7,
        session_id: "v1-peer".into(),
        body: Some(Body::Request(protocol::Request {
            payload: Some(Payload::ResetSession(protocol::ResetSession {})),
        })),
    };
    let payload = v1.encode_to_vec();
    let mut size = payload.len();
    let mut prefix = Vec::new();
    loop {
        let mut byte = u8::try_from(size & 0x7f).unwrap();
        size >>= 7;
        if size != 0 {
            byte |= 0x80;
        }
        prefix.push(byte);
        if size == 0 {
            break;
        }
    }
    stream.write_all(&prefix).unwrap();
    stream.write_all(&payload).unwrap();

    let reply = read_envelope(&mut stream).unwrap();
    assert_eq!(reply.protocol_version, PROTOCOL_VERSION);
    assert_eq!(reply.request_id, 0);
    assert!(reply.session_id.is_empty());
    match reply.body {
        Some(Body::Response(response)) => match response.payload {
            Some(ResponsePayload::ProtocolError(error)) => {
                assert_eq!(error.code, Code::UnsupportedVersion as i32);
                assert!(error.message.contains('1'));
            }
            other => panic!("unexpected response payload: {other:?}"),
        },
        other => panic!("unexpected response body: {other:?}"),
    }
    let mut trailing = [0_u8; 1];
    assert_eq!(stream.read(&mut trailing).unwrap(), 0);
    drop(stream);
    worker.join().unwrap();
}
