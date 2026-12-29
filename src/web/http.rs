//! One request per connection. tiny_http drains unread Content-Length bytes on
//! drop, so enforce the panel's limits while we still own the socket instead.

use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::net::{IpAddr, Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use super::{handle_request, Access, WebApp, COOKIE, COOKIE_SECONDS, MAX_BODY};

const MAX_HEAD: u64 = 16 * 1024;
const IO_TIMEOUT: Duration = Duration::from_secs(3);

pub(super) struct Request<'a> {
    pub method: &'a str,
    pub path: &'a str,
    headers: &'a [httparse::Header<'a>],
    input: &'a mut dyn Read,
    output: &'a mut dyn Write,
}

impl<'a> Request<'a> {
    pub fn new<'b: 'a>(
        parsed: httparse::Request<'a, 'b>,
        input: &'a mut dyn Read,
        output: &'a mut dyn Write,
    ) -> Self {
        Self {
            method: parsed.method.unwrap_or_default(),
            path: parsed.path.unwrap_or_default().split('?').next().unwrap_or(""),
            headers: parsed.headers,
            input,
            output,
        }
    }

    pub fn header(&self, name: &str) -> Option<&'a str> {
        let header = self.headers.iter().find(|h| h.name.eq_ignore_ascii_case(name))?;
        std::str::from_utf8(header.value).ok()
    }

    pub fn body_length(&self) -> Option<usize> {
        let value = self.header("Content-Length")?;
        if !value.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        value.parse().ok()
    }

    fn valid_headers(&self) -> bool {
        // Don't let a second field, a non-text value or a different framing
        // rule disagree with the one used for authentication or body limits.
        let single = [
            "Host", "Origin", "Content-Type", "Content-Length", "Expect", "Cookie",
        ];
        self.headers.iter().all(|h| h.value.is_ascii())
            && single.iter().all(|name| {
                self.headers
                    .iter()
                    .filter(|h| h.name.eq_ignore_ascii_case(name))
                    .nth(1)
                    .is_none()
            })
            && self.header("Transfer-Encoding").is_none()
            && (self.header("Content-Length").is_none()
                || self.body_length().is_some_and(|n| n <= MAX_BODY))
    }

    pub fn read_body(&mut self, body: &mut [u8]) -> io::Result<()> {
        if self.header("Expect").is_some() {
            self.output.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
            self.output.flush()?;
        }
        self.input.read_exact(body)
    }

    pub fn respond(
        self,
        status: u16,
        content_type: &str,
        body: &[u8],
        token: Option<&str>,
    ) -> io::Result<()> {
        write!(
            self.output,
            "HTTP/1.1 {status} {}\r\nConnection: close\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n\
             Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\n\
             Content-Security-Policy: frame-ancestors 'none'\r\n",
            tiny_http::StatusCode(status).default_reason_phrase(),
            body.len()
        )?;
        if let Some(token) = token {
            write!(self.output, "Set-Cookie: {COOKIE}={token}; Path=/; Max-Age={COOKIE_SECONDS}; HttpOnly; SameSite=Lax\r\n")?;
        }
        self.output.write_all(b"\r\n")?;
        if self.method != "HEAD" {
            self.output.write_all(body)?;
        }
        self.output.flush()
    }
}

pub(super) fn handle(
    app: &WebApp,
    access: Option<&Access>,
    peer: IpAddr,
    port: u16,
    input: &mut impl BufRead,
    output: &mut impl Write,
) -> io::Result<()> {
    const BAD_REQUEST: &[u8] =
        b"HTTP/1.1 400 Bad Request\r\nConnection: close\r\nContent-Length: 0\r\n\r\n";
    let mut head = Vec::new();
    let mut limited = input.by_ref().take(MAX_HEAD);
    loop {
        let n = limited.read_until(b'\n', &mut head)?;
        if n == 0 || !head.ends_with(b"\r\n") {
            return output.write_all(BAD_REQUEST);
        }
        if n == 2 {
            break;
        }
    }
    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut parsed = httparse::Request::new(&mut headers);
    if parsed.parse(&head) != Ok(httparse::Status::Complete(head.len())) {
        return output.write_all(BAD_REQUEST);
    }
    let request = Request::new(parsed, input, output);
    if !request.valid_headers() {
        super::send_json(request, 400, &serde_json::json!({"error": "invalid request headers"}));
        return Ok(());
    }
    if request
        .header("Expect")
        .is_some_and(|v| !v.eq_ignore_ascii_case("100-continue"))
    {
        return request.respond(417, "text/plain", b"Expectation failed", None);
    }
    handle_request(app, access, peer, request, port);
    Ok(())
}

// Refresh the remaining budget, not the deadline, on partial reads/writes.
struct Timed<'a> {
    socket: &'a TcpStream,
    deadline: Option<Instant>,
}

impl Timed<'_> {
    fn remaining(&mut self) -> io::Result<Duration> {
        self.deadline
            .get_or_insert_with(|| Instant::now() + IO_TIMEOUT)
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or(io::ErrorKind::TimedOut.into())
    }
}

impl Read for Timed<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let remaining = self.remaining()?;
        self.socket.set_read_timeout(Some(remaining))?;
        self.socket.read(buf)
    }
}

impl Write for Timed<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let remaining = self.remaining()?;
        self.socket.set_write_timeout(Some(remaining))?;
        self.socket.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.socket.flush()
    }
}

pub(super) fn run(server: TcpListener, port: u16, access: Option<&Access>, stop: &AtomicBool) {
    let app = WebApp::new();
    // Separate bounded queues reserve workers for this computer even when
    // remote clients stall. A full queue closes the new socket immediately.
    let (local, local_rx) = mpsc::sync_channel::<(Arc<TcpStream>, IpAddr)>(4);
    let (lan, lan_rx) = mpsc::sync_channel(4);
    let (local_rx, lan_rx) = (Mutex::new(local_rx), Mutex::new(lan_rx));
    std::thread::scope(|scope| {
        let lan_workers = if access.is_some() { 4 } else { 0 };
        for (queue, count) in [(&local_rx, 2), (&lan_rx, lan_workers)] {
            let app = &app;
            for _ in 0..count {
                scope.spawn(move || loop {
                    let next = queue.lock().unwrap().recv();
                    let Ok((socket, peer)) = next else { break };
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    let stream = || Timed {
                        socket: &socket,
                        deadline: None,
                    };
                    let _ = handle(
                        app,
                        access,
                        peer,
                        port,
                        &mut BufReader::new(stream()),
                        &mut BufWriter::new(stream()),
                    );
                });
            }
        }
        let mut clients: Vec<Weak<TcpStream>> = Vec::new();
        loop {
            let incoming = server.accept();
            if stop.load(Ordering::Acquire) {
                break;
            }
            let Ok((socket, peer)) = incoming else {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            };
            let queue = if peer.ip().is_loopback() { &local } else { &lan };
            let socket = Arc::new(socket);
            clients.retain(|client| client.strong_count() != 0);
            clients.push(Arc::downgrade(&socket));
            let _ = queue.try_send((socket, peer.ip()));
        }
        drop((local, lan));
        for socket in clients.iter().filter_map(Weak::upgrade) {
            let _ = socket.shutdown(Shutdown::Both);
        }
    });
}
