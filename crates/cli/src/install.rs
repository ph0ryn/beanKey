//! Download, verify, and atomically install the fixed models.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use crate::CliError;
use crate::spec::{ArchiveSpec, FileSpec, InstallSpec};

const COPY_BUFFER_SIZE: usize = 64 * 1024;

/// Whether `install` changed the models directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallOutcome {
    AlreadyInstalled,
    Installed,
}

/// Integrity of one fixed target inside the models directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetStatus {
    Installed,
    NotInstalled,
    Corrupt,
}

impl std::fmt::Display for TargetStatus {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Installed => formatter.write_str("installed"),
            Self::NotInstalled => formatter.write_str("not installed"),
            Self::Corrupt => formatter.write_str("corrupt"),
        }
    }
}

/// Checks whether a target is completely installed with the expected hashes.
pub fn status(spec: &InstallSpec<'_>, models_directory: &Path) -> Result<TargetStatus, CliError> {
    match spec {
        InstallSpec::File(spec) => file_status(spec, models_directory),
        InstallSpec::Archive(spec) => archive_status(spec, models_directory),
    }
}

/// Installs a target unless every destination file is already valid.
pub fn install(
    spec: &InstallSpec<'_>,
    models_directory: &Path,
) -> Result<InstallOutcome, CliError> {
    if status(spec, models_directory)? == TargetStatus::Installed {
        return Ok(InstallOutcome::AlreadyInstalled);
    }
    match spec {
        InstallSpec::File(spec) => install_file(spec, models_directory),
        InstallSpec::Archive(spec) => install_archive(spec, models_directory),
    }?;
    Ok(InstallOutcome::Installed)
}

fn file_status(spec: &FileSpec<'_>, models_directory: &Path) -> Result<TargetStatus, CliError> {
    let path = models_directory.join(spec.directory).join(spec.file_name);
    match fs::metadata(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(TargetStatus::NotInstalled),
        Err(error) => Err(error.into()),
        Ok(metadata) if !metadata.is_file() => Ok(TargetStatus::Corrupt),
        Ok(_) => {
            if sha256_file(&path)? == spec.sha256 {
                Ok(TargetStatus::Installed)
            } else {
                Ok(TargetStatus::Corrupt)
            }
        }
    }
}

fn archive_status(
    spec: &ArchiveSpec<'_>,
    models_directory: &Path,
) -> Result<TargetStatus, CliError> {
    let directory = models_directory.join(spec.directory);
    match fs::metadata(&directory) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(TargetStatus::NotInstalled);
        }
        Err(error) => return Err(error.into()),
        Ok(metadata) if !metadata.is_dir() => return Ok(TargetStatus::Corrupt),
        Ok(_) => {}
    }

    let mut present = 0;
    let mut all_valid = true;
    for file in spec.files {
        let path = directory.join(file.name);
        match fs::metadata(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
            Ok(metadata) if !metadata.is_file() => {
                present += 1;
                all_valid = false;
            }
            Ok(_) => {
                present += 1;
                if sha256_file(&path)? != file.sha256 {
                    all_valid = false;
                }
            }
        }
    }

    Ok(if present == 0 {
        TargetStatus::NotInstalled
    } else if present == spec.files.len() && all_valid {
        TargetStatus::Installed
    } else {
        TargetStatus::Corrupt
    })
}

fn install_file(spec: &FileSpec<'_>, models_directory: &Path) -> Result<(), CliError> {
    let directory = models_directory.join(spec.directory);
    fs::create_dir_all(&directory)?;
    let destination = directory.join(spec.file_name);
    let temporary = directory.join(format!(".{}.tmp-{}", spec.file_name, unique_suffix()));
    let cleanup = Cleanup::new(temporary.clone());

    download(spec.url, &temporary, Some(spec.sha256))?;
    fs::rename(&temporary, &destination)?;
    cleanup.disarm();
    Ok(())
}

fn install_archive(spec: &ArchiveSpec<'_>, models_directory: &Path) -> Result<(), CliError> {
    fs::create_dir_all(models_directory)?;
    let suffix = unique_suffix();
    let staging = models_directory.join(format!(".{}-staging-{suffix}", spec.directory));
    fs::create_dir(&staging)?;
    let staging_cleanup = Cleanup::new(staging.clone());

    let archive_path = staging.join(".download.zip");
    download(spec.url, &archive_path, None)?;
    extract(spec, &archive_path, &staging)?;
    fs::remove_file(&archive_path)?;

    let destination = models_directory.join(spec.directory);
    let backup_path = models_directory.join(format!(".{}-backup-{suffix}", spec.directory));
    let mut backup = if destination.exists() {
        fs::rename(&destination, &backup_path)?;
        Some(Cleanup::new(backup_path))
    } else {
        None
    };

    if let Err(installed) = fs::rename(&staging, &destination) {
        if let Some(previous) = backup.take() {
            if let Err(restore) = fs::rename(previous.path(), &destination) {
                let backup = previous.path().display().to_string();
                previous.disarm();
                return Err(CliError::RestoreFailed {
                    installed,
                    restore,
                    backup,
                });
            }
            previous.disarm();
        }
        return Err(installed.into());
    }
    staging_cleanup.disarm();
    if let Some(previous) = backup {
        previous.remove()?;
    }
    Ok(())
}

fn download(url: &str, destination: &Path, expected_sha256: Option<&str>) -> Result<(), CliError> {
    let config = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build();
    let agent = ureq::Agent::new_with_config(config);
    let mut response = agent.get(url).call().map_err(CliError::Http)?;
    let status = response.status().as_u16();
    if status != 200 {
        return Err(CliError::HttpStatus(status));
    }
    let actual = write_stream(response.body_mut().as_reader(), destination)?;
    if let Some(expected) = expected_sha256 {
        verify(expected, &actual, url)?;
    }
    Ok(())
}

fn extract(spec: &ArchiveSpec<'_>, archive_path: &Path, staging: &Path) -> Result<(), CliError> {
    let file = File::open(archive_path)?;
    let mut archive = zip::ZipArchive::new(file)?;
    for expected in spec.files {
        let entry_name = format!("{}{}", spec.prefix, expected.name);
        let mut entry = archive.by_name(&entry_name).map_err(|error| match error {
            zip::result::ZipError::FileNotFound => {
                CliError::MissingArchiveEntry(entry_name.clone())
            }
            error => CliError::Zip(error),
        })?;
        let actual = write_stream(&mut entry, &staging.join(expected.name))?;
        verify(expected.sha256, &actual, &entry_name)?;
    }
    Ok(())
}

/// Streams `reader` into `path`, returning the SHA-256 of the written bytes.
fn write_stream(mut reader: impl Read, path: &Path) -> Result<String, CliError> {
    let mut file = File::create(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; COPY_BUFFER_SIZE];
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        file.write_all(&buffer[..read])?;
    }
    file.sync_all()?;
    Ok(to_hex(&hasher.finalize()))
}

fn sha256_file(path: &Path) -> Result<String, CliError> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; COPY_BUFFER_SIZE];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(to_hex(&hasher.finalize()))
}

fn verify(expected: &str, actual: &str, source: &str) -> Result<(), CliError> {
    if expected == actual {
        return Ok(());
    }
    Err(CliError::HashMismatch {
        source: source.to_owned(),
        expected: expected.to_owned(),
        actual: actual.to_owned(),
    })
}

fn to_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;

    let mut hex = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(hex, "{byte:02x}").expect("writing to a String cannot fail");
    }
    hex
}

fn unique_suffix() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    format!("{}-{nanos}-{counter}", std::process::id())
}

/// Removes a partially written file or staging directory unless disarmed.
struct Cleanup {
    path: PathBuf,
    armed: bool,
}

impl Cleanup {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn disarm(mut self) {
        self.armed = false;
    }

    fn remove(mut self) -> io::Result<()> {
        self.armed = false;
        remove_path(&self.path)
    }
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        if self.armed {
            let _ = remove_path(&self.path);
        }
    }
}

fn remove_path(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
        Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
    }
}

#[cfg(test)]
mod tests {
    use super::{InstallOutcome, InstallSpec, TargetStatus, install, sha256_file, status, to_hex};
    use crate::CliError;
    use crate::spec::{ArchiveFile, ArchiveSpec, FileSpec};
    use sha2::{Digest, Sha256};
    use std::io::{BufRead, BufReader, Write};
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::thread::{self, JoinHandle};
    use tempfile::TempDir;

    const ARCHIVE_PREFIX: &str = "input_n5_lm_v1/";
    const ARCHIVE_NAMES: [&str; 5] = [
        "lm_c_abc.marisa",
        "lm_c_bc.marisa",
        "lm_r_xbx.marisa",
        "lm_u_abx.marisa",
        "lm_u_xbc.marisa",
    ];

    struct Reply {
        status: u16,
        body: Vec<u8>,
    }

    impl Reply {
        fn ok(body: impl Into<Vec<u8>>) -> Self {
            Self {
                status: 200,
                body: body.into(),
            }
        }

        fn status(status: u16) -> Self {
            Self {
                status,
                body: Vec::new(),
            }
        }
    }

    /// Serves one canned reply per request and counts how often it was asked.
    struct TestServer {
        address: SocketAddr,
        requests: Arc<AtomicUsize>,
        shutdown: Arc<AtomicBool>,
        thread: Option<JoinHandle<()>>,
    }

    impl TestServer {
        fn start(reply: Reply) -> Self {
            let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let address = listener.local_addr().unwrap();
            let requests = Arc::new(AtomicUsize::new(0));
            let shutdown = Arc::new(AtomicBool::new(false));
            let reply = Arc::new(reply);
            let requests_for_thread = Arc::clone(&requests);
            let shutdown_for_thread = Arc::clone(&shutdown);
            let thread = thread::spawn(move || {
                for stream in listener.incoming() {
                    if shutdown_for_thread.load(Ordering::Acquire) {
                        break;
                    }
                    let Ok(mut stream) = stream else {
                        break;
                    };
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    drain_request(&mut reader);
                    requests_for_thread.fetch_add(1, Ordering::AcqRel);
                    write_response(&mut stream, &reply);
                }
            });
            Self {
                address,
                requests,
                shutdown,
                thread: Some(thread),
            }
        }

        fn url(&self, path: &str) -> String {
            format!("http://{}{path}", self.address)
        }

        fn request_count(&self) -> usize {
            self.requests.load(Ordering::Acquire)
        }
    }

    impl Drop for TestServer {
        fn drop(&mut self) {
            self.shutdown.store(true, Ordering::Release);
            let _ = TcpStream::connect(self.address);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    fn drain_request(reader: &mut BufReader<TcpStream>) {
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) if line == "\r\n" => break,
                Ok(_) => {}
            }
        }
    }

    fn write_response(stream: &mut TcpStream, reply: &Reply) {
        let head = format!(
            "HTTP/1.1 {} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            reply.status,
            reply.body.len()
        );
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(&reply.body);
        let _ = stream.flush();
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        to_hex(Sha256::digest(bytes).as_ref())
    }

    fn zip_bytes(entries: &[(String, &[u8])]) -> Vec<u8> {
        let mut buffer = std::io::Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut buffer);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            for (name, contents) in entries {
                writer.start_file(name.as_str(), options).unwrap();
                writer.write_all(contents).unwrap();
            }
            writer.finish().unwrap();
        }
        buffer.into_inner()
    }

    fn entries(directory: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn file_spec<'a>(url: &'a str, sha256: &'a str) -> FileSpec<'a> {
        FileSpec {
            url,
            directory: "zenzai",
            file_name: "model.gguf",
            sha256,
        }
    }

    fn archive_entries(contents: &[Vec<u8>]) -> Vec<(String, &[u8])> {
        ARCHIVE_NAMES
            .iter()
            .zip(contents)
            .map(|(name, contents)| (format!("{ARCHIVE_PREFIX}{name}"), contents.as_slice()))
            .collect()
    }

    fn archive_hashes(contents: &[impl AsRef<[u8]>]) -> Vec<String> {
        contents
            .iter()
            .map(|contents| sha256_hex(contents.as_ref()))
            .collect()
    }

    fn archive_files<'a>(hashes: &'a [String]) -> Vec<ArchiveFile<'a>> {
        ARCHIVE_NAMES
            .iter()
            .zip(hashes)
            .map(|(name, sha256)| ArchiveFile { name, sha256 })
            .collect()
    }

    fn write_archive_destination(models_directory: &Path, contents: &[impl AsRef<[u8]>]) {
        let directory = models_directory.join("lm-typo");
        std::fs::create_dir_all(&directory).unwrap();
        for (name, contents) in ARCHIVE_NAMES.iter().zip(contents) {
            std::fs::write(directory.join(name), contents.as_ref()).unwrap();
        }
    }

    #[test]
    fn installs_a_single_file_after_verifying_its_hash() {
        let models = TempDir::new().unwrap();
        let contents = b"model bytes".to_vec();
        let server = TestServer::start(Reply::ok(contents.clone()));
        let url = server.url("/model.gguf");
        let sha256 = sha256_hex(&contents);
        let spec = InstallSpec::File(file_spec(&url, &sha256));

        assert_eq!(
            install(&spec, models.path()).unwrap(),
            InstallOutcome::Installed
        );
        assert_eq!(
            std::fs::read(models.path().join("zenzai/model.gguf")).unwrap(),
            contents
        );
        assert_eq!(entries(&models.path().join("zenzai")), ["model.gguf"]);
        assert_eq!(server.request_count(), 1);
    }

    #[test]
    fn skips_the_download_when_the_file_is_already_valid() {
        let models = TempDir::new().unwrap();
        let contents = b"model bytes".to_vec();
        let server = TestServer::start(Reply::ok(contents.clone()));
        let url = server.url("/model.gguf");
        let sha256 = sha256_hex(&contents);
        std::fs::create_dir_all(models.path().join("zenzai")).unwrap();
        std::fs::write(models.path().join("zenzai/model.gguf"), &contents).unwrap();
        let spec = InstallSpec::File(file_spec(&url, &sha256));

        assert_eq!(
            install(&spec, models.path()).unwrap(),
            InstallOutcome::AlreadyInstalled
        );
        assert_eq!(server.request_count(), 0);
        assert_eq!(
            std::fs::read(models.path().join("zenzai/model.gguf")).unwrap(),
            contents
        );
    }

    #[test]
    fn a_hash_mismatch_leaves_no_file_behind() {
        let models = TempDir::new().unwrap();
        let server = TestServer::start(Reply::ok(b"tampered".to_vec()));
        let url = server.url("/model.gguf");
        let sha256 = sha256_hex(b"expected");
        let spec = InstallSpec::File(file_spec(&url, &sha256));

        let error = install(&spec, models.path()).unwrap_err();
        assert!(matches!(error, CliError::HashMismatch { .. }), "{error}");
        assert!(!models.path().join("zenzai/model.gguf").exists());
        assert!(entries(&models.path().join("zenzai")).is_empty());
        assert_eq!(server.request_count(), 1);
    }

    #[test]
    fn a_failed_update_keeps_the_previous_file() {
        let models = TempDir::new().unwrap();
        let server = TestServer::start(Reply::ok(b"tampered".to_vec()));
        let url = server.url("/model.gguf");
        let sha256 = sha256_hex(b"expected");
        std::fs::create_dir_all(models.path().join("zenzai")).unwrap();
        std::fs::write(models.path().join("zenzai/model.gguf"), b"previous").unwrap();
        let spec = InstallSpec::File(file_spec(&url, &sha256));

        assert!(install(&spec, models.path()).is_err());
        assert_eq!(
            std::fs::read(models.path().join("zenzai/model.gguf")).unwrap(),
            b"previous"
        );
        assert_eq!(entries(&models.path().join("zenzai")), ["model.gguf"]);
    }

    #[test]
    fn a_non_200_response_fails_before_writing_anything() {
        let models = TempDir::new().unwrap();
        let server = TestServer::start(Reply::status(404));
        let url = server.url("/model.gguf");
        let sha256 = sha256_hex(b"model bytes");
        let spec = InstallSpec::File(file_spec(&url, &sha256));

        let error = install(&spec, models.path()).unwrap_err();
        assert!(
            matches!(error, CliError::HttpStatus(404)),
            "unexpected error: {error}"
        );
        assert!(!models.path().join("zenzai/model.gguf").exists());
        assert!(entries(&models.path().join("zenzai")).is_empty());
    }

    #[test]
    fn installs_and_extracts_an_archive_replacing_the_previous_directory() {
        let models = TempDir::new().unwrap();
        let contents: Vec<Vec<u8>> = (0..ARCHIVE_NAMES.len())
            .map(|index| format!("marisa contents {index}").into_bytes())
            .collect();
        let server = TestServer::start(Reply::ok(zip_bytes(&archive_entries(&contents))));
        let url = server.url("/input_n5_lm_v1.zip");
        let hashes = archive_hashes(&contents);
        let files = archive_files(&hashes);
        let spec = InstallSpec::Archive(ArchiveSpec {
            url: &url,
            directory: "lm-typo",
            prefix: ARCHIVE_PREFIX,
            files: &files,
        });
        write_archive_destination(models.path(), &[b"stale"; 5]);
        std::fs::write(models.path().join("lm-typo/obsolete.marisa"), b"old").unwrap();

        assert_eq!(
            install(&spec, models.path()).unwrap(),
            InstallOutcome::Installed
        );
        for (name, contents) in ARCHIVE_NAMES.iter().zip(&contents) {
            assert_eq!(
                std::fs::read(models.path().join("lm-typo").join(name)).unwrap(),
                *contents
            );
        }
        assert_eq!(entries(&models.path().join("lm-typo")), ARCHIVE_NAMES);
        assert_eq!(entries(models.path()), ["lm-typo"]);
        assert_eq!(server.request_count(), 1);
        assert_eq!(
            install(&spec, models.path()).unwrap(),
            InstallOutcome::AlreadyInstalled
        );
        assert_eq!(server.request_count(), 1);
    }

    #[test]
    fn a_corrupt_archive_keeps_the_previous_directory() {
        let models = TempDir::new().unwrap();
        let server = TestServer::start(Reply::ok(b"not a zip".to_vec()));
        let url = server.url("/input_n5_lm_v1.zip");
        let hashes = archive_hashes(&[b"expected"; 5]);
        let files = archive_files(&hashes);
        let spec = InstallSpec::Archive(ArchiveSpec {
            url: &url,
            directory: "lm-typo",
            prefix: ARCHIVE_PREFIX,
            files: &files,
        });
        write_archive_destination(models.path(), &[b"previous"; 5]);

        let error = install(&spec, models.path()).unwrap_err();
        assert!(
            matches!(error, CliError::Zip(_)),
            "unexpected error: {error}"
        );
        for name in ARCHIVE_NAMES {
            assert_eq!(
                std::fs::read(models.path().join("lm-typo").join(name)).unwrap(),
                b"previous"
            );
        }
        assert_eq!(entries(models.path()), ["lm-typo"]);
    }

    #[test]
    fn an_archive_missing_a_fixed_entry_fails_without_installing() {
        let models = TempDir::new().unwrap();
        let contents: Vec<Vec<u8>> = (0..ARCHIVE_NAMES.len() - 1)
            .map(|index| format!("marisa contents {index}").into_bytes())
            .collect();
        let mut zip_entries = Vec::new();
        for (name, contents) in ARCHIVE_NAMES.iter().zip(&contents) {
            zip_entries.push((format!("{ARCHIVE_PREFIX}{name}"), contents.as_slice()));
        }
        let server = TestServer::start(Reply::ok(zip_bytes(&zip_entries)));
        let url = server.url("/input_n5_lm_v1.zip");
        let all_contents: Vec<Vec<u8>> = (0..ARCHIVE_NAMES.len())
            .map(|index| format!("marisa contents {index}").into_bytes())
            .collect();
        let hashes = archive_hashes(&all_contents);
        let files = archive_files(&hashes);
        let spec = InstallSpec::Archive(ArchiveSpec {
            url: &url,
            directory: "lm-typo",
            prefix: ARCHIVE_PREFIX,
            files: &files,
        });

        let error = install(&spec, models.path()).unwrap_err();
        assert!(
            matches!(&error, CliError::MissingArchiveEntry(name) if name == "input_n5_lm_v1/lm_u_xbc.marisa"),
            "unexpected error: {error}"
        );
        assert!(!models.path().join("lm-typo").exists());
        assert!(entries(models.path()).is_empty());
    }

    #[test]
    fn an_archive_file_with_the_wrong_hash_fails_without_installing() {
        let models = TempDir::new().unwrap();
        let expected: Vec<Vec<u8>> = (0..ARCHIVE_NAMES.len())
            .map(|index| format!("marisa contents {index}").into_bytes())
            .collect();
        let mut tampered = expected.clone();
        tampered[3] = b"tampered contents".to_vec();
        let server = TestServer::start(Reply::ok(zip_bytes(&archive_entries(&tampered))));
        let url = server.url("/input_n5_lm_v1.zip");
        let hashes = archive_hashes(&expected);
        let files = archive_files(&hashes);
        let spec = InstallSpec::Archive(ArchiveSpec {
            url: &url,
            directory: "lm-typo",
            prefix: ARCHIVE_PREFIX,
            files: &files,
        });
        write_archive_destination(models.path(), &[b"previous"; 5]);

        let error = install(&spec, models.path()).unwrap_err();
        assert!(matches!(error, CliError::HashMismatch { .. }), "{error}");
        for name in ARCHIVE_NAMES {
            assert_eq!(
                std::fs::read(models.path().join("lm-typo").join(name)).unwrap(),
                b"previous"
            );
        }
        assert_eq!(entries(models.path()), ["lm-typo"]);
    }

    #[test]
    fn file_status_distinguishes_installed_missing_and_corrupt() {
        let models = TempDir::new().unwrap();
        let contents = b"model bytes".to_vec();
        let sha256 = sha256_hex(&contents);
        let spec = InstallSpec::File(file_spec("https://example.invalid/model.gguf", &sha256));
        assert_eq!(
            status(&spec, models.path()).unwrap(),
            TargetStatus::NotInstalled
        );

        std::fs::create_dir_all(models.path().join("zenzai")).unwrap();
        std::fs::write(models.path().join("zenzai/model.gguf"), b"wrong").unwrap();
        assert_eq!(status(&spec, models.path()).unwrap(), TargetStatus::Corrupt);

        std::fs::write(models.path().join("zenzai/model.gguf"), &contents).unwrap();
        assert_eq!(
            status(&spec, models.path()).unwrap(),
            TargetStatus::Installed
        );
        assert_eq!(
            sha256_file(&models.path().join("zenzai/model.gguf")).unwrap(),
            sha256
        );
    }

    #[test]
    fn archive_status_requires_the_complete_verified_set() {
        let models = TempDir::new().unwrap();
        let contents: Vec<Vec<u8>> = (0..ARCHIVE_NAMES.len())
            .map(|index| format!("marisa contents {index}").into_bytes())
            .collect();
        let hashes = archive_hashes(&contents);
        let files = archive_files(&hashes);
        let spec = InstallSpec::Archive(ArchiveSpec {
            url: "https://example.invalid/input_n5_lm_v1.zip",
            directory: "lm-typo",
            prefix: ARCHIVE_PREFIX,
            files: &files,
        });
        assert_eq!(
            status(&spec, models.path()).unwrap(),
            TargetStatus::NotInstalled
        );

        write_archive_destination(models.path(), &[b"stale"; 5]);
        assert_eq!(status(&spec, models.path()).unwrap(), TargetStatus::Corrupt);

        let directory = models.path().join("lm-typo");
        for (name, contents) in ARCHIVE_NAMES.iter().zip(&contents) {
            std::fs::write(directory.join(name), contents).unwrap();
        }
        assert_eq!(
            status(&spec, models.path()).unwrap(),
            TargetStatus::Installed
        );

        std::fs::remove_file(directory.join("lm_u_xbc.marisa")).unwrap();
        assert_eq!(status(&spec, models.path()).unwrap(), TargetStatus::Corrupt);
    }

    #[test]
    fn a_status_of_a_directory_where_a_file_is_expected_is_corrupt() {
        let models = TempDir::new().unwrap();
        let sha256 = sha256_hex(b"model bytes");
        let spec = InstallSpec::File(file_spec("https://example.invalid/model.gguf", &sha256));
        std::fs::create_dir_all(models.path().join("zenzai/model.gguf")).unwrap();
        assert_eq!(status(&spec, models.path()).unwrap(), TargetStatus::Corrupt);
    }

    #[test]
    fn extracts_only_the_verified_fixed_entries() {
        let models = TempDir::new().unwrap();
        let contents: Vec<Vec<u8>> = (0..ARCHIVE_NAMES.len())
            .map(|index| format!("marisa contents {index}").into_bytes())
            .collect();
        let mut zip_entries = archive_entries(&contents);
        zip_entries.push(("input_n5_lm_v1/README.txt".to_owned(), b"ignored"));
        let server = TestServer::start(Reply::ok(zip_bytes(&zip_entries)));
        let url = server.url("/input_n5_lm_v1.zip");
        let hashes = archive_hashes(&contents);
        let files = archive_files(&hashes);
        let spec = InstallSpec::Archive(ArchiveSpec {
            url: &url,
            directory: "lm-typo",
            prefix: ARCHIVE_PREFIX,
            files: &files,
        });

        assert_eq!(
            install(&spec, models.path()).unwrap(),
            InstallOutcome::Installed
        );
        assert_eq!(entries(&models.path().join("lm-typo")), ARCHIVE_NAMES);
        let zip = std::fs::read(models.path().join("lm-typo").join("README.txt"));
        assert!(zip.is_err());
    }
}
