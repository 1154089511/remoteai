//! Authenticated loopback WebDAV bridge for a single selected local project.
//! The VM reaches this listener only through an authenticated reverse SSH forward.
use std::{
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    net::SocketAddr,
    path::{Component, Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use rand::RngCore;
use tempfile::NamedTempFile;
use tiny_http::{Header, Request, Response, ResponseBox, Server, StatusCode};

const MAX_CONNECTIONS: usize = 32;
const MAX_HEADER_BYTES: usize = 32 * 1024;
const DAV_HEADER: &str = "1, 2";

#[derive(Debug, thiserror::Error)]
pub(crate) enum DavError {
    #[error("The project folder is not available")]
    InvalidRoot,
    #[error("Could not start the local file bridge")]
    Start,
}

/// Owns a random-password WebDAV endpoint restricted to one real local directory.
pub(crate) struct WebDavBridge {
    server: Arc<Server>,
    address: SocketAddr,
    password: String,
    stopped: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl WebDavBridge {
    pub(crate) fn start(root: &Path) -> Result<Self, DavError> {
        let metadata = fs::symlink_metadata(root).map_err(|_| DavError::InvalidRoot)?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return Err(DavError::InvalidRoot);
        }
        let root = root.canonicalize().map_err(|_| DavError::InvalidRoot)?;
        if root.parent().is_none() || !root.is_dir() {
            return Err(DavError::InvalidRoot);
        }
        let server = Arc::new(Server::http("127.0.0.1:0").map_err(|_| DavError::Start)?);
        let address = server.server_addr().to_ip().ok_or(DavError::Start)?;
        if !address.ip().is_loopback() {
            return Err(DavError::Start);
        }
        let mut password = [0u8; 24];
        rand::rng().fill_bytes(&mut password);
        let password: String = password.iter().map(|byte| format!("{byte:02x}")).collect();
        let stopped = Arc::new(AtomicBool::new(false));
        let worker_server = server.clone();
        let worker_stopped = stopped.clone();
        let worker_password = password.clone();
        let worker_root = root.clone();
        let worker = thread::Builder::new()
            .name("remoteai-webdav".into())
            .spawn(move || serve(worker_server, worker_root, worker_password, worker_stopped))
            .map_err(|_| DavError::Start)?;
        Ok(Self {
            server,
            address,
            password,
            stopped,
            worker: Some(worker),
        })
    }

    pub(crate) fn address(&self) -> SocketAddr {
        self.address
    }

    pub(crate) fn password(&self) -> &str {
        &self.password
    }
}

impl Drop for WebDavBridge {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        self.server.unblock();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        self.password.clear();
    }
}

fn serve(server: Arc<Server>, root: PathBuf, password: String, stopped: Arc<AtomicBool>) {
    let active = Arc::new(AtomicUsize::new(0));
    while !stopped.load(Ordering::Acquire) {
        let request = match server.recv_timeout(Duration::from_millis(200)) {
            Ok(Some(request)) => request,
            Ok(None) => continue,
            Err(_) if stopped.load(Ordering::Acquire) => break,
            Err(_) => continue,
        };
        if request
            .headers()
            .iter()
            .map(|header| header.field.as_str().len() + header.value.as_str().len())
            .sum::<usize>()
            > MAX_HEADER_BYTES
        {
            let _ = request.respond(response(StatusCode(431), ""));
            continue;
        }
        if active
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                (count < MAX_CONNECTIONS).then_some(count + 1)
            })
            .is_err()
        {
            let _ = request.respond(response(StatusCode(503), ""));
            continue;
        }
        let request_counter = active.clone();
        let request_root = root.clone();
        let request_password = password.clone();
        let spawned = thread::Builder::new()
            .name("remoteai-webdav-request".into())
            .spawn(move || {
                let _count = ActiveRequest(request_counter);
                handle(request, &request_root, &request_password);
            });
        if spawned.is_err() {
            active.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

struct ActiveRequest(Arc<AtomicUsize>);
impl Drop for ActiveRequest {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn handle(mut request: Request, root: &Path, password: &str) {
    if !authorized(&request, password) {
        let mut reply = response(StatusCode(401), "");
        let _ = reply.add_header(header(
            "WWW-Authenticate",
            "Basic realm=\"Remote AI project\"",
        ));
        let _ = request.respond(reply);
        return;
    }
    let method = request.method().as_str();
    let Ok(raw) = resolved_path(root, request.url()) else {
        let _ = request.respond(response(StatusCode(403), ""));
        return;
    };
    let reply = match method {
        "OPTIONS" => response(StatusCode(200), "").with_header(header(
            "Allow",
            "OPTIONS, PROPFIND, GET, HEAD, PUT, MKCOL, DELETE, MOVE, COPY, LOCK, UNLOCK, PROPPATCH",
        )),
        "PROPFIND" => propfind(&request, &raw),
        "GET" => get_file(&request, &raw, false),
        "HEAD" => get_file(&request, &raw, true),
        "PUT" => put_file(&mut request, root, &raw),
        "MKCOL" => make_collection(root, &raw),
        "DELETE" => delete_path(root, &raw),
        "MOVE" => transfer_path(&request, root, &raw, true),
        "COPY" => transfer_path(&request, root, &raw, false),
        "LOCK" => lock_reply(),
        "UNLOCK" | "PROPPATCH" => response(StatusCode(204), ""),
        _ => response(StatusCode(405), ""),
    };
    let _ = request.respond(reply.with_header(header("DAV", DAV_HEADER)));
}

fn authorized(request: &Request, password: &str) -> bool {
    let expected = format!(
        "Basic {}",
        base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            format!("remoteai:{password}").as_bytes(),
        )
    );
    let supplied = request
        .headers()
        .iter()
        .find(|header| header.field.equiv("Authorization"))
        .map(|header| header.value.as_str())
        .unwrap_or_default()
        .as_bytes();
    let expected = expected.as_bytes();
    supplied.len() == expected.len()
        && supplied
            .iter()
            .zip(expected)
            .fold(0u8, |difference, (left, right)| difference | (left ^ right))
            == 0
}

/// Decode a DAV URL without allowing traversal, drive prefixes, alternate streams, or links.
fn resolved_path(root: &Path, raw_url: &str) -> io::Result<PathBuf> {
    let encoded = raw_url.split('?').next().unwrap_or_default();
    let decoded = percent_encoding::percent_decode_str(encoded)
        .decode_utf8()
        .map_err(|_| io::Error::new(io::ErrorKind::PermissionDenied, "invalid URL"))?;
    if decoded.contains(['\\', '\0']) || !decoded.starts_with("/m0") {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "invalid URL",
        ));
    }
    let suffix = &decoded[3..];
    if !suffix.is_empty() && !suffix.starts_with('/') {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "invalid URL",
        ));
    }
    let mut path = root.to_path_buf();
    for part in Path::new(suffix).components() {
        match part {
            Component::RootDir | Component::CurDir => {}
            Component::Normal(value) => path.push(value),
            Component::ParentDir | Component::Prefix(_) => {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "traversal"));
            }
        }
    }
    ensure_contained(root, &path, true)?;
    Ok(path)
}

/// Check every existing component so DAV cannot follow a project symlink or junction.
fn ensure_contained(root: &Path, path: &Path, allow_missing_leaf: bool) -> io::Result<()> {
    if !path.starts_with(root) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "outside root",
        ));
    }
    let relative = path
        .strip_prefix(root)
        .map_err(|_| io::Error::new(io::ErrorKind::PermissionDenied, "outside root"))?;
    let mut current = root.to_path_buf();
    for (index, component) in relative.components().enumerate() {
        let Component::Normal(name) = component else {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "invalid path",
            ));
        };
        current.push(name);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "link"));
            }
            Ok(_) => {}
            Err(error)
                if error.kind() == io::ErrorKind::NotFound
                    && allow_missing_leaf
                    && index + 1 == relative.components().count() => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn propfind(request: &Request, path: &Path) -> ResponseBox {
    let Ok(metadata) = fs::metadata(path) else {
        return response(StatusCode(404), "");
    };
    let mut entries = vec![(
        path.to_path_buf(),
        request.url().split('?').next().unwrap_or("/m0/").to_owned(),
    )];
    if metadata.is_dir() && header_value(request, "Depth").unwrap_or("1") != "0" {
        if let Ok(children) = fs::read_dir(path) {
            for child in children.flatten() {
                let child_path = child.path();
                if fs::symlink_metadata(&child_path).is_ok_and(|data| data.file_type().is_symlink())
                {
                    continue;
                }
                let name = child.file_name().to_string_lossy().into_owned();
                let href = format!(
                    "{}/{}",
                    request.url().trim_end_matches('/'),
                    percent_encoding::utf8_percent_encode(
                        &name,
                        percent_encoding::NON_ALPHANUMERIC
                    )
                );
                entries.push((child_path, href));
            }
        }
    }
    let mut xml =
        String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?><D:multistatus xmlns:D=\"DAV:\">");
    for (entry, href) in entries {
        let Ok(metadata) = fs::metadata(&entry) else {
            continue;
        };
        let directory = metadata.is_dir();
        let size = metadata.len();
        let modified = metadata
            .modified()
            .ok()
            .map(chrono::DateTime::<chrono::Utc>::from)
            .map(|value| value.format("%a, %d %b %Y %H:%M:%S GMT").to_string())
            .unwrap_or_default();
        let etag = etag(&metadata);
        let resource = if directory { "<D:collection/>" } else { "" };
        xml.push_str(&format!("<D:response><D:href>{}</D:href><D:propstat><D:prop><D:displayname>{}</D:displayname><D:resourcetype>{resource}</D:resourcetype><D:getcontentlength>{size}</D:getcontentlength><D:getlastmodified>{}</D:getlastmodified><D:getetag>{}</D:getetag></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>",
            xml_escape(&href), xml_escape(&entry.file_name().unwrap_or_default().to_string_lossy()),
            xml_escape(&modified), xml_escape(&etag)));
    }
    xml.push_str("</D:multistatus>");
    response(StatusCode(207), xml)
        .with_header(header("Content-Type", "application/xml; charset=utf-8"))
}

fn get_file(request: &Request, path: &Path, head_only: bool) -> ResponseBox {
    let Ok(metadata) = fs::metadata(path) else {
        return response(StatusCode(404), "");
    };
    if !metadata.is_file() {
        return response(StatusCode(404), "");
    }
    let etag = etag(&metadata);
    let Ok(mut file) = File::open(path) else {
        return response(StatusCode(403), "");
    };
    let mut start = 0u64;
    let mut length = metadata.len();
    let mut status = StatusCode(200);
    if let Some(range) = header_value(request, "Range") {
        let Some((range_start, range_length)) = parse_range(range, metadata.len()) else {
            return response(StatusCode(416), "").with_header(header(
                "Content-Range",
                &format!("bytes */{}", metadata.len()),
            ));
        };
        start = range_start;
        length = range_length;
        status = StatusCode(206);
    }
    if file.seek(SeekFrom::Start(start)).is_err() {
        return response(StatusCode(500), "");
    }
    let body: Box<dyn Read + Send> = if head_only {
        Box::new(io::empty())
    } else {
        Box::new(file.take(length))
    };
    let content_range = if status.0 == 206 {
        format!(
            "bytes {}-{}/{}",
            start,
            start + length.saturating_sub(1),
            metadata.len()
        )
    } else {
        String::new()
    };
    let mut reply = Response::new(
        status,
        vec![
            header("Content-Type", "application/octet-stream"),
            header("Accept-Ranges", "bytes"),
            header("ETag", &etag),
            header("Last-Modified", &modified_http(&metadata)),
        ],
        body,
        Some(length.min(usize::MAX as u64) as usize),
        None,
    );
    if !content_range.is_empty() {
        let _ = reply.add_header(header("Content-Range", &content_range));
    }
    reply.boxed()
}

fn put_file(request: &mut Request, root: &Path, path: &Path) -> ResponseBox {
    if path == root {
        return response(StatusCode(403), "");
    }
    let Some(parent) = path.parent() else {
        return response(StatusCode(403), "");
    };
    if ensure_contained(root, parent, false).is_err() || !parent.is_dir() {
        return response(StatusCode(409), "");
    }
    let existed = path.is_file();
    if path.exists() && !existed {
        return response(StatusCode(409), "");
    }
    let Ok(mut temp) = NamedTempFile::new_in(parent) else {
        return response(StatusCode(500), "");
    };
    if io::copy(request.as_reader(), temp.as_file_mut()).is_err()
        || temp.as_file().sync_all().is_err()
    {
        return response(StatusCode(400), "");
    }
    if ensure_contained(root, path, true).is_err() || temp.persist(path).is_err() {
        return response(StatusCode(403), "");
    }
    let status = if existed {
        StatusCode(204)
    } else {
        StatusCode(201)
    };
    response(status, "").with_header(header(
        "ETag",
        &fs::metadata(path).map(|m| etag(&m)).unwrap_or_default(),
    ))
}

fn make_collection(root: &Path, path: &Path) -> ResponseBox {
    if path == root || path.exists() {
        return response(StatusCode(405), "");
    }
    let Some(parent) = path.parent() else {
        return response(StatusCode(403), "");
    };
    if ensure_contained(root, parent, false).is_err() || !parent.is_dir() {
        return response(StatusCode(409), "");
    }
    match fs::create_dir(path) {
        Ok(()) => response(StatusCode(201), ""),
        Err(_) => response(StatusCode(409), ""),
    }
}

fn delete_path(root: &Path, path: &Path) -> ResponseBox {
    if path == root {
        return response(StatusCode(403), "");
    }
    let result = if path.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    match result {
        Ok(()) => response(StatusCode(204), ""),
        Err(error) if error.kind() == io::ErrorKind::NotFound => response(StatusCode(404), ""),
        Err(_) => response(StatusCode(403), ""),
    }
}

fn transfer_path(request: &Request, root: &Path, source: &Path, move_source: bool) -> ResponseBox {
    if source == root {
        return response(StatusCode(403), "");
    }
    let Some(destination) = header_value(request, "Destination") else {
        return response(StatusCode(400), "");
    };
    let path = if let Ok(url) = url::Url::parse(destination) {
        url.path().to_owned()
    } else {
        destination.to_owned()
    };
    let Ok(target) = resolved_path(root, &path) else {
        return response(StatusCode(403), "");
    };
    if target == root || source == target {
        return response(StatusCode(403), "");
    }
    let Some(parent) = target.parent() else {
        return response(StatusCode(403), "");
    };
    if ensure_contained(root, parent, false).is_err() || !parent.is_dir() {
        return response(StatusCode(409), "");
    }
    let result = if move_source {
        fs::rename(source, &target)
    } else if source.is_file() {
        fs::copy(source, &target).map(|_| ())
    } else if source.is_dir() {
        copy_directory(root, source, &target)
    } else {
        return response(StatusCode(404), "");
    };
    match result {
        Ok(()) => response(StatusCode(201), ""),
        Err(error) if error.kind() == io::ErrorKind::NotFound => response(StatusCode(404), ""),
        Err(_) => response(StatusCode(409), ""),
    }
}

fn copy_directory(root: &Path, source: &Path, target: &Path) -> io::Result<()> {
    fs::create_dir(target)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let from = entry.path();
        if fs::symlink_metadata(&from)?.file_type().is_symlink() {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "link"));
        }
        let to = target.join(entry.file_name());
        ensure_contained(root, &from, false)?;
        if from.is_dir() {
            copy_directory(root, &from, &to)?;
        } else {
            fs::copy(from, to)?;
        }
    }
    Ok(())
}

fn lock_reply() -> ResponseBox {
    let token = format!("opaquelocktoken:{}", uuid::Uuid::new_v4());
    let body = format!("<?xml version=\"1.0\"?><D:prop xmlns:D=\"DAV:\"><D:lockdiscovery><D:activelock><D:locktype><D:write/></D:locktype><D:lockscope><D:exclusive/></D:lockscope><D:depth>0</D:depth><D:timeout>Second-3600</D:timeout><D:locktoken><D:href>{token}</D:href></D:locktoken></D:activelock></D:lockdiscovery></D:prop>");
    response(StatusCode(200), body)
        .with_header(header("Lock-Token", &format!("<{token}>")))
        .with_header(header("Content-Type", "application/xml"))
}

fn parse_range(value: &str, total: u64) -> Option<(u64, u64)> {
    if total == 0 || !value.starts_with("bytes=") || value.contains(',') {
        return None;
    }
    let (start, end) = value[6..].split_once('-')?;
    if start.is_empty() {
        let suffix: u64 = end.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let length = suffix.min(total);
        return Some((total - length, length));
    }
    let start: u64 = start.parse().ok()?;
    if start >= total {
        return None;
    }
    let end = if end.is_empty() {
        total - 1
    } else {
        end.parse::<u64>().ok()?.min(total - 1)
    };
    if end < start {
        return None;
    }
    Some((start, end - start + 1))
}

fn header_value<'a>(request: &'a Request, name: &'static str) -> Option<&'a str> {
    request
        .headers()
        .iter()
        .find(|header| header.field.equiv(name))
        .map(|header| header.value.as_str())
}

fn response(status: StatusCode, text: impl Into<String>) -> ResponseBox {
    Response::from_string(text.into())
        .with_status_code(status)
        .boxed()
}

fn header(name: &str, value: &str) -> Header {
    Header::from_bytes(name.as_bytes(), value.as_bytes()).expect("static HTTP header")
}

fn etag(metadata: &fs::Metadata) -> String {
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|value| value.as_nanos())
        .unwrap_or_default();
    format!("\"{modified:x}-{:x}\"", metadata.len())
}

fn modified_http(metadata: &fs::Metadata) -> String {
    metadata
        .modified()
        .ok()
        .map(chrono::DateTime::<chrono::Utc>::from)
        .map(|value| value.format("%a, %d %b %Y %H:%M:%S GMT").to_string())
        .unwrap_or_default()
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(test)]
#[path = "webdav_tests.rs"]
mod tests;
