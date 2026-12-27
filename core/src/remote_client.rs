//! The client's side of remote access: the server of another machine over
//! WebSocket (docs/evidence/remote-client.md).

use std::io;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

use crate::settings::DEFAULT_REMOTE_PORT;

/// The server reads no larger message: 16 MiB of JSON and the envelope around it.
const MAX_MESSAGE: usize = 16 * 1024 * 1024 + 256;
const OPEN: Duration = Duration::from_secs(10);
/// A message that has not left in this time, and as long again for each MiB of it: the link is
/// dead.
const SEND: Duration = Duration::from_secs(20);
/// After this long without a message the server is sent a ping, and again; a link that stays
/// silent past `SILENT` is dead.
const PING: Duration = Duration::from_secs(10);
const SILENT: Duration = Duration::from_secs(25);

fn lost() -> io::Error {
    io::Error::new(
        io::ErrorKind::ConnectionAborted,
        "サーバーとの接続が切れました",
    )
}

/// A connection the other server let in.
pub struct Remote(Box<WebSocketStream<TcpStream>>);

impl Remote {
    /// Connects to the server at `host`, a name or an address with or without the port, and
    /// gives it `password`.
    pub async fn connect(host: &str, password: &str) -> io::Result<Self> {
        let (name, port) = split(host).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("a host is <host> or <host>:<port>, not \"{host}\""),
            )
        })?;
        let silent = || io::Error::other(format!("{host} から応答がありません"));
        let cannot = |error| io::Error::other(format!("{host} に接続できません: {error}"));
        let addresses = tokio::time::timeout(OPEN, tokio::net::lookup_host((name.as_str(), port)))
            .await
            .map_err(|_| silent())?
            .map_err(cannot)?;
        let mut opened = Err(silent());
        for address in addresses {
            opened = match tokio::time::timeout(OPEN, TcpStream::connect(address)).await {
                Ok(stream) => stream.map_err(cannot),
                Err(_) => Err(silent()),
            };
            if opened.is_ok() {
                break;
            }
        }
        let stream = opened?;
        stream.set_nodelay(true)?;
        let url = match name.contains(':') {
            true => format!("ws://[{name}]:{port}/"),
            false => format!("ws://{name}:{port}/"),
        };
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_MESSAGE))
            .max_frame_size(Some(MAX_MESSAGE));
        let opening = tokio_tungstenite::client_async_with_config(url, stream, Some(config));
        let (socket, _) = tokio::time::timeout(OPEN, opening)
            .await
            .map_err(|_| silent())?
            .map_err(|_| {
                io::Error::other(format!("{host} は inocode のリモート接続ではありません"))
            })?;
        let mut connection = Self(Box::new(socket));
        let auth = json!({"id": 0, "method": "auth", "params": {"password": password}});
        connection.send(0, &auth).await?;
        let (_, answer) = tokio::time::timeout(OPEN, connection.receive())
            .await
            .map_err(|_| silent())??;
        if answer["result"]["authenticated"] == true {
            return Ok(connection);
        }
        let said = answer["error"]["message"].as_str().unwrap_or_default();
        Err(io::Error::other(match answer["error"]["code"].as_str() {
            Some("unauthorized") => format!("{host}: パスワードが違います"),
            Some("too_many_attempts") => {
                let seconds: String = said.chars().filter(char::is_ascii_digit).collect();
                format!("{host}: パスワードの間違いが続いたため、{seconds} 秒間は接続できません")
            }
            _ => format!("{host}: {said}"),
        }))
    }

    pub async fn send(&mut self, stream: u64, message: &Value) -> io::Result<()> {
        let text = json!({"stream_id": stream, "message": message}).to_string();
        let limit = SEND * (1 + (text.len() >> 20) as u32);
        tokio::time::timeout(limit, self.0.send(Message::text(text)))
            .await
            .map_err(|_| lost())?
            .map_err(|_| lost())
    }

    /// The next message and the stream it is on.
    pub async fn receive(&mut self) -> io::Result<(u64, Value)> {
        let socket = &mut self.0;
        let mut heard = Instant::now();
        loop {
            match tokio::time::timeout(PING, socket.next()).await {
                Ok(Some(Ok(Message::Text(text)))) => {
                    let mut envelope: Value = serde_json::from_str(text.as_str())?;
                    let stream = envelope["stream_id"].as_u64().unwrap_or_default();
                    return Ok((stream, envelope["message"].take()));
                }
                Ok(Some(Ok(Message::Close(_)) | Err(_)) | None) => return Err(lost()),
                Ok(Some(Ok(_))) => heard = Instant::now(),
                Err(_) if heard.elapsed() > SILENT => return Err(lost()),
                Err(_) => {
                    let ping = socket.send(Message::Ping(Default::default()));
                    tokio::time::timeout(PING, ping)
                        .await
                        .map_err(|_| lost())?
                        .map_err(|_| lost())?;
                }
            }
        }
    }
}

/// `host` as a name and a port: `name`, `name:port`, `[v6]:port` or a bare v6 address.
fn split(host: &str) -> Option<(String, u16)> {
    let (name, port) = if let Some(rest) = host.strip_prefix('[') {
        let (name, rest) = rest.split_once(']')?;
        match rest {
            "" => (name, None),
            rest => (name, Some(rest.strip_prefix(':')?)),
        }
    } else if host.matches(':').count() == 1 {
        let (name, port) = host.split_once(':')?;
        (name, Some(port))
    } else {
        (host, None)
    };
    let port = match port {
        Some(port) => port.parse().ok().filter(|port| *port != 0)?,
        None => DEFAULT_REMOTE_PORT,
    };
    let odd = |c: char| c.is_whitespace() || "/@?#\\[]".contains(c);
    (!name.is_empty() && !name.contains(odd)).then(|| (name.to_string(), port))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_is_a_name_with_or_without_a_port() {
        assert_eq!(split("pc"), Some(("pc".into(), DEFAULT_REMOTE_PORT)));
        assert_eq!(split("100.64.0.1:9000"), Some(("100.64.0.1".into(), 9000)));
        assert_eq!(split("[fd7a::1]:9"), Some(("fd7a::1".into(), 9)));
        assert_eq!(
            split("fd7a::1"),
            Some(("fd7a::1".into(), DEFAULT_REMOTE_PORT))
        );
        for bad in ["", "pc:0", "pc:x", "ws://pc", "me@pc"] {
            assert_eq!(split(bad), None, "{bad}");
        }
    }
}
