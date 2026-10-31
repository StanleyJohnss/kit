//! `kit dev serve DIR --port P`: a static server that behaves like production hosting, for
//! `[dev] command` and kit's guess for a folder with index.html. It serves directory indexes,
//! redirects a directory to its trailing slash, answers unknown paths with DIR/404.html and
//! status 404, sends `Cache-Control: no-store` and single byte ranges, and keeps std's listen
//! backlog of 128 where Python's http.server dropped connections with its 5. It needs no signal
//! handling: `kit dev stop` signals its process group.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::Shutdown;
use std::net::{Ipv4Addr, Ipv6Addr, TcpListener, TcpStream};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_encode};

use crate::output::{size, usage};

/// How long a connection may stay silent, also between keep-alive requests.
const IDLE: Duration = Duration::from_secs(5);

/// How long one write to a slow client may take.
const WRITE: Duration = Duration::from_secs(30);

/// The largest request line plus headers.
const MAX_HEAD: u64 = 16 * 1024;

/// What a redirect's path encodes: everything but `/` and the unreserved characters.
const LOCATION: &AsciiSet =
    &NON_ALPHANUMERIC.remove(b'/').remove(b'-').remove(b'.').remove(b'_').remove(b'~');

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
    // A machine without IPv6 still serves on 127.0.0.1; any other failure, such as another
    // server on [::1]:P, would send half of the clients elsewhere.
    let v6 = match TcpListener::bind((Ipv6Addr::LOCALHOST, port)) {
        Ok(listener) => Some(listener),
        Err(error) if no_ipv6(&error) => None,
        Err(error) => return Err(error).context(format!("listening on [::1]:{port}")),
    };
    log(&format!("serving {} at http://localhost:{port}/", root.display()));
    let root = Arc::new(root);
    if let Some(v6) = v6 {
        let root = root.clone();
        thread::spawn(move || accept(&v6, &root));
    }
    accept(&v4, &root);
    Ok(())
}

/// How a server inside one of kit's commands serves its folder.
pub struct Options {
    /// Stylesheets spliced into each HTML page as it is requested: `kit shot --css`.
    pub css: Option<String>,
    /// Paths with a part that starts with `.`, such as `.env` and `.git`, answer 404.
    pub hide_dotfiles: bool,
    /// Nothing is logged on stdout.
    pub quiet: bool,
    /// The page kit opens, by its path from the root: it and the other files of its folder are
    /// served even when that path has a part that starts with `.`.
    pub page: Option<PathBuf>,
}

/// The options of the server `styled` started in this process. Its HTML pages are read whole
/// and get a UTF-8 charset only when they are valid UTF-8.
static EMBEDDED: OnceLock<Options> = OnceLock::new();

/// `kit shot --css` and `kit render`: serves `root` on 127.0.0.1 on a free port, on threads of
/// this process that end with it, as `options` say. Returns the port.
pub fn styled(root: &Path, options: Options) -> Result<u16> {
    let root = fs::canonicalize(root).with_context(|| format!("serving {}", root.display()))?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).context("listening on 127.0.0.1")?;
    let port = listener.local_addr()?.port();
    let _ = EMBEDDED.set(options);
    let root = Arc::new(root);
    thread::spawn(move || accept(&listener, &root));
    Ok(port)
}

fn no_ipv6(error: &io::Error) -> bool {
    matches!(error.kind(), io::ErrorKind::AddrNotAvailable | io::ErrorKind::Unsupported)
        || matches!(error.raw_os_error(), Some(libc::EAFNOSUPPORT | libc::EPROTONOSUPPORT))
}

/// Serves each connection on a thread of its own, as Python's http.server does; an idle
/// keep-alive connection ends after IDLE, so idle ones never hold up a new client.
fn accept(listener: &TcpListener, root: &Arc<PathBuf>) {
    loop {
        let Ok((stream, _)) = listener.accept() else {
            // Out of file descriptors, say: let connections end before the next try.
            thread::sleep(Duration::from_millis(10));
            continue;
        };
        let root = root.clone();
        let spawned = thread::Builder::new().spawn(move || connection(stream, &root));
        if let Err(error) = spawned {
            log(&format!("kit: starting a connection thread: {error}"));
        }
    }
}

/// One line on stdout, which `kit dev start` sends to the server's log.
fn log(line: &str) {
    if EMBEDDED.get().is_some_and(|options| options.quiet) {
        return;
    }
    let _ = writeln!(io::stdout().lock(), "{line}");
}

/// A request head that kit understood.
struct Request {
    method: String,
    target: String,
    range: Option<String>,
    /// Whether the client asked to close or speaks HTTP/1.0.
    close: bool,
    /// Whether it sent a body, which this server does not read.
    body: bool,
}

fn connection(stream: TcpStream, root: &Path) {
    let _ = stream.set_read_timeout(Some(IDLE));
    let _ = stream.set_write_timeout(Some(WRITE));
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
                if send(&mut writer, response, "-", "-", false).is_ok() {
                    linger(&writer, &mut reader);
                }
                return;
            }
        };
        let mut response = respond(root, &request);
        response.close |= request.close || request.body;
        let close = response.close;
        let head_only = request.method == "HEAD";
        if send(&mut writer, response, &request.method, &request.target, head_only).is_err() {
            return;
        }
        if request.body {
            linger(&writer, &mut reader);
        }
        if close {
            return;
        }
    }
}

/// Ends the sending side and reads what the client still sends for up to a second before
/// the socket closes: closing with unread input makes the kernel send a reset, which can
/// destroy the response before the client reads it.
fn linger(writer: &TcpStream, reader: &mut BufReader<TcpStream>) {
    let _ = writer.shutdown(Shutdown::Write);
    let deadline = Instant::now() + Duration::from_secs(1);
    let mut buffer = [0; 8192];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let _ = writer.set_read_timeout(Some(left.min(Duration::from_millis(200))));
        if !matches!(reader.read(&mut buffer), Ok(1..)) {
            break;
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
        body: false,
    };
    for line in &lines[1..] {
        let (name, value) = line.split_once(':').ok_or(400u16)?;
        let value = value.trim();
        match name.to_ascii_lowercase().as_str() {
            "connection" => {
                let close =
                    value.split(',').any(|token| token.trim().eq_ignore_ascii_case("close"));
                request.close |= close;
            }
            "range" => request.range = Some(value.to_owned()),
            "transfer-encoding" => request.body = true,
            "content-length" if value != "0" => request.body = true,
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
    Bytes(Vec<u8>),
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
    // A project's `.env`, `.git` and other dotfiles stay out of `kit shot --css` and `kit render`.
    if EMBEDDED.get().is_some_and(|options| options.hide_dotfiles && dotted(options, &decoded)) {
        return Response::plain(404);
    }
    let relative =
        Path::new(OsStr::from_bytes(&decoded)).strip_prefix("/").unwrap_or(Path::new(""));
    let range = request.range.as_deref();
    match inside(root, &root.join(relative)) {
        Some(real) if real.is_dir() && !path.ends_with('/') => {
            // Encoded again from the decoded path, so neither a `\` nor a second `/` at the
            // start can make the Location protocol-relative (`/\host`, `//host`).
            let encoded = percent_encode(relative.as_os_str().as_bytes(), LOCATION);
            let mut location = match encoded.to_string() {
                // `/.` is the folder itself.
                encoded if encoded.is_empty() || encoded == "." => "/".to_owned(),
                encoded => format!("/{encoded}/"),
            };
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

/// Whether the decoded request path has a part that starts with `.`, besides the parts of the
/// page's own path that its folder's files share with it.
fn dotted(options: &Options, decoded: &[u8]) -> bool {
    let mut rest = decoded;
    if let Some(page) = &options.page {
        let page = [b"/", page.as_os_str().as_bytes()].concat();
        if decoded == page.as_slice() {
            return false;
        }
        let folder = &page[..page.iter().rposition(|&byte| byte == b'/').unwrap_or(0)];
        if let Some(after) = decoded.strip_prefix(folder).filter(|after| after.starts_with(b"/")) {
            rest = after;
        }
    }
    rest.split(|&byte| byte == b'/').any(|part| part.starts_with(b"."))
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
    // A page read as it is now, whole, with the stylesheets in it. A page in another encoding
    // gets no charset, so its own `<meta charset>` or byte order mark decides; a UTF-8 page
    // without one would otherwise be read as windows-1252, where file:// guessed right.
    if let Some(options) = EMBEDDED.get().filter(|_| crate::css::html(path)) {
        let page = fs::read(path).ok()?;
        let utf8 = std::str::from_utf8(&page).is_ok();
        let body = match &options.css {
            Some(css) => Body::Bytes(crate::css::splice_bytes(&page, css)),
            None => Body::Bytes(page),
        };
        let kind = if utf8 { "text/html; charset=utf-8" } else { "text/html" };
        let headers = vec![("Content-Type", kind.into())];
        return Some(Response { status, headers, body, close: false });
    }
    let mut headers = vec![("Content-Type", content_type(path).into())];
    let total = file.metadata().ok()?.len();
    let (status, start, len) = match range.map_or(Range::Whole, |range| byte_range(range, total)) {
        Range::Whole => (status, 0, total),
        Range::Part(start, end) => {
            headers.push(("Content-Range", format!("bytes {start}-{end}/{total}")));
            (206, start, end - start + 1)
        }
        Range::Outside => {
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

/// What a Range header asks of a file.
enum Range {
    /// The whole file: another unit, bad syntax or several ranges, which RFC 9110 lets a
    /// server ignore.
    Whole,
    /// The first and last byte.
    Part(u64, u64),
    /// A well-formed range that starts past the end: 416.
    Outside,
}

fn byte_range(range: &str, total: u64) -> Range {
    let Some(spec) = range.strip_prefix("bytes=") else { return Range::Whole };
    let Some((first, last)) = spec.trim().split_once('-') else { return Range::Whole };
    // Digits only: u64's parser would also take a leading `+`.
    let number = |text: &str| {
        let text = text.trim();
        let digits = !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
        digits.then(|| text.parse::<u64>().ok()).flatten()
    };
    match (first.trim(), last.trim()) {
        ("", suffix) => match number(suffix) {
            None => Range::Whole,
            Some(0) => Range::Outside,
            Some(_) if total == 0 => Range::Outside,
            Some(suffix) => Range::Part(total.saturating_sub(suffix), total - 1),
        },
        (first, last) => {
            let Some(start) = number(first) else { return Range::Whole };
            let end = match last {
                "" => u64::MAX,
                last => match number(last) {
                    Some(end) if end >= start => end,
                    _ => return Range::Whole,
                },
            };
            if start >= total {
                return Range::Outside;
            }
            Range::Part(start, end.min(total - 1))
        }
    }
}

/// The Content-Type by extension: appdock's scripts/serve.mjs table plus media, fonts, CSV,
/// wasm, source maps, PDF and GIF.
pub(crate) fn content_type(path: &Path) -> &'static str {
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
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "csv" => "text/csv; charset=utf-8",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "ogg" => "audio/ogg",
        "wav" => "audio/wav",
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
        Body::Bytes(bytes) => bytes.len() as u64,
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
        Body::Bytes(bytes) => writer.write_all(&bytes),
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
