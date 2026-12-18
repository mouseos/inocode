//! The side channel of `frames` views (docs/plugin-spec.md, 5;
//! docs/evidence/panel-plugins.md): before a plugin's server that draws a
//! `frames` view starts, a TCP port of 127.0.0.1 is opened for it and
//! named, with a one-time token, in its environment. The plugin connects
//! and says `hello` with the token; then each message, both ways, is a
//! 4-byte little-endian length and that many bytes of UTF-8 JSON whose
//! `type` names it. Pixels never pass here: the plugin names its shared
//! memory in `buffer.add` and the screen opens it.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{broadcast, mpsc, watch};

/// How long a connection has to say `hello`, and a view to wait for its
/// plugin to have said it (docs/plugin-spec.md, the people's decision).
pub const HELLO_WAIT: Duration = Duration::from_secs(30);
/// The largest message read from a plugin.
const MESSAGE_LIMIT: usize = 16 * 1024 * 1024;
/// How many of a plugin's messages wait for a slow screen before the
/// oldest are dropped.
const EVENTS_KEPT: usize = 256;

/// What the screen may send to a view's plugin (docs/plugin-spec.md, 5.4);
/// `view.open` and `view.close` are sent by [`open`] and [`close`] alone.
const FROM_SCREEN: &[&str] = &[
    "view.resize",
    "view.visible",
    "theme",
    "focus",
    "key",
    "pointer",
    "wheel",
    "ime.preedit",
    "ime.commit",
    "frame.release",
    "a11y.action",
    "paused",
    "context.select",
    "context.cancel",
    "browsing-data.clear",
];
/// What a plugin may send about one of its views (5.5).
const FROM_PLUGIN: &[&str] = &[
    "buffer.add",
    "buffer.remove",
    "frame.ready",
    "cursor",
    "ime.state",
    "a11y.update",
    "status",
    "context.menu",
    "browsing-data.cleared",
];

/// Where a plugin's channel is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Waiting for the plugin's `hello`.
    Waiting,
    /// The plugin said `hello` with the token.
    Ready,
    /// The plugin's connection ended, or its process was started again.
    Closed,
}

struct Channel {
    token: String,
    to_plugin: Mutex<Option<mpsc::UnboundedSender<Value>>>,
    events: broadcast::Sender<Value>,
    state: watch::Sender<State>,
}

/// The channel of each plugin server, by `(plugin, server)`.
static CHANNELS: LazyLock<Mutex<HashMap<(String, String), Arc<Channel>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
/// The open views, by instance.
static INSTANCES: LazyLock<Mutex<HashMap<u64, Arc<Channel>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static NEXT_INSTANCE: AtomicU64 = AtomicU64::new(1);

/// Opens the channel of `server` of `plugin`, whose process is about to
/// start, ending the one its earlier process had; gives the variables of
/// its environment that name it.
pub(crate) fn listen(plugin: &str, server: &str) -> Result<Vec<(String, String)>, String> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0))
        .and_then(|listener| listener.set_nonblocking(true).map(|()| listener))
        .and_then(TcpListener::from_std)
        .map_err(|error| format!("cannot open the channel of the views: {error}"))?;
    let port = listener
        .local_addr()
        .map_err(|error| format!("cannot open the channel of the views: {error}"))?
        .port();
    let mut bytes = [0u8; 16];
    getrandom::getrandom(&mut bytes).expect("OS random numbers");
    let token: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    let channel = Arc::new(Channel {
        token: token.clone(),
        to_plugin: Mutex::new(None),
        events: broadcast::channel(EVENTS_KEPT).0,
        state: watch::channel(State::Waiting).0,
    });
    let old = CHANNELS
        .lock()
        .expect("channels lock")
        .insert((plugin.to_string(), server.to_string()), channel.clone());
    if let Some(old) = old {
        end(&old);
    }
    tokio::spawn(accept(listener, channel));
    Ok(vec![
        ("INOCODE_VIEW_ENDPOINT".into(), format!("127.0.0.1:{port}")),
        ("INOCODE_VIEW_TOKEN".into(), token),
    ])
}

/// Takes connections until one says `hello` with the token within
/// [`HELLO_WAIT`], then relays its messages until it ends.
async fn accept(listener: TcpListener, channel: Arc<Channel>) {
    let mut state = channel.state.subscribe();
    let stream = loop {
        let accepted = tokio::select! {
            accepted = listener.accept() => accepted,
            _ = state.wait_for(|state| *state == State::Closed) => return,
        };
        let Ok((mut stream, _)) = accepted else {
            continue;
        };
        let hello = tokio::time::timeout(HELLO_WAIT, read_message(&mut stream)).await;
        let said = matches!(&hello, Ok(Ok(hello))
            if hello["type"] == "hello"
                && hello["token"].as_str().is_some_and(|token| same(token, &channel.token)));
        if said {
            break stream;
        }
    };
    drop(listener);
    let (mut reader, mut writer) = stream.into_split();
    let (sender, mut outgoing) = mpsc::unbounded_channel::<Value>();
    let hello_ok = json!({ "type": "hello_ok", "api": 1, "inocode": env!("CARGO_PKG_VERSION") });
    if write_message(&mut writer, &hello_ok).await.is_err() {
        end(&channel);
        return;
    }
    *channel.to_plugin.lock().expect("channel lock") = Some(sender);
    channel.state.send_replace(State::Ready);
    tokio::spawn(async move {
        while let Some(message) = outgoing.recv().await {
            if write_message(&mut writer, &message).await.is_err() {
                break;
            }
        }
    });
    loop {
        tokio::select! {
            read = read_message(&mut reader) => match read {
                Ok(message) => {
                    if let Some(message) = from_plugin(&channel, message) {
                        let _ = channel.events.send(message);
                    }
                }
                Err(_) => break,
            },
            _ = state.wait_for(|state| *state == State::Closed) => break,
        }
    }
    end(&channel);
}

/// The plugin's message if it is one a plugin may send about a view it was
/// given; anything else is dropped.
fn from_plugin(channel: &Arc<Channel>, message: Value) -> Option<Value> {
    let kind = message.get("type").and_then(Value::as_str)?;
    if !FROM_PLUGIN.contains(&kind) {
        return None;
    }
    let instance = message.get("instance").and_then(Value::as_u64)?;
    let instances = INSTANCES.lock().expect("instances lock");
    instances
        .get(&instance)
        .is_some_and(|owner| Arc::ptr_eq(owner, channel))
        .then_some(message)
}

fn end(channel: &Arc<Channel>) {
    channel.to_plugin.lock().expect("channel lock").take();
    channel.state.send_replace(State::Closed);
    INSTANCES
        .lock()
        .expect("instances lock")
        .retain(|_, owner| !Arc::ptr_eq(owner, channel));
}

/// Compares two tokens in a time that does not depend on where they first
/// differ.
fn same(given: &str, expected: &str) -> bool {
    given.len() == expected.len()
        && given
            .bytes()
            .zip(expected.bytes())
            .fold(0u8, |differs, (a, b)| differs | (a ^ b))
            == 0
}

async fn read_message(stream: &mut (impl AsyncRead + Unpin)) -> Result<Value, String> {
    let mut length = [0u8; 4];
    stream
        .read_exact(&mut length)
        .await
        .map_err(|error| error.to_string())?;
    let length = u32::from_le_bytes(length) as usize;
    if length > MESSAGE_LIMIT {
        return Err(format!("a message of {length} bytes is over the limit"));
    }
    let mut bytes = vec![0u8; length];
    stream
        .read_exact(&mut bytes)
        .await
        .map_err(|error| error.to_string())?;
    let message: Value = serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
    match message.is_object() {
        true => Ok(message),
        false => Err("a message is not a JSON object".into()),
    }
}

async fn write_message(
    stream: &mut (impl AsyncWrite + Unpin),
    message: &Value,
) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(message).expect("JSON");
    let length = u32::try_from(bytes.len()).expect("a message under 4 GiB");
    stream.write_all(&length.to_le_bytes()).await?;
    stream.write_all(&bytes).await?;
    stream.flush().await
}

/// A view opened on a plugin.
pub struct Opened {
    pub instance: u64,
    /// The plugin's messages about its views; those of other instances
    /// are to be skipped.
    pub events: broadcast::Receiver<Value>,
    /// [`State::Closed`] when the plugin's connection ended.
    pub state: watch::Receiver<State>,
}

/// Opens `view` on the channel of `server` of `plugin`, waiting up to
/// [`HELLO_WAIT`] for it to have said `hello`. `width` and `height` are
/// physical pixels; `scale` is their ratio to logical pixels.
pub(crate) async fn open(
    plugin: &str,
    server: &str,
    view: &str,
    size: (u32, u32, f64),
    args: Value,
) -> Result<Opened, String> {
    let channel = CHANNELS
        .lock()
        .expect("channels lock")
        .get(&(plugin.to_string(), server.to_string()))
        .cloned()
        .ok_or_else(|| format!("server {server} of plugin {plugin} has not started"))?;
    let mut state = channel.state.subscribe();
    let ready =
        match tokio::time::timeout(HELLO_WAIT, state.wait_for(|state| *state != State::Waiting))
            .await
        {
            Ok(Ok(state)) => *state == State::Ready,
            Ok(Err(_)) => false,
            Err(_) => {
                return Err(format!(
                    "server {server} of plugin {plugin} did not say hello within {HELLO_WAIT:?}"
                ))
            }
        };
    if !ready {
        return Err(format!("server {server} of plugin {plugin} stopped"));
    }
    let instance = NEXT_INSTANCE.fetch_add(1, Ordering::SeqCst);
    let events = channel.events.subscribe();
    INSTANCES
        .lock()
        .expect("instances lock")
        .insert(instance, channel.clone());
    let (width, height, scale) = size;
    let message = json!({
        "type": "view.open",
        "instance": instance,
        "view": view,
        "width": width,
        "height": height,
        "scale": scale,
        "args": args,
    });
    if !deliver(&channel, message) {
        INSTANCES.lock().expect("instances lock").remove(&instance);
        return Err(format!("server {server} of plugin {plugin} stopped"));
    }
    Ok(Opened {
        instance,
        events,
        state,
    })
}

fn deliver(channel: &Channel, message: Value) -> bool {
    channel
        .to_plugin
        .lock()
        .expect("channel lock")
        .as_ref()
        .is_some_and(|sender| sender.send(message).is_ok())
}

/// Sends the screen's `message` (one of 5.4 but `view.open` and
/// `view.close`) to the plugin of view `instance`.
pub(crate) fn send(instance: u64, mut message: Value) -> Result<(), String> {
    let kind = message
        .get("type")
        .and_then(Value::as_str)
        .ok_or("the message has no \"type\"")?;
    if !FROM_SCREEN.contains(&kind) {
        return Err(format!("a screen does not send {kind:?} to a view"));
    }
    let channel = INSTANCES
        .lock()
        .expect("instances lock")
        .get(&instance)
        .cloned()
        .ok_or_else(|| format!("view {instance} is not open"))?;
    message["instance"] = json!(instance);
    match deliver(&channel, message) {
        true => Ok(()),
        false => Err(format!("the plugin of view {instance} stopped")),
    }
}

/// Closes view `instance`, telling its plugin.
pub(crate) fn close(instance: u64) {
    let channel = INSTANCES.lock().expect("instances lock").remove(&instance);
    if let Some(channel) = channel {
        deliver(
            &channel,
            json!({ "type": "view.close", "instance": instance }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpStream;

    async fn connect(env: &[(String, String)]) -> (TcpStream, String) {
        let value = |name: &str| {
            env.iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
                .expect(name)
        };
        let stream = TcpStream::connect(value("INOCODE_VIEW_ENDPOINT"))
            .await
            .expect("connect");
        (stream, value("INOCODE_VIEW_TOKEN"))
    }

    #[tokio::test]
    async fn a_view_relays_both_ways_once_the_plugin_says_hello() {
        let env = listen("views-test@local", "browser").expect("listen");
        let (mut wrong, _) = connect(&env).await;
        write_message(&mut wrong, &json!({"type": "hello", "token": "0"}))
            .await
            .expect("write");
        let mut buffer = [0u8; 1];
        assert_eq!(wrong.read(&mut buffer).await.expect("read"), 0);

        let (mut plugin, token) = connect(&env).await;
        assert_eq!(token.len(), 32);
        write_message(
            &mut plugin,
            &json!({"type": "hello", "token": token, "api": 1}),
        )
        .await
        .expect("write");
        assert_eq!(
            read_message(&mut plugin).await.expect("hello_ok")["type"],
            "hello_ok"
        );

        let mut opened = open(
            "views-test@local",
            "browser",
            "browser",
            (960, 600, 1.5),
            json!({"url": "about:blank"}),
        )
        .await
        .expect("open");
        let message = read_message(&mut plugin).await.expect("view.open");
        assert_eq!(message["type"], "view.open");
        assert_eq!(message["instance"], opened.instance);
        assert_eq!(
            (message["width"].as_u64(), message["scale"].as_f64()),
            (Some(960), Some(1.5))
        );

        let ready =
            json!({"type": "frame.ready", "instance": opened.instance, "buffer": 0, "damage": []});
        write_message(
            &mut plugin,
            &json!({"type": "frame.ready", "instance": 999_999, "buffer": 0}),
        )
        .await
        .expect("write");
        write_message(
            &mut plugin,
            &json!({"type": "view.open", "instance": opened.instance}),
        )
        .await
        .expect("write");
        write_message(&mut plugin, &ready).await.expect("write");
        assert_eq!(opened.events.recv().await.expect("event"), ready);

        send(
            opened.instance,
            json!({"type": "frame.release", "buffer": 0}),
        )
        .expect("send");
        assert!(send(opened.instance, json!({"type": "view.open"})).is_err());
        let message = read_message(&mut plugin).await.expect("frame.release");
        assert_eq!(message["type"], "frame.release");
        assert_eq!(message["instance"], opened.instance);

        close(opened.instance);
        assert_eq!(
            read_message(&mut plugin).await.expect("view.close")["type"],
            "view.close"
        );
        assert!(send(opened.instance, json!({"type": "focus", "focused": true})).is_err());

        drop(plugin);
        opened
            .state
            .wait_for(|state| *state == State::Closed)
            .await
            .expect("closed");
    }
}
