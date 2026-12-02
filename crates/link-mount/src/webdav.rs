// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The cached folder view ([`Vfs`]) as WebDAV on this computer's loopback, for macOS's own `mount_webdav` (no FUSE, no installer
//! step). Every operation is the same call the FUSE shell makes (fetch on open, cache, write-back, every wait bounded), so both
//! mounts behave the same way.
//!
//! Nothing but 127.0.0.1 listens, on a port the system picks, only while the [`Listener`] is alive (dropping it closes the
//! socket and every connection). Other web pages cannot reach it: a request whose `Host` is not this loopback address is
//! refused (DNS rebinding), and every path starts with a random secret (`/<32 hex>/`); anything outside it is 404. There is no
//! HTTP login on purpose: a credential makes `mount_webdav` ask the person for a password. The secret is never logged; it is handed to
//! `mount_webdav` in the address and nowhere else.
//!
//! Written by hand, not with a WebDAV crate: the crates pull `chrono` -> `iana-time-zone` -> `core-foundation-sys`, which needs Apple's
//! CoreFoundation to link, and our macOS builds are cross builds with no Apple SDK.
//!
//! Methods: OPTIONS, PROPFIND (depth 0 and 1), GET and HEAD (with one byte range), PUT, MKCOL, DELETE, MOVE, COPY, and the lock
//! calls a Mac sends before it writes (LOCK and UNLOCK are answered but nothing is held: the cloud machine's own rules decide, and a
//! write that conflicts fails there). PROPPATCH is accepted and nothing is kept (file times are the cloud machine's).

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{combinators::BoxBody, BodyExt, Full, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::{header, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use link_files::proto::{Code, Kind};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::vfs::{Attr, Vfs, VfsError};

type Body = BoxBody<Bytes, std::io::Error>;

/// How much of a file is read from the cache for one piece of a download or one write of a copy.
const PIECE: usize = 512 * 1024;
/// A request whose headers do not arrive within this time, or an upload that goes quiet for this long, is dropped.
const CLIENT_WAIT: Duration = Duration::from_secs(60);
/// Connections served at once (a Mac opens a handful).
const MAX_CONNECTIONS: usize = 64;

const ALLOW: &str =
    "OPTIONS, GET, HEAD, PUT, DELETE, MKCOL, MOVE, COPY, PROPFIND, PROPPATCH, LOCK, UNLOCK";

/// A running loopback WebDAV server. Dropping it stops it.
pub struct Listener {
    addr: SocketAddr,
    secret: String,
    task: tokio::task::JoinHandle<()>,
}

impl Listener {
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// The address to give `mount_webdav`: loopback, the port, the secret path.
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/{}/", self.addr.port(), self.secret)
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.task.abort(); // the accept loop owns the connections' tasks; they go with it
    }
}

fn random_hex() -> String {
    use ring::rand::{SecureRandom, SystemRandom};
    let mut b = [0u8; 16];
    SystemRandom::new()
        .fill(&mut b)
        .expect("the system has no random numbers");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

struct Ctx {
    vfs: Vfs,
    secret: String,
    port: u16,
}

/// Serve the view on 127.0.0.1, an ephemeral port.
pub async fn serve_vfs(vfs: Vfs) -> std::io::Result<Listener> {
    let sock = TcpListener::bind(("127.0.0.1", 0)).await?;
    let addr = sock.local_addr()?;
    debug_assert!(addr.ip().is_loopback());
    let secret = random_hex();
    let ctx = Arc::new(Ctx {
        vfs,
        secret: secret.clone(),
        port: addr.port(),
    });
    let room = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let task = tokio::spawn(async move {
        let mut conns = JoinSet::new();
        loop {
            let Ok((stream, _)) = sock.accept().await else {
                break;
            };
            let Ok(permit) = room.clone().try_acquire_owned() else {
                continue; // too many at once: this one is dropped
            };
            let ctx = ctx.clone();
            conns.spawn(async move {
                let svc = hyper::service::service_fn(move |req: Request<Incoming>| {
                    let ctx = ctx.clone();
                    async move { Ok::<_, std::convert::Infallible>(handle(&ctx, req).await) }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .timer(TokioTimer::new())
                    .header_read_timeout(CLIENT_WAIT)
                    .serve_connection(TokioIo::new(stream), svc)
                    .await;
                drop(permit);
            });
            // finished connections are collected as we go
            while conns.try_join_next().is_some() {}
        }
    });
    Ok(Listener { addr, secret, task })
}

// ---- answers ----

fn full(b: impl Into<Bytes>) -> Body {
    Full::new(b.into()).map_err(|n| match n {}).boxed()
}

fn plain(status: StatusCode, words: &str) -> Response<Body> {
    let mut r = Response::new(full(format!("{words}\n")));
    *r.status_mut() = status;
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    r
}

/// A refusal that is returned early, boxed so the result stays small.
type Early = Box<Response<Body>>;

fn no(code: StatusCode, words: &str) -> Early {
    Box::new(plain(code, words))
}

fn status(code: StatusCode) -> Response<Body> {
    let mut r = Response::new(full(Bytes::new()));
    *r.status_mut() = code;
    r
}

fn xml(code: StatusCode, body: String) -> Response<Body> {
    let mut r = Response::new(full(body));
    *r.status_mut() = code;
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/xml; charset=utf-8"),
    );
    r
}

fn with(mut r: Response<Body>, name: &'static str, value: &str) -> Response<Body> {
    if let Ok(v) = header::HeaderValue::from_str(value) {
        r.headers_mut()
            .insert(header::HeaderName::from_static(name), v);
    }
    r
}

/// What a failed call on the view is, to a WebDAV client.
fn fail(e: VfsError) -> Response<Body> {
    match e {
        VfsError::Remote(Code::NotFound) => plain(StatusCode::NOT_FOUND, "not found"),
        VfsError::Remote(Code::Exists | Code::NotEmpty) => {
            plain(StatusCode::CONFLICT, "already there or not empty")
        }
        VfsError::Remote(Code::Denied | Code::IsDir | Code::NotDir) => {
            plain(StatusCode::FORBIDDEN, "not allowed")
        }
        VfsError::NotConnected => plain(
            StatusCode::SERVICE_UNAVAILABLE,
            "the cloud machine is not connected",
        ),
        VfsError::TimedOut => plain(
            StatusCode::GATEWAY_TIMEOUT,
            "the cloud machine did not answer in time",
        ),
        _ => plain(StatusCode::INTERNAL_SERVER_ERROR, "could not do that"),
    }
}

// ---- paths ----

fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            out.push(hex(*b.get(i + 1)?)? * 16 + hex(*b.get(i + 2)?)?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn percent_encode(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for &c in path.as_bytes() {
        if c.is_ascii_alphanumeric() || b"-._~/".contains(&c) {
            out.push(c as char);
        } else {
            out.push_str(&format!("%{c:02X}"));
        }
    }
    out
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if (c as u32) < 0x20 && c != '\t' && c != '\n' && c != '\r' => {}
            c => out.push(c),
        }
    }
    out
}

/// The path in the view for a request path ("a/b", "" for the folder itself), or why not: 404 outside the secret, 400 for a
/// path that is not a plain downward one.
fn view_path(request_path: &str, secret: &str) -> Result<String, StatusCode> {
    let decoded = percent_decode(request_path).ok_or(StatusCode::BAD_REQUEST)?;
    let lead = format!("/{secret}");
    let rest = decoded.strip_prefix(&lead).ok_or(StatusCode::NOT_FOUND)?;
    // a longer name that merely starts with the secret is another path
    if !(rest.is_empty() || rest.starts_with('/')) {
        return Err(StatusCode::NOT_FOUND);
    }
    let mut parts = Vec::new();
    for seg in rest.split('/').filter(|s| !s.is_empty()) {
        if seg == "." || seg == ".." || seg.contains('\0') {
            return Err(StatusCode::BAD_REQUEST);
        }
        parts.push(seg);
    }
    Ok(parts.join("/"))
}

fn host_ok<B>(req: &Request<B>, port: u16) -> bool {
    let Some(h) = req
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
    else {
        return false;
    };
    h == format!("127.0.0.1:{port}") || h == format!("localhost:{port}")
}

/// The path in the view for a `Destination` header (an address on this server or just its path).
fn destination(req: &Request<Incoming>, ctx: &Ctx) -> Result<String, Early> {
    let Some(v) = req
        .headers()
        .get("destination")
        .and_then(|v| v.to_str().ok())
    else {
        return Err(no(StatusCode::BAD_REQUEST, "no Destination"));
    };
    let path = match v.split_once("://") {
        Some((_, rest)) => {
            let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
            if host != format!("127.0.0.1:{}", ctx.port)
                && host != format!("localhost:{}", ctx.port)
            {
                return Err(no(StatusCode::BAD_GATEWAY, "that is another server"));
            }
            format!("/{path}")
        }
        None => v.to_string(),
    };
    let path = path.split(['?', '#']).next().unwrap_or("").to_string();
    view_path(&path, &ctx.secret).map_err(|c| no(c, "bad Destination"))
}

fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(p, _)| p)
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

// ---- time ----

fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn secs_of(a: &Attr) -> i64 {
    (a.mtime_ns / 1_000_000_000).max(0)
}

/// `Sun, 06 Nov 1994 08:49:37 GMT`
fn http_date(secs: i64) -> String {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let days = secs.div_euclid(86_400);
    let t = secs.rem_euclid(86_400);
    let (y, m, d) = civil(days);
    format!(
        "{}, {d:02} {} {y:04} {:02}:{:02}:{:02} GMT",
        DAYS[(days + 4).rem_euclid(7) as usize],
        MONTHS[(m - 1) as usize],
        t / 3600,
        t % 3600 / 60,
        t % 60
    )
}

/// `1994-11-06T08:49:37Z`
fn iso_date(secs: i64) -> String {
    let (y, m, d) = civil(secs.div_euclid(86_400));
    let t = secs.rem_euclid(86_400);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        t / 3600,
        t % 3600 / 60,
        t % 60
    )
}

fn etag(a: &Attr) -> String {
    format!("\"{:x}-{:x}\"", a.size, a.mtime_ns)
}

// ---- the requests ----

async fn handle(ctx: &Ctx, req: Request<Incoming>) -> Response<Body> {
    if !host_ok(&req, ctx.port) {
        return plain(StatusCode::FORBIDDEN, "wrong host");
    }
    let path = match view_path(req.uri().path(), &ctx.secret) {
        Ok(p) => p,
        Err(c) => return status(c),
    };
    let v = &ctx.vfs;
    match req.method().as_str() {
        "OPTIONS" => with(
            with(with(status(StatusCode::OK), "dav", "1, 2"), "allow", ALLOW),
            "ms-author-via",
            "DAV",
        ),
        "PROPFIND" => propfind(ctx, &req, &path),
        "PROPPATCH" => proppatch(ctx, &path),
        "GET" => get(v, &req, &path, false).await,
        "HEAD" => get(v, &req, &path, true).await,
        "PUT" => put(v, req, &path).await,
        "MKCOL" => mkcol(v, &req, &path).await,
        "DELETE" => delete(v, &path).await,
        "MOVE" => match destination(&req, ctx) {
            Ok(to) => move_to(v, &req, &path, &to).await,
            Err(r) => *r,
        },
        "COPY" => match destination(&req, ctx) {
            Ok(to) => copy_to(v, &req, &path, &to).await,
            Err(r) => *r,
        },
        "LOCK" => lock(v, &path),
        "UNLOCK" => status(StatusCode::NO_CONTENT),
        _ => with(
            plain(StatusCode::METHOD_NOT_ALLOWED, "not supported"),
            "allow",
            ALLOW,
        ),
    }
}

fn entry_xml(href: &str, name: &str, a: &Attr) -> String {
    let secs = secs_of(a);
    let mut s = String::from("<D:response>");
    s.push_str(&format!(
        "<D:href>{}</D:href><D:propstat><D:prop>",
        xml_escape(href)
    ));
    s.push_str(&format!(
        "<D:displayname>{}</D:displayname>",
        xml_escape(name)
    ));
    if a.kind == Kind::Dir {
        s.push_str("<D:resourcetype><D:collection/></D:resourcetype>");
    } else {
        s.push_str("<D:resourcetype/>");
        s.push_str(&format!(
            "<D:getcontentlength>{}</D:getcontentlength>",
            a.size
        ));
        s.push_str("<D:getcontenttype>application/octet-stream</D:getcontenttype>");
        s.push_str(&format!("<D:getetag>{}</D:getetag>", xml_escape(&etag(a))));
    }
    s.push_str(&format!(
        "<D:getlastmodified>{}</D:getlastmodified><D:creationdate>{}</D:creationdate>",
        http_date(secs),
        iso_date(secs)
    ));
    s.push_str(
        "<D:supportedlock><D:lockentry><D:lockscope><D:exclusive/></D:lockscope><D:locktype><D:write/></D:locktype></D:lockentry></D:supportedlock>",
    );
    s.push_str("</D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>\n");
    s
}

fn href_of(secret: &str, path: &str, dir: bool) -> String {
    let mut h = format!(
        "/{secret}{}{}",
        if path.is_empty() { "" } else { "/" },
        percent_encode(path)
    );
    if dir && !h.ends_with('/') {
        h.push('/');
    }
    h
}

fn propfind(ctx: &Ctx, req: &Request<Incoming>, path: &str) -> Response<Body> {
    let depth = req
        .headers()
        .get("depth")
        .and_then(|v| v.to_str().ok())
        .map(str::trim);
    if depth == Some("infinity") {
        return plain(
            StatusCode::FORBIDDEN,
            "only the folder itself and what is directly in it can be listed",
        );
    }
    let Some(a) = ctx.vfs.getattr(path) else {
        return plain(StatusCode::NOT_FOUND, "not found");
    };
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<D:multistatus xmlns:D=\"DAV:\">\n",
    );
    let own = path.rsplit('/').next().unwrap_or("");
    out.push_str(&entry_xml(
        &href_of(&ctx.secret, path, a.kind == Kind::Dir),
        own,
        &a,
    ));
    if depth != Some("0") && a.kind == Kind::Dir {
        for (name, attr) in ctx.vfs.readdir(path).unwrap_or_default() {
            let href = href_of(&ctx.secret, &join(path, &name), attr.kind == Kind::Dir);
            out.push_str(&entry_xml(&href, &name, &attr));
        }
    }
    out.push_str("</D:multistatus>\n");
    xml(StatusCode::MULTI_STATUS, out)
}

fn proppatch(ctx: &Ctx, path: &str) -> Response<Body> {
    let Some(a) = ctx.vfs.getattr(path) else {
        return plain(StatusCode::NOT_FOUND, "not found");
    };
    let href = href_of(&ctx.secret, path, a.kind == Kind::Dir);
    xml(
        StatusCode::MULTI_STATUS,
        format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<D:multistatus xmlns:D=\"DAV:\"><D:response><D:href>{}</D:href><D:propstat><D:prop/><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>\n",
            xml_escape(&href)
        ),
    )
}

fn lock(v: &Vfs, path: &str) -> Response<Body> {
    if !parent_ok(v, path) {
        return plain(StatusCode::CONFLICT, "the folder above is not there");
    }
    let token = format!("opaquelocktoken:{}", random_hex());
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<D:prop xmlns:D=\"DAV:\"><D:lockdiscovery><D:activelock><D:locktype><D:write/></D:locktype><D:lockscope><D:exclusive/></D:lockscope><D:depth>0</D:depth><D:timeout>Second-3600</D:timeout><D:locktoken><D:href>{token}</D:href></D:locktoken></D:activelock></D:lockdiscovery></D:prop>\n"
    );
    with(
        xml(StatusCode::OK, body),
        "lock-token",
        &format!("<{token}>"),
    )
}

enum Span {
    Whole,
    Part(u64, u64),
    Bad,
}

/// One byte range (`bytes=a-b`, `a-`, `-n`). Several ranges, or anything unreadable, is the whole file.
fn parse_range(h: Option<&str>, size: u64) -> Span {
    let Some(spec) = h.and_then(|h| h.trim().strip_prefix("bytes=")) else {
        return Span::Whole;
    };
    let Some((a, b)) = spec.split_once('-') else {
        return Span::Whole;
    };
    if spec.contains(',') {
        return Span::Whole;
    }
    let (a, b) = (a.trim(), b.trim());
    match (a.parse::<u64>(), b.parse::<u64>()) {
        (Err(_), Ok(n)) if a.is_empty() => {
            if n == 0 || size == 0 {
                Span::Bad
            } else {
                Span::Part(size.saturating_sub(n), size - 1)
            }
        }
        (Ok(s), Err(_)) if b.is_empty() => {
            if s >= size {
                Span::Bad
            } else {
                Span::Part(s, size - 1)
            }
        }
        (Ok(s), Ok(e)) if s <= e => {
            if s >= size {
                Span::Bad
            } else {
                Span::Part(s, e.min(size - 1))
            }
        }
        _ => Span::Whole,
    }
}

async fn get(v: &Vfs, req: &Request<Incoming>, path: &str, head: bool) -> Response<Body> {
    let Some(a) = v.getattr(path) else {
        return plain(StatusCode::NOT_FOUND, "not found");
    };
    if a.kind == Kind::Dir {
        return with(
            plain(StatusCode::METHOD_NOT_ALLOWED, "that is a folder"),
            "allow",
            ALLOW,
        );
    }
    let a = if head {
        a
    } else {
        // fetched now, so a file that cannot be fetched fails here and not halfway through the answer
        if let Err(e) = v.open(path).await {
            return fail(e);
        }
        v.getattr(path).unwrap_or(a)
    };
    let range = req
        .headers()
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok());
    let (code, start, len) = match parse_range(range, a.size) {
        Span::Whole => (StatusCode::OK, 0, a.size),
        Span::Part(s, e) => (StatusCode::PARTIAL_CONTENT, s, e - s + 1),
        Span::Bad => {
            return with(
                status(StatusCode::RANGE_NOT_SATISFIABLE),
                "content-range",
                &format!("bytes */{}", a.size),
            );
        }
    };
    let body: Body = if head || len == 0 {
        full(Bytes::new())
    } else {
        let state = (v.clone(), path.to_string(), start, start + len);
        let stream = futures_util::stream::unfold(state, |(v, p, pos, end)| async move {
            if pos >= end {
                return None;
            }
            let want = PIECE.min((end - pos) as usize);
            match v.read(&p, pos, want).await {
                Ok(d) if !d.is_empty() => {
                    let n = d.len() as u64;
                    Some((Ok(Frame::data(Bytes::from(d))), (v, p, pos + n, end)))
                }
                Ok(_) => Some((
                    Err(std::io::ErrorKind::UnexpectedEof.into()),
                    (v, p, end, end),
                )),
                Err(e) => Some((Err(std::io::Error::other(e.to_string())), (v, p, end, end))),
            }
        });
        StreamBody::new(stream).boxed()
    };
    let mut r = Response::new(body);
    *r.status_mut() = code;
    let h = r.headers_mut();
    h.insert(header::CONTENT_LENGTH, header::HeaderValue::from(len));
    h.insert(
        header::ACCEPT_RANGES,
        header::HeaderValue::from_static("bytes"),
    );
    h.insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/octet-stream"),
    );
    if let Ok(x) = header::HeaderValue::from_str(&http_date(secs_of(&a))) {
        h.insert(header::LAST_MODIFIED, x);
    }
    if let Ok(x) = header::HeaderValue::from_str(&etag(&a)) {
        h.insert(header::ETAG, x);
    }
    if code == StatusCode::PARTIAL_CONTENT {
        if let Ok(x) =
            header::HeaderValue::from_str(&format!("bytes {start}-{}/{}", start + len - 1, a.size))
        {
            h.insert(header::CONTENT_RANGE, x);
        }
    }
    r
}

fn parent_ok(v: &Vfs, path: &str) -> bool {
    let p = parent(path);
    p.is_empty() || v.getattr(p).is_some_and(|a| a.kind == Kind::Dir)
}

async fn put(v: &Vfs, req: Request<Incoming>, path: &str) -> Response<Body> {
    if path.is_empty() {
        return with(
            plain(StatusCode::METHOD_NOT_ALLOWED, "that is the folder"),
            "allow",
            ALLOW,
        );
    }
    let existing = v.getattr(path);
    if existing.as_ref().is_some_and(|a| a.kind == Kind::Dir) {
        return with(
            plain(StatusCode::METHOD_NOT_ALLOWED, "that is a folder"),
            "allow",
            ALLOW,
        );
    }
    if !parent_ok(v, path) {
        return plain(StatusCode::CONFLICT, "the folder above is not there");
    }
    // The body is received whole into a private file first: the view (and so the cloud machine's file) is not touched until every
    // byte is here, so an upload that stalls or breaks off leaves what was there as it was.
    let staged = match receive(req).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let created = existing.is_none();
    // installed in one step: the old content stays whole until the new file replaces it (`Vfs::install`)
    if let Err(e) = v.install(path, &staged.path, 0o644).await {
        return fail(e);
    }
    // a PUT that has answered is on the cloud machine, not only in the cache
    if let Err(e) = v.flush(path).await {
        return fail(e);
    }
    status(if created {
        StatusCode::CREATED
    } else {
        StatusCode::NO_CONTENT
    })
}

/// An upload held in a private file (0600, in the temp folder), removed when this is dropped.
struct Staged {
    path: std::path::PathBuf,
}

impl Drop for Staged {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// The whole body of `req` in a temporary file, or the answer to give when it does not arrive (every wait has a deadline).
async fn receive(req: Request<Incoming>) -> Result<Staged, Early> {
    use tokio::io::AsyncWriteExt;
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let path = std::env::temp_dir().join(format!(
        "avr-dav-upload-{}-{}",
        std::process::id(),
        N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let file = opts.open(&path).map_err(|_| {
        plain(
            StatusCode::INSUFFICIENT_STORAGE,
            "no room to receive the upload",
        )
    })?;
    let staged = Staged { path };
    let mut file = tokio::fs::File::from_std(file);
    let mut body = req.into_body();
    loop {
        match tokio::time::timeout(CLIENT_WAIT, body.frame()).await {
            Err(_) => return Err(no(StatusCode::REQUEST_TIMEOUT, "the upload stopped")),
            Ok(None) => break,
            Ok(Some(Err(_))) => return Err(no(StatusCode::BAD_REQUEST, "the upload broke off")),
            Ok(Some(Ok(frame))) => {
                if let Ok(data) = frame.into_data() {
                    file.write_all(&data).await.map_err(|_| {
                        plain(
                            StatusCode::INSUFFICIENT_STORAGE,
                            "no room to receive the upload",
                        )
                    })?;
                }
            }
        }
    }
    file.flush().await.map_err(|_| {
        plain(
            StatusCode::INSUFFICIENT_STORAGE,
            "no room to receive the upload",
        )
    })?;
    Ok(staged)
}

async fn mkcol(v: &Vfs, req: &Request<Incoming>, path: &str) -> Response<Body> {
    let has_body = req
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|n| n.trim() != "0");
    if has_body {
        return plain(StatusCode::UNSUPPORTED_MEDIA_TYPE, "no body expected");
    }
    if path.is_empty() || v.getattr(path).is_some() {
        return with(
            plain(StatusCode::METHOD_NOT_ALLOWED, "already there"),
            "allow",
            ALLOW,
        );
    }
    if !parent_ok(v, path) {
        return plain(StatusCode::CONFLICT, "the folder above is not there");
    }
    match v.mkdir(path).await {
        Ok(()) => status(StatusCode::CREATED),
        Err(e) => fail(e),
    }
}

/// `path` and everything below it, parents before children.
fn tree(v: &Vfs, path: &str) -> Vec<(String, Kind)> {
    let mut out = Vec::new();
    let mut stack = vec![path.to_string()];
    while let Some(p) = stack.pop() {
        let kind = v.getattr(&p).map_or(Kind::File, |a| a.kind);
        if kind == Kind::Dir {
            for (name, _) in v.readdir(&p).unwrap_or_default() {
                stack.push(join(&p, &name));
            }
        }
        out.push((p, kind));
    }
    out
}

async fn remove_tree(v: &Vfs, path: &str) -> Result<(), VfsError> {
    for (p, _) in tree(v, path).into_iter().rev() {
        v.remove(&p).await?;
    }
    Ok(())
}

async fn delete(v: &Vfs, path: &str) -> Response<Body> {
    if path.is_empty() {
        return plain(StatusCode::FORBIDDEN, "the folder itself is not deleted");
    }
    if v.getattr(path).is_none() {
        return plain(StatusCode::NOT_FOUND, "not found");
    }
    match remove_tree(v, path).await {
        Ok(()) => status(StatusCode::NO_CONTENT),
        Err(e) => fail(e),
    }
}

/// The checks MOVE and COPY share. `Ok(replaces)`: whether something at the destination is to be replaced.
fn move_checks(v: &Vfs, req: &Request<Incoming>, from: &str, to: &str) -> Result<bool, Early> {
    if from.is_empty() || to.is_empty() || from == to {
        return Err(no(StatusCode::FORBIDDEN, "not that"));
    }
    // one inside the other, either way: replacing the destination would clear the source away first
    if to.starts_with(&format!("{from}/")) || from.starts_with(&format!("{to}/")) {
        return Err(no(
            StatusCode::FORBIDDEN,
            "a folder cannot go into itself or over what holds it",
        ));
    }
    if v.getattr(from).is_none() {
        return Err(no(StatusCode::NOT_FOUND, "not found"));
    }
    if !parent_ok(v, to) {
        return Err(no(
            StatusCode::CONFLICT,
            "the folder above the destination is not there",
        ));
    }
    let replaces = v.getattr(to).is_some();
    let overwrite = req
        .headers()
        .get("overwrite")
        .and_then(|v| v.to_str().ok())
        .is_none_or(|o| !o.trim().eq_ignore_ascii_case("f"));
    if replaces && !overwrite {
        return Err(no(StatusCode::PRECONDITION_FAILED, "already there"));
    }
    Ok(replaces)
}

fn both_files(v: &Vfs, a: &str, b: &str) -> bool {
    v.getattr(a).is_some_and(|x| x.kind == Kind::File)
        && v.getattr(b).is_some_and(|x| x.kind == Kind::File)
}

async fn move_to(v: &Vfs, req: &Request<Incoming>, from: &str, to: &str) -> Response<Body> {
    let replaces = match move_checks(v, req, from, to) {
        Ok(r) => r,
        Err(r) => return *r,
    };
    // a file over a file is replaced by the rename itself, in one step; anything else is cleared away first
    if replaces && !both_files(v, from, to) {
        if let Err(e) = remove_tree(v, to).await {
            return fail(e);
        }
    }
    match v.rename(from, to).await {
        Ok(()) => status(if replaces {
            StatusCode::NO_CONTENT
        } else {
            StatusCode::CREATED
        }),
        Err(e) => fail(e),
    }
}

async fn copy_file(v: &Vfs, from: &str, to: &str) -> Result<(), VfsError> {
    if v.getattr(to).is_some() {
        v.truncate(to, 0).await?;
    } else {
        v.create(to, 0o644)?;
    }
    let mut pos = 0u64;
    loop {
        let d = v.read(from, pos, PIECE).await?;
        if d.is_empty() {
            break;
        }
        v.write(to, pos, &d).await?;
        pos += d.len() as u64;
    }
    v.flush(to).await
}

async fn copy_to(v: &Vfs, req: &Request<Incoming>, from: &str, to: &str) -> Response<Body> {
    let replaces = match move_checks(v, req, from, to) {
        Ok(r) => r,
        Err(r) => return *r,
    };
    if replaces && !both_files(v, from, to) {
        if let Err(e) = remove_tree(v, to).await {
            return fail(e);
        }
    }
    for (p, kind) in tree(v, from) {
        let dest = format!("{to}{}", &p[from.len()..]);
        let done = if kind == Kind::Dir {
            v.mkdir(&dest).await
        } else {
            copy_file(v, &p, &dest).await
        };
        if let Err(e) = done {
            return fail(e);
        }
    }
    status(if replaces {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::CREATED
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_paths_under_the_secret_get_in_and_none_climb_out() {
        let s = "0123456789abcdef0123456789abcdef";
        assert_eq!(view_path(&format!("/{s}/"), s), Ok(String::new()));
        assert_eq!(view_path(&format!("/{s}"), s), Ok(String::new()));
        assert_eq!(
            view_path(&format!("/{s}/a/b%20c.txt"), s),
            Ok("a/b c.txt".into())
        );
        assert_eq!(view_path(&format!("/{s}//a///b/"), s), Ok("a/b".into()));
        for bad in [
            "/",
            "/a.txt",
            "/0000/a.txt",
            &format!("/{s}x/a"),
            &format!("/{}/a", &s[1..]),
        ] {
            assert_eq!(view_path(bad, s), Err(StatusCode::NOT_FOUND), "{bad}");
        }
        for bad in [
            format!("/{s}/../x"),
            format!("/{s}/a/%2e%2e/x"),
            format!("/{s}/./x"),
            format!("/{s}/a%00b"),
            format!("/{s}/%zz"),
        ] {
            assert_eq!(view_path(&bad, s), Err(StatusCode::BAD_REQUEST), "{bad}");
        }
    }

    #[test]
    fn times_are_written_the_way_webdav_clients_read_them() {
        assert_eq!(http_date(784_111_777), "Sun, 06 Nov 1994 08:49:37 GMT");
        assert_eq!(iso_date(784_111_777), "1994-11-06T08:49:37Z");
        assert_eq!(http_date(0), "Thu, 01 Jan 1970 00:00:00 GMT");
        assert_eq!(http_date(1_709_164_800), "Thu, 29 Feb 2024 00:00:00 GMT");
        assert_eq!(iso_date(4_102_444_799), "2099-12-31T23:59:59Z");
    }

    #[test]
    fn one_byte_range_is_understood_and_the_rest_is_the_whole_file() {
        let r = |h: &str, size| match parse_range(Some(h), size) {
            Span::Whole => "whole".to_string(),
            Span::Part(a, b) => format!("{a}-{b}"),
            Span::Bad => "bad".to_string(),
        };
        assert_eq!(r("bytes=0-9", 100), "0-9");
        assert_eq!(r("bytes=90-", 100), "90-99");
        assert_eq!(r("bytes=-10", 100), "90-99");
        assert_eq!(r("bytes=50-500", 100), "50-99");
        assert_eq!(r("bytes=100-", 100), "bad");
        assert_eq!(r("bytes=-0", 100), "bad");
        assert_eq!(r("bytes=0-1,5-6", 100), "whole");
        assert_eq!(r("lines=1-2", 100), "whole");
        assert_eq!(r("bytes=9-3", 100), "whole");
        assert!(matches!(parse_range(None, 5), Span::Whole));
    }

    #[test]
    fn names_are_escaped_for_the_address_and_the_xml() {
        assert_eq!(percent_encode("a b/é&.txt"), "a%20b/%C3%A9%26.txt");
        assert_eq!(xml_escape("a<b>&\"'"), "a&lt;b&gt;&amp;&quot;&apos;");
        assert_eq!(percent_decode("a%20b%C3%A9").as_deref(), Some("a bé"));
        assert_eq!(percent_decode("%C3"), None);
    }
}
