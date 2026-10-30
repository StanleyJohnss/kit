//! `kit dev serve DIR --port P`: a static server that behaves like production hosting, for
//! `[dev] command` and kit's guess for a folder with index.html. It serves directory indexes,
//! redirects a directory to its trailing slash, answers unknown paths with DIR/404.html and
//! status 404, sends `Cache-Control: no-store` and single byte ranges, and keeps std's listen
//! backlog of 128 where Python's http.server dropped connections with its 5. It needs no signal
//! handling: `kit dev stop` signals its process group.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{Ipv4Addr, Ipv6Addr, TcpListener, TcpStream};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result};

use crate::output::{size, usage};

/// How long a connection may stay silent, also between keep-alive requests.
const IDLE: Duration = Duration::from_secs(30);

/// Connections served at once; the next ones are closed until one ends.
const MAX_CONNECTIONS: usize = 64;

/// The largest request line plus headers.
const MAX_HEAD: u64 = 16 * 1024;

#[derive(clap::Args)]
pub struct Args {
    /// The folder to serve.
    dir: PathBuf,
    /// The port to listen on, on 127.0.0.1 and ::1.
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..))]
    port: u16,
}

pub fn run(args: Args) -> Result<()> {
    let root = fs::canonicalize(&args.dir)
        .ok()
        .filter(|root| root.is_dir())
        .ok_or_else(|| usage(format!("{}: not a directory", args.dir.display())))?;
    let port = args.port;
    let v4 = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
        .with_context(|| format!("listening on 127.0.0.1:{port}"))?;
    // A machine without IPv6 still serves on 127.0.0.1.
    let v6 = TcpListener::bind((Ipv6Addr::LOCALHOST, port)).ok();
    log(&format!("serving {} at http://localhost:{port}/", root.display()));
    let root = Arc::new(root);
    let active = Arc::new(AtomicUsize::new(0));
    if let Some(v6) = v6 {
        let (root, active) = (root.clone(), active.clone());
        thread::spawn(move || accept(&v6, &root, &active));
    }
    accept(&v4, &root, &active);
    Ok(())
}

fn accept(listener: &TcpListener, root: &Arc<PathBuf>, active: &Arc<AtomicUsize>) {
    for stream in listener.incoming() {
        let Ok(stream) = stream else {
            // Out of file descriptors, say: let connections end before the next try.
            thread::sleep(Duration::from_millis(10));
            continue;
        };
        if active.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
            active.fetch_sub(1, Ordering::SeqCst);
            continue;
        }
        // A thread that fails to start drops the guard with its closure.
        let done = Done(active.clone());
        let root = root.clone();
        let spawned = thread::Builder::new().spawn(move || {
            let _done = done;
            connection(stream, &root);
        });
        if let Err(error) = spawned {
            log(&format!("kit: starting a connection thread: {error}"));
        }
    }
}

/// Counts a connection's thread out when it ends, even by a panic.
struct Done(Arc<AtomicUsize>);

impl Drop for Done {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// One line on stdout, which `kit dev start` sends to the server's log.
fn log(line: &str) {
    let _ = writeln!(io::stdout().lock(), "{line}");
}

/// A request head that kit understood.
struct Request {
    method: String,
    target: String,
    range: Option<String>,
    /// Whether the client asked to close, or sent a body this server does not read.
    close: bool,
}

fn connection(stream: TcpStream, root: &Path) {
    let _ = stream.set_read_timeout(Some(IDLE));
    let _ = stream.set_write_timeout(Some(IDLE));
    let Ok(read) = stream.try_clone() else { return };
    let mut reader = BufReader::new(read);
    let mut writer = stream;
    loop {
        let request = match head(&mut reader) {
            Ok(Some(request)) => request,
            Ok(None) => return,
            Err(status) => {
                let mut response = Response::plain(status);
                response.close = true;
                let _ = send(&mut writer, response, "-", "-", false);
                return;
            }
        };
        let mut response = respond(root, &request);
        response.close |= request.close;
        let close = response.close;
        let head_only = request.method == "HEAD";
        if send(&mut writer, response, &request.method, &request.target, head_only).is_err()
            || close
        {
            return;
        }
    }
}

/// Reads one request head. None when the client closed or stayed silent; Err with the status
/// for a head that is too large or malformed.
fn head(reader: &mut BufReader<TcpStream>) -> Result<Option<Request>, u16> {
    let mut lines = Vec::new();
    let mut taken = 0;
    loop {
        let mut line = Vec::new();
        let read = reader.by_ref().take(MAX_HEAD - taken).read_until(b'\n', &mut line);
        let Ok(read) = read else { return Ok(None) };
        taken += read as u64;
        if read == 0 {
            if taken >= MAX_HEAD {
                return Err(431);
            }
            return if lines.is_empty() { Ok(None) } else { Err(400) };
        }
        if !line.ends_with(b"\n") {
            return Err(if taken >= MAX_HEAD { 431 } else { 400 });
        }
        let line = String::from_utf8(line).map_err(|_| 400u16)?;
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            // Blank lines before the request line are allowed.
            if lines.is_empty() {
                continue;
            }
            break;
        }
        lines.push(line.to_owned());
    }
    let mut words = lines[0].split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (words.next(), words.next(), words.next(), words.next())
    else {
        return Err(400);
    };
    let printable = |text: &str| text.bytes().all(|byte| (0x21..0x7f).contains(&byte));
    if method.is_empty() || !printable(method) || !printable(target) {
        return Err(400);
    }
    let mut request = Request {
        method: method.to_owned(),
        target: target.to_owned(),
        range: None,
        close: match version {
            "HTTP/1.1" => false,
            "HTTP/1.0" => true,
            _ => return Err(400),
        },
    };
    for line in &lines[1..] {
        let (name, value) = line.split_once(':').ok_or(400u16)?;
        let value = value.trim();
        match name.to_ascii_lowercase().as_str() {
            "connection" if value.eq_ignore_ascii_case("close") => request.close = true,
            "range" => request.range = Some(value.to_owned()),
            "transfer-encoding" => request.close = true,
            "content-length" if value != "0" => request.close = true,
            _ => {}
        }
    }
    Ok(Some(request))
}

/// What to send back: a status, headers and an optional file part.
struct Response {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: Body,
    close: bool,
}

enum Body {
    Text(&'static str),
    File { file: File, start: u64, len: u64 },
}

impl Response {
    fn plain(status: u16) -> Response {
        let text = match status {
            404 => "Not found\n",
            405 => "Method not allowed\n",
            416 => "Range not satisfiable\n",
            431 => "Request head too large\n",
            301 => "",
            _ => "Bad request\n",
        };
        let headers = vec![("Content-Type", "text/plain; charset=utf-8".into())];
        Response { status, headers, body: Body::Text(text), close: false }
    }

    fn redirect(location: String) -> Response {
        let mut response = Response::plain(301);
        response.headers.push(("Location", location));
        response
    }
}

fn respond(root: &Path, request: &Request) -> Response {
    if request.method != "GET" && request.method != "HEAD" {
        let mut response = Response::plain(405);
        response.headers.push(("Allow", "GET, HEAD".into()));
        return response;
    }
    let (path, query) = match request.target.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (request.target.as_str(), None),
    };
    if !path.starts_with('/') {
        return Response::plain(400);
    }
    let decoded: Vec<u8> = percent_encoding::percent_decode_str(path).collect();
    if decoded.contains(&0) || decoded.split(|&byte| byte == b'/').any(|part| part == b"..") {
        return Response::plain(400);
    }
    let relative =
        Path::new(OsStr::from_bytes(&decoded)).strip_prefix("/").unwrap_or(Path::new(""));
    let range = request.range.as_deref();
    match inside(root, &root.join(relative)) {
        Some(real) if real.is_dir() && !path.ends_with('/') => {
            let mut location = format!("/{}/", path.trim_start_matches('/'));
            if let Some(query) = query {
                location = format!("{location}?{query}");
            }
            Response::redirect(location)
        }
        Some(real) if real.is_dir() => inside(root, &real.join("index.html"))
            .and_then(|index| file(&index, 200, range))
            .unwrap_or_else(|| not_found(root)),
        Some(real) => file(&real, 200, range).unwrap_or_else(|| not_found(root)),
        None => not_found(root),
    }
}

/// The canonical path when it exists and lies in the served folder. Canonical paths resolve
/// symlinks, so a link out of the folder is not served.
fn inside(root: &Path, path: &Path) -> Option<PathBuf> {
    fs::canonicalize(path).ok().filter(|real| real.starts_with(root))
}

/// DIR/404.html with status 404, or a plain `Not found`.
fn not_found(root: &Path) -> Response {
    inside(root, &root.join("404.html"))
        .and_then(|page| file(&page, 404, None))
        .unwrap_or_else(|| Response::plain(404))
}

/// A regular file as the response, None when it is not one or cannot be opened. Opening a
/// FIFO would block, so the type is checked first.
fn file(path: &Path, status: u16, range: Option<&str>) -> Option<Response> {
    if !fs::metadata(path).is_ok_and(|meta| meta.is_file()) {
        return None;
    }
    let file = File::open(path).ok()?;
    let total = file.metadata().ok()?.len();
    let mut headers = vec![("Content-Type", content_type(path).into())];
    let (status, start, len) = match range.map(|range| byte_range(range, total)) {
        None | Some(Ok(None)) => (status, 0, total),
        Some(Ok(Some((start, end)))) => {
            headers.push(("Content-Range", format!("bytes {start}-{end}/{total}")));
            (206, start, end - start + 1)
        }
        Some(Err(())) => {
            let mut response = Response::plain(416);
            response.headers.push(("Content-Range", format!("bytes */{total}")));
            return Some(response);
        }
    };
    if status != 404 {
        headers.push(("Accept-Ranges", "bytes".into()));
    }
    Some(Response { status, headers, body: Body::File { file, start, len }, close: false })
}

/// The first and last byte of a single `bytes=` range; Ok(None) for several ranges, which get
/// the whole file, and Err for a range that is malformed or outside the file.
fn byte_range(range: &str, total: u64) -> Result<Option<(u64, u64)>, ()> {
    let spec = range.strip_prefix("bytes=").ok_or(())?.trim();
    if spec.contains(',') {
        return Ok(None);
    }
    let (first, last) = spec.split_once('-').ok_or(())?;
    let number = |text: &str| text.trim().parse::<u64>().map_err(|_| ());
    let (start, end) = match (first.trim(), last.trim()) {
        ("", "") => return Err(()),
        ("", suffix) => {
            let suffix = number(suffix)?;
            if suffix == 0 {
                return Err(());
            }
            (total.saturating_sub(suffix), total.checked_sub(1).ok_or(())?)
        }
        (first, "") => (number(first)?, total.checked_sub(1).ok_or(())?),
        (first, last) => (number(first)?, number(last)?.min(total.saturating_sub(1))),
    };
    if start > end || start >= total {
        return Err(());
    }
    Ok(Some((start, end)))
}

/// The Content-Type by extension: appdock's scripts/serve.mjs table plus media, wasm, source
/// maps, PDF and GIF.
fn content_type(path: &Path) -> &'static str {
    let extension = path.extension().and_then(OsStr::to_str).unwrap_or_default();
    match extension.to_ascii_lowercase().as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" | "map" => "application/json",
        "webmanifest" => "application/manifest+json",
        "xml" => "application/xml",
        "txt" => "text/plain; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "gif" => "image/gif",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "wasm" => "application/wasm",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        206 => "Partial Content",
        301 => "Moved Permanently",
        404 => "Not Found",
        405 => "Method Not Allowed",
        416 => "Range Not Satisfiable",
        431 => "Request Header Fields Too Large",
        _ => "Bad Request",
    }
}

/// Writes the response and logs it as `GET /x 200 3 KB`.
fn send(
    writer: &mut TcpStream,
    response: Response,
    method: &str,
    target: &str,
    head_only: bool,
) -> io::Result<()> {
    let len = match &response.body {
        Body::Text(text) => text.len() as u64,
        Body::File { len, .. } => *len,
    };
    let mut head = format!("HTTP/1.1 {} {}\r\n", response.status, reason(response.status));
    for (name, value) in &response.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str(&format!("Content-Length: {len}\r\nCache-Control: no-store\r\n"));
    if response.close {
        head.push_str("Connection: close\r\n");
    }
    head.push_str("\r\n");
    log(&format!("{method} {target} {} {}", response.status, size(len)));
    writer.write_all(head.as_bytes())?;
    if head_only {
        return Ok(());
    }
    match response.body {
        Body::Text(text) => writer.write_all(text.as_bytes()),
        Body::File { mut file, start, len } => {
            file.seek(SeekFrom::Start(start))?;
            let sent = io::copy(&mut file.take(len), writer)?;
            if sent < len {
                // The file shrank: the promised length cannot be kept, so the connection ends.
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            Ok(())
        }
    }
}
