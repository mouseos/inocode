//! The connection to the inocode-server of another machine: WebSocket, one frame of the protocol
//! per text message (docs/evidence/remote-access.md), opened with the machine's password.

use crate::hosts::Host;
use serde_json::{json, Value};
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tungstenite::protocol::{Role, WebSocketConfig};
use tungstenite::{HandshakeError, Message, WebSocket};

/// The server reads no larger message: 16 MiB of JSON and the envelope around it.
const MAX_MESSAGE: usize = 16 * 1024 * 1024;
const ENVELOPE: usize = 256;
const CONNECT: Duration = Duration::from_secs(5);
/// How long an answer to the handshake and to the password may take; the server checks the
/// password slowly on purpose.
const ANSWER: Duration = Duration::from_secs(10);
/// The whole of opening a connection, however many addresses the name has.
pub(super) const OPEN: Duration = Duration::from_secs(25);
/// After this long without a byte from the server it is sent a ping, and again; a link that stays
/// silent past `SILENT` is dead.
const PING: Duration = Duration::from_secs(10);
const SILENT: Duration = Duration::from_secs(25);
/// A piece of what is sent that does not leave in this time: the link is dead.
const WRITE: Duration = Duration::from_secs(20);
const PIECE: usize = 16 * 1024;
/// How soon the reader sees that the connection was ended from this side.
const WAKE: Duration = Duration::from_millis(500);

/// Why a connection could not be opened.
pub(super) enum Failure {
    /// Trying again by itself would only bring the server to refuse every password for longer.
    Refused(String),
    Other(String),
}

/// The socket as both directions use it: what is written goes out whole, so the frames of the
/// reader's pongs and of the writer do not mix.
#[derive(Clone)]
struct Shared {
    stream: Arc<TcpStream>,
    writing: Arc<Mutex<()>>,
    /// When the link last showed that it is alive.
    alive: Arc<Mutex<Instant>>,
    ended: Arc<AtomicBool>,
}

impl Shared {
    fn new(stream: TcpStream) -> Shared {
        Shared {
            stream: Arc::new(stream),
            writing: Arc::default(),
            alive: Arc::new(Mutex::new(Instant::now())),
            ended: Arc::default(),
        }
    }

    fn is_alive(&self) {
        *self.alive.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
    }

    fn silence(&self) -> Duration {
        self.alive
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .elapsed()
    }

    /// Ends the connection: both directions let go of the socket, which closes it with a reset.
    /// What has not reached the other side yet is dropped, not delivered when the link comes
    /// back, as it would be after a `shutdown`: a message must not arrive after it was given back.
    fn end(&self) {
        reset_on_close(&self.stream);
        self.ended.store(true, Ordering::Relaxed);
    }
}

impl Read for Shared {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = (&*self.stream).read(buf)?;
        self.is_alive();
        Ok(n)
    }
}

impl Write for Shared {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let _turn = self.writing.lock().unwrap_or_else(|e| e.into_inner());
        for (n, piece) in buf.chunks(PIECE).enumerate() {
            if self.ended.load(Ordering::Relaxed) {
                return Err(ErrorKind::ConnectionAborted.into());
            }
            (&*self.stream).write_all(piece)?;
            // The first piece only says that the system took it; the later ones leave as the
            // other side takes what came before.
            if n > 0 {
                self.is_alive();
            }
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(windows)]
fn reset_on_close(stream: &TcpStream) {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::{setsockopt, LINGER, SOL_SOCKET, SO_LINGER};
    let linger = LINGER {
        l_onoff: 1,
        l_linger: 0,
    };
    // SAFETY: the socket is open while `stream` is borrowed, and the option is a LINGER of the
    // length given.
    unsafe {
        setsockopt(
            stream.as_raw_socket() as _,
            SOL_SOCKET as _,
            SO_LINGER as _,
            std::ptr::from_ref(&linger).cast(),
            std::mem::size_of::<LINGER>() as i32,
        );
    }
}

#[cfg(unix)]
fn reset_on_close(stream: &TcpStream) {
    use std::os::fd::AsRawFd;
    let linger = libc::linger {
        l_onoff: 1,
        l_linger: 0,
    };
    // SAFETY: the socket is open while `stream` is borrowed, and the option is a linger of the
    // length given.
    unsafe {
        libc::setsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_LINGER,
            std::ptr::from_ref(&linger).cast(),
            std::mem::size_of::<libc::linger>() as libc::socklen_t,
        );
    }
}

/// An open connection. Its messages are sent by a thread of their own, so a slow link does not
/// keep the person from doing something else, like leaving this machine.
pub(crate) struct Remote {
    out: Sender<Message>,
    socket: Shared,
    /// None in the half that only sends.
    reader: Option<WebSocket<Shared>>,
    pinged: Instant,
}

fn config() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE + ENVELOPE))
        .max_frame_size(Some(MAX_MESSAGE + ENVELOPE))
}

fn timed_out(e: &tungstenite::Error) -> bool {
    matches!(e, tungstenite::Error::Io(e)
        if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut))
}

fn lost() -> String {
    crate::i18n::tr("サーバーとの接続が切れました")
}

fn silent() -> String {
    crate::i18n::tr("サーバーからの応答がありません")
}

/// Opens the connection to `host` and gives its password, unless `until` has passed or `stop` is
/// set: a password nobody waits for any more would count among the wrong ones. The name's lookup
/// has no limit of its own, so not for a thread that has something else to do.
pub(super) fn open(host: &Host, until: Instant, stop: &AtomicBool) -> Result<Remote, Failure> {
    let other = Failure::Other;
    let left = || match stop.load(Ordering::SeqCst) {
        true => None,
        false => until
            .checked_duration_since(Instant::now())
            .filter(|left| !left.is_zero()),
    };
    let (name, port) = crate::hosts::split_address(&host.address)
        .ok_or_else(|| other(crate::i18n::tr("アドレスが正しくありません")))?;
    let addresses = (name.as_str(), port)
        .to_socket_addrs()
        .map_err(|_| other(crate::i18n::trf("{} が見つかりません", &[&name])))?;
    let mut stream = Err(crate::i18n::trf("{} が見つかりません", &[&name]));
    for address in addresses {
        let Some(left) = left() else {
            return Err(other(silent()));
        };
        stream =
            TcpStream::connect_timeout(&address, CONNECT.min(left)).map_err(|e| match e.kind() {
                ErrorKind::TimedOut => {
                    crate::i18n::trf("{} から応答がありません", &[&host.address])
                }
                ErrorKind::ConnectionRefused => {
                    crate::i18n::trf("{} でリモート接続が有効になっていません", &[&host.address])
                }
                _ => e.to_string(),
            });
        if stream.is_ok() {
            break;
        }
    }
    let stream = stream.map_err(other)?;
    let _ = stream.set_nodelay(true);
    let Some(wait) = left() else {
        return Err(other(silent()));
    };
    let _ = stream.set_read_timeout(Some(ANSWER.min(wait)));
    let _ = stream.set_write_timeout(Some(WRITE));
    let socket = Shared::new(stream);
    let url = match name.contains(':') {
        true => format!("ws://[{name}]:{port}/"),
        false => format!("ws://{name}:{port}/"),
    };
    let (mut reader, _) =
        tungstenite::client::client_with_config(url.as_str(), socket.clone(), Some(config()))
            .map_err(|e| match e {
                HandshakeError::Interrupted(_) => other(silent()),
                HandshakeError::Failure(e) if timed_out(&e) => other(silent()),
                HandshakeError::Failure(_) => other(crate::i18n::trf(
                    "{} は inocode のリモート接続ではありません",
                    &[&host.address],
                )),
            })?;
    if left().is_none() {
        socket.end();
        return Err(other(silent()));
    }
    sign_in(&mut reader, &host.password)?;
    let _ = socket.stream.set_read_timeout(Some(WAKE));
    let (out, messages) = mpsc::channel();
    let writer = socket.clone();
    std::thread::spawn(move || write(writer, messages));
    Ok(Remote {
        out,
        socket,
        reader: Some(reader),
        pinged: Instant::now(),
    })
}

fn sign_in(reader: &mut WebSocket<Shared>, password: &str) -> Result<(), Failure> {
    let auth = json!({ "id": 0, "method": "auth", "params": { "password": password } });
    reader
        .send(Message::text(envelope(0, &auth)))
        .map_err(|_| Failure::Other(lost()))?;
    let deadline = Instant::now() + ANSWER;
    let answer = loop {
        match reader.read() {
            Ok(Message::Text(text)) => break message_of(&text).unwrap_or(Value::Null),
            Ok(Message::Close(_)) => return Err(Failure::Other(lost())),
            Ok(_) if Instant::now() < deadline => {}
            Err(e) if !timed_out(&e) => return Err(Failure::Other(lost())),
            _ => return Err(Failure::Other(silent())),
        }
    };
    if answer
        .pointer("/result/authenticated")
        .and_then(Value::as_bool)
        == Some(true)
    {
        return Ok(());
    }
    let said = answer
        .pointer("/error/message")
        .and_then(Value::as_str)
        .unwrap_or("");
    Err(
        match answer.pointer("/error/code").and_then(Value::as_str) {
            Some("unauthorized") => Failure::Refused(crate::i18n::tr("パスワードが違います")),
            Some("too_many_attempts") => {
                let seconds: String = said.chars().filter(char::is_ascii_digit).collect();
                Failure::Refused(crate::i18n::trf(
                    "パスワードの間違いが続いたため、{} 秒間は接続できません",
                    &[&seconds],
                ))
            }
            _ => Failure::Other(crate::i18n::trf(
                "サーバーの認証に失敗しました: {}",
                &[&said],
            )),
        },
    )
}

fn envelope(stream_id: u64, message: &Value) -> String {
    format!("{{\"stream_id\":{stream_id},\"message\":{message}}}")
}

fn message_of(text: &str) -> Option<Value> {
    serde_json::from_str::<Value>(text)
        .ok()?
        .get_mut("message")
        .map(Value::take)
}

fn write(socket: Shared, messages: Receiver<Message>) {
    let mut writer = WebSocket::from_raw_socket(socket.clone(), Role::Client, Some(config()));
    for message in messages {
        if writer.send(message).is_err() {
            break;
        }
    }
    // The reader, if there still is one, sees the end too.
    socket.end();
}

impl Remote {
    /// The half that reads; this one goes on sending.
    pub(super) fn reader(&mut self) -> Remote {
        Remote {
            out: self.out.clone(),
            socket: self.socket.clone(),
            reader: self.reader.take(),
            pinged: self.pinged,
        }
    }

    pub(super) fn close(&self) {
        self.socket.end();
    }

    pub(super) fn send(&self, id: u64, value: &Value) -> Result<(), String> {
        let text = envelope(id, value);
        if text.len() > MAX_MESSAGE {
            return Err(crate::i18n::tr("送る内容が大きすぎます"));
        }
        self.out.send(Message::text(text)).map_err(|_| lost())
    }

    /// The next message, or none when only a ping was sent or answered.
    pub(super) fn poll(&mut self) -> Result<Vec<Value>, String> {
        let Some(reader) = &mut self.reader else {
            return Ok(Vec::new());
        };
        loop {
            match reader.read() {
                Ok(Message::Text(text)) => return Ok(message_of(&text).into_iter().collect()),
                Ok(Message::Close(_)) => return Err(lost()),
                Ok(_) => return Ok(Vec::new()),
                Err(e) if !timed_out(&e) => return Err(lost()),
                Err(_) if self.socket.ended.load(Ordering::Relaxed) => return Err(lost()),
                Err(_) => {}
            }
            let silence = self.socket.silence();
            if silence > SILENT {
                return Err(silent());
            }
            if silence > PING && self.pinged.elapsed() > PING {
                self.pinged = Instant::now();
                self.out
                    .send(Message::Ping(Default::default()))
                    .map_err(|_| lost())?;
                return Ok(Vec::new());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::*;
    use std::net::TcpListener;

    const PASSWORD: &str = "open sesame";

    /// A server of another machine that lets one connection in at a time: `answer` gets the
    /// connection's number and a request, and gives the answer, or None to end the connection.
    /// The methods asked are kept.
    fn server(
        answer: impl Fn(u32, &Value) -> Option<Value> + Send + 'static,
    ) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let kept = asked.clone();
        std::thread::spawn(move || {
            for (n, stream) in (1..).zip(listener.incoming()) {
                #[allow(clippy::result_large_err)]
                let no_origin = |request: &tungstenite::handshake::server::Request, response| {
                    assert!(request.headers().get("origin").is_none());
                    Ok(response)
                };
                let Ok(mut socket) = tungstenite::accept_hdr(stream.unwrap(), no_origin) else {
                    continue;
                };
                while let Ok(message) = socket.read() {
                    let Message::Text(text) = message else {
                        continue;
                    };
                    let envelope: Value = serde_json::from_str(&text).unwrap();
                    assert_eq!(envelope.as_object().unwrap().len(), 2);
                    let request = &envelope["message"];
                    let method = request["method"].as_str().unwrap();
                    kept.lock().unwrap().push(method.to_string());
                    let mut reply = match method {
                        "auth" if request["params"]["password"] == PASSWORD => {
                            json!({ "result": { "authenticated": true } })
                        }
                        "auth" => json!({ "error": { "code": "unauthorized", "message": "no" } }),
                        _ => match answer(n, request) {
                            Some(result) => json!({ "result": result }),
                            None => break,
                        },
                    };
                    reply["id"] = request["id"].clone();
                    let refused = method == "auth" && reply.get("error").is_some();
                    let text = envelope_text(&envelope["stream_id"], &reply);
                    if socket.send(Message::text(text)).is_err() || refused {
                        break;
                    }
                }
            }
        });
        (address, asked)
    }

    fn envelope_text(stream: &Value, message: &Value) -> String {
        envelope(stream.as_u64().unwrap(), message)
    }

    fn host(address: &str, password: &str) -> Host {
        Host {
            id: address.into(),
            name: "far".into(),
            address: address.into(),
            password: password.into(),
        }
    }

    /// The client itself, connected to `host`, and what it tells the screens.
    fn client(host: Host) -> (Handle, Receiver<Event>) {
        let (tx, rx) = mpsc::channel();
        let cfg = Config {
            ws_url: String::new(),
            stdio_program: String::new(),
            use_stdio: true,
            host: Some(host),
        };
        let tx = Mutex::new(tx);
        let handle = spawn(cfg, move |e| {
            let _ = tx.lock().unwrap().send(e);
        });
        (handle, rx)
    }

    /// The events until one that `wanted` takes, that one last.
    fn until(events: &Receiver<Event>, wanted: impl Fn(&Event) -> bool) -> Vec<Event> {
        let mut seen = Vec::new();
        loop {
            let event = events
                .recv_timeout(Duration::from_secs(20))
                .expect("an event");
            let last = wanted(&event);
            seen.push(event);
            if last {
                return seen;
            }
        }
    }

    /// One empty thread in one folder; the connection ends on `turn/start`. From the second
    /// connection on the thread has `then` of the person.
    fn one_thread(then: Option<&'static str>) -> impl Fn(u32, &Value) -> Option<Value> {
        move |n, request| {
            Some(match request["method"].as_str().unwrap() {
                "thread/list" => json!({ "threads": [
                    { "thread_id": 7, "project": "/work", "messages": 0 }] }),
                "thread/read" => match then.filter(|_| n > 1) {
                    Some(text) => json!({ "messages": [{ "seq": 1, "message": { "body": {
                        "role": "user", "from": "person", "parts": [text] } } }] }),
                    None => json!({ "messages": [] }),
                },
                "turn/start" => return None,
                _ => json!({}),
            })
        }
    }

    #[test]
    fn a_message_lost_with_the_connection_comes_back_and_is_never_sent_again() {
        let (address, asked) = server(one_thread(None));
        let (handle, events) = client(host(&address, PASSWORD));
        until(&events, |e| matches!(e, Event::History(_)));
        handle.send(Command::Prompt("hello".into()));
        let seen = until(&events, |e| matches!(e, Event::Unsent { .. }));
        let Some(Event::Unsent { text, .. }) = seen.last() else {
            unreachable!()
        };
        assert_eq!(text, "hello");
        assert!(seen
            .iter()
            .any(|e| matches!(e, Event::ThreadActive { id, .. } if id == "7")));
        let sent = |m: &str| asked.lock().unwrap().iter().filter(|a| *a == m).count();
        assert_eq!((sent("auth"), sent("turn/start")), (2, 1));
    }

    #[test]
    fn a_message_the_server_has_does_not_come_back() {
        let (address, asked) = server(one_thread(Some("hello")));
        let (handle, events) = client(host(&address, PASSWORD));
        until(&events, |e| matches!(e, Event::History(_)));
        handle.send(Command::Prompt("hello".into()));
        until(&events, |e| matches!(e, Event::History(m) if !m.is_empty()));
        handle.send(Command::Rpc {
            tag: "later".into(),
            method: "settings/get".into(),
            params: json!({}),
        });
        let seen = until(
            &events,
            |e| matches!(e, Event::Rpc { tag, .. } if tag == "later"),
        );
        assert!(!seen.iter().any(|e| matches!(e, Event::Unsent { .. })));
        assert_eq!(
            asked
                .lock()
                .unwrap()
                .iter()
                .filter(|m| *m == "turn/start")
                .count(),
            1
        );
    }

    #[test]
    fn a_refused_password_is_not_tried_again_and_another_machine_can_be_chosen() {
        let (address, asked) = server(one_thread(None));
        let (handle, events) = client(host(&address, "wrong"));
        until(&events, |e| matches!(e, Event::HostRefused(_)));
        assert!(
            events.recv_timeout(Duration::from_secs(3)).is_err(),
            "it waits"
        );
        assert_eq!(asked.lock().unwrap().len(), 1);
        handle.send(Command::SwitchHost(Some(host(&address, PASSWORD))));
        until(&events, |e| matches!(e, Event::HostChanged));
        until(&events, |e| matches!(e, Event::Status(_, Level::Ok)));
    }

    #[test]
    fn machines_chosen_one_after_the_other_are_all_gone_through() {
        // It takes the connection and never answers.
        let silent = TcpListener::bind("127.0.0.1:0").unwrap();
        let silent = silent
            .local_addr()
            .map(|a| (a.to_string(), silent))
            .unwrap();
        let (address, _) = server(one_thread(None));
        let (handle, events) = client(host(&silent.0, PASSWORD));
        handle.send(Command::Prompt("first".into()));
        handle.send(Command::SwitchHost(Some(host(&silent.0, PASSWORD))));
        handle.send(Command::Prompt("second".into()));
        handle.send(Command::SwitchHost(Some(host(&address, PASSWORD))));
        handle.send(Command::Rpc {
            tag: "third".into(),
            method: "settings/get".into(),
            params: json!({}),
        });
        let seen = until(
            &events,
            |e| matches!(e, Event::Rpc { tag, .. } if tag == "third"),
        );
        assert!(matches!(
            seen.last(),
            Some(Event::Rpc { result: Ok(_), .. })
        ));
        let told: Vec<&str> = seen
            .iter()
            .filter_map(|e| match e {
                Event::HostChanged => Some("changed"),
                Event::Unsent { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(told, ["changed", "first", "changed", "second"]);
        // It joins the client's thread.
        handle.shutdown();
    }

    #[test]
    fn a_message_on_its_way_comes_back_after_the_switch() {
        let (address, asked) = server(|n, request| {
            if request["method"] == "turn/start" {
                std::thread::sleep(Duration::from_secs(3));
            }
            one_thread(None)(n, request)
        });
        let (handle, events) = client(host(&address, PASSWORD));
        until(&events, |e| matches!(e, Event::History(_)));
        handle.send(Command::Prompt("hello".into()));
        while !asked.lock().unwrap().iter().any(|m| m == "turn/start") {
            std::thread::sleep(Duration::from_millis(5));
        }
        let (other, _) = server(one_thread(None));
        handle.send(Command::SwitchHost(Some(host(&other, PASSWORD))));
        let before = until(&events, |e| matches!(e, Event::HostChanged));
        assert!(!before.iter().any(|e| matches!(e, Event::Unsent { .. })));
        let after = until(&events, |e| matches!(e, Event::Unsent { .. }));
        assert!(matches!(after.last(), Some(Event::Unsent { text, .. }) if text == "hello"));
    }

    #[test]
    fn a_message_waits_for_the_folder_of_the_first_thread() {
        let (address, asked) = server(|n, request| {
            if request["method"] == "thread/list" {
                std::thread::sleep(Duration::from_millis(300));
            }
            match request["method"] == "turn/start" {
                true => Some(json!({})),
                false => one_thread(None)(n, request),
            }
        });
        let (handle, events) = client(host(&address, PASSWORD));
        handle.send(Command::Prompt("hello".into()));
        let begun = Instant::now();
        while !asked.lock().unwrap().iter().any(|m| m == "turn/start") {
            assert!(begun.elapsed() < Duration::from_secs(20), "it was not sent");
            std::thread::sleep(Duration::from_millis(5));
        }
        // The message is on the screen already: an empty history would take it away.
        assert!(!events.try_iter().any(|e| matches!(
            e,
            Event::Unsent { .. } | Event::NeedFolder | Event::History(_)
        )));
    }

    #[test]
    fn no_password_is_given_once_nobody_waits() {
        for late in [true, false] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap().to_string();
            let stop = Arc::new(AtomicBool::new(false));
            let left = stop.clone();
            let peer = std::thread::spawn(move || {
                let (stream, _) = listener.accept().unwrap();
                #[allow(clippy::result_large_err)]
                let leaves = |_: &tungstenite::handshake::server::Request, response| {
                    match late {
                        true => std::thread::sleep(Duration::from_millis(400)),
                        false => left.store(true, Ordering::SeqCst),
                    }
                    Ok(response)
                };
                tungstenite::accept_hdr(stream, leaves).ok()?.read().ok()
            });
            let until = Instant::now() + Duration::from_millis(if late { 200 } else { 10_000 });
            assert!(open(&host(&address, PASSWORD), until, &stop).is_err());
            assert!(peer.join().unwrap().is_none(), "nothing was sent");
        }
    }

    #[test]
    fn a_link_that_says_nothing_is_dead_and_what_waits_on_it_is_dropped() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_millis(5)))
            .unwrap();
        let (mut peer, _) = listener.accept().unwrap();
        let socket = Shared::new(stream);
        let (out, messages) = mpsc::channel();
        let mut remote = Remote {
            out,
            socket: socket.clone(),
            reader: Some(WebSocket::from_raw_socket(
                socket,
                Role::Client,
                Some(config()),
            )),
            pinged: Instant::now() - PING * 2,
        };
        *remote.socket.alive.lock().unwrap() = Instant::now() - PING * 2;
        assert_eq!(remote.poll().unwrap(), Vec::<Value>::new());
        assert!(matches!(messages.try_recv(), Ok(Message::Ping(_))));
        *remote.socket.alive.lock().unwrap() = Instant::now() - SILENT * 2;
        assert!(remote.poll().is_err());
        remote.close();
        drop(remote);
        let ended = peer.read(&mut [0u8; 1]);
        assert_eq!(ended.unwrap_err().kind(), ErrorKind::ConnectionReset);
    }

    /// Live check against a real inocode-server, reached at each of INOCODE_LIVE_HOSTS
    /// (comma-separated) with INOCODE_REMOTE_PASSWORD: a message, the server stopped and started
    /// (INOCODE_LIVE_SERVER serve, with this process's home folder), the next address, and a
    /// wrong password. Run with: cargo test live_remote -- --ignored --nocapture
    #[test]
    #[ignore]
    fn live_remote() {
        let password = std::env::var("INOCODE_REMOTE_PASSWORD").unwrap();
        let hosts = std::env::var("INOCODE_LIVE_HOSTS").unwrap();
        let start = || {
            let program = std::env::var("INOCODE_LIVE_SERVER").unwrap();
            let mut child = std::process::Command::new(program)
                .arg("serve")
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let out = std::io::BufReader::new(child.stdout.take().unwrap());
            for line in std::io::BufRead::lines(out) {
                if line.unwrap().contains("remote access listening") {
                    break;
                }
            }
            child
        };
        let mut server = start();
        let mut client_now: Option<(Handle, Receiver<Event>)> = None;
        for address in hosts.split(',') {
            let began = Instant::now();
            let far = host(address, &password);
            let (handle, events) = match client_now.take() {
                None => client(far),
                Some((handle, events)) => {
                    handle.send(Command::SwitchHost(Some(far)));
                    until(&events, |e| matches!(e, Event::HostChanged));
                    (handle, events)
                }
            };
            handle.send(Command::SetSettings(Box::new(Settings {
                cwd: std::env::var("INOCODE_LIVE_PROJECT").ok(),
                ..Settings::default()
            })));
            handle.send(Command::NewThread);
            until(&events, |e| matches!(e, Event::Status(_, Level::Ok)));
            println!("{address}: connected in {:?}", began.elapsed());
            until(&events, |e| matches!(e, Event::ThreadActive { .. }));
            handle.send(Command::Prompt("1+1は？ 数字だけで答えて".into()));
            let seen = until(&events, |e| matches!(e, Event::TurnDone { .. }));
            for e in &seen {
                if let Event::Delta(text) | Event::Error(text) = e {
                    println!("{address}: {text}");
                }
            }
            server.kill().unwrap();
            server.wait().unwrap();
            let lost = until(&events, |e| matches!(e, Event::Status(_, Level::Error)));
            println!("{address}: {:?}", lost.last());
            server = start();
            let back = until(&events, |e| matches!(e, Event::History(_)));
            let Some(Event::History(rows)) = back.last() else {
                unreachable!()
            };
            println!("{address}: again in the thread with {} rows", rows.len());
            assert!(rows.iter().any(|m| m.text.starts_with("1+1")));
            assert!(!back.iter().any(|e| matches!(e, Event::Unsent { .. })));
            client_now = Some((handle, events));
        }
        let (handle, events) = client_now.unwrap();
        let address = hosts.split(',').next().unwrap();
        handle.send(Command::SwitchHost(Some(host(address, "wrong"))));
        let seen = until(&events, |e| matches!(e, Event::HostRefused(_)));
        println!("{address}: {:?}", seen.last());
        drop(handle);
        server.kill().unwrap();
        server.wait().unwrap();
    }
}
