//! The client's side of the protocol for `run`: over TCP to the server of this database, or over
//! WebSocket to the server of another machine (docs/evidence/remote-client.md).

use std::io::{self, IsTerminal};

use inocode::{FrameReader, FrameWriter};
use inocode_core::remote_client::Remote;
use serde_json::Value;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::TcpStream;

use super::invalid;

/// The password of the other machine's remote access. It has no flag: the arguments of a
/// command can be read by other programs, and shells keep them.
pub(super) const PASSWORD: &str = "INOCODE_REMOTE_PASSWORD";

pub(super) enum Connection {
    Local(FrameReader<OwnedReadHalf>, FrameWriter<OwnedWriteHalf>),
    Remote(Remote),
}

impl Connection {
    pub(super) fn local(stream: TcpStream) -> io::Result<Self> {
        stream.set_nodelay(true)?;
        let (read, write) = stream.into_split();
        Ok(Self::Local(FrameReader::new(read), FrameWriter::new(write)))
    }

    pub(super) async fn remote(host: &str, password: &str) -> io::Result<Self> {
        Remote::connect(host, password).await.map(Self::Remote)
    }

    pub(super) async fn send(&mut self, stream: u64, message: &Value) -> io::Result<()> {
        match self {
            Self::Local(_, writer) => writer
                .write_json(stream, message)
                .await
                .map_err(io::Error::other),
            Self::Remote(remote) => remote.send(stream, message).await,
        }
    }

    /// The next message and the stream it is on.
    pub(super) async fn receive(&mut self) -> io::Result<(u64, Value)> {
        match self {
            Self::Local(reader, _) => reader.read_json().await.map_err(io::Error::other),
            Self::Remote(remote) => remote.receive().await,
        }
    }
}

/// The password for `host`: from [`PASSWORD`], or asked for at the terminal without showing it.
pub(super) fn password(host: &str) -> io::Result<String> {
    if let Some(password) = std::env::var(PASSWORD).ok().filter(|p| !p.is_empty()) {
        return Ok(password);
    }
    if !io::stdin().is_terminal() {
        return Err(invalid(format!("set the password of {host} in {PASSWORD}")));
    }
    eprint!("{host} のパスワード: ");
    let password = inocode_core::hidden_input::read_line_hidden()?;
    eprintln!();
    match password.is_empty() {
        true => Err(invalid("no password")),
        false => Ok(password),
    }
}
