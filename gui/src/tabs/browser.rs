//! 右の作業域のブラウザー。ブラウザーのプラグイン(frames の画面を持ち、`browser` の権限があるもの)の画面を
//! inocode-server の `plugins/view/open` で開き、プラグインが共有メモリに描いた絵をタブに貼る。
//! キー・マウス・日本語入力・大きさ・見え隠れは `plugins/view/send` で送る(docs/plugin-spec.md 5)。
//! URL 欄が空なら URL を渡さない。プラグインは AI が開いているページを見せる。URL でない語は、選んだ検索エンジンで
//! 検索する(既定は Google。選んだものは gui_prefs に残す)。
//! ページの右クリックのメニューはプラグインが項目を送り(`context.menu`)、この画面が描く。
//! 状態: 開いていない → 開いている途中(スピナー)→ 表示中(最初の絵が届いた)。失敗はサーバーかプラグインの理由。

use super::Host;
use crate::client::Frames;
use crate::{AppWindow, BrowserState, MenuItem, SidePanelState, Tabs};
use serde_json::{json, Value};
use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const IDLE: i32 = 0;
const OPENING: i32 = 1;
const SHOWN: i32 = 2;
const FAILED: i32 = 3;
/// ui/side_panel.slint の SidePanelState.titles での位置。
pub(crate) const SIDE_TAB: i32 = 6;
/// The search engines of the address bar: id, name, the search page before the words.
const ENGINES: [(&str, &str, &str); 4] = [
    ("google", "Google", "https://www.google.com/search?q="),
    ("yahoo-japan", "Yahoo! JAPAN", "https://search.yahoo.co.jp/search?p="),
    ("bing", "Bing", "https://www.bing.com/search?q="),
    ("duckduckgo", "DuckDuckGo", "https://duckduckgo.com/?q="),
];
/// The stream id of `plugins/view/open` on the tab's own connection.
const VIEW: u64 = 3;
const REPLY_WAIT: Duration = Duration::from_secs(10);
/// Larger buffers than this are refused: a frame is copied whole on every paint.
const MAX_SIDE: u64 = 16384;

enum Out {
    /// A message for the plugin (`plugins/view/send`).
    Send(Value),
    Close,
}

/// The open view's line to its thread; None when no view is open.
static LINK: Mutex<Option<Sender<Out>>> = Mutex::new(None);
/// Which open the screen follows: the thread of an older one changes nothing on the screen.
static GENERATION: AtomicU64 = AtomicU64::new(0);
/// The newest frame not yet put on the screen, and whether a paint is already queued.
static LATEST: Mutex<Option<SharedPixelBuffer<Rgba8Pixel>>> = Mutex::new(None);
static PAINT_QUEUED: AtomicBool = AtomicBool::new(false);

/// What the plugin was last told: physical width, height, scale, visible.
type Told = (u32, u32, f32, bool);

thread_local! {
    static TICKER: RefCell<Option<slint::Timer>> = const { RefCell::new(None) };
    static TOLD: RefCell<Option<Told>> = const { RefCell::new(None) };
    /// Text is being composed in the page.
    static COMPOSING: RefCell<bool> = const { RefCell::new(false) };
    /// Buttons held, and the last press (button, x, y, time, clicks) to count double clicks.
    static HELD: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    static LAST_DOWN: RefCell<Option<(String, f32, f32, Instant, u32)>> = const { RefCell::new(None) };
}

/// None for an empty field: the plugin then shows the page the AI has open. Words that are not an
/// address are searched for with `engine`.
fn url_of(text: &str, engine: &str) -> Option<String> {
    let t = text.trim();
    if t.is_empty() {
        None
    } else if t.contains("://") || t.starts_with("about:") || t.starts_with("data:") {
        Some(t.into())
    } else if looks_like_host(t) {
        Some(format!("https://{t}"))
    } else {
        let page = ENGINES
            .iter()
            .find(|(id, _, _)| *id == engine)
            .unwrap_or(&ENGINES[0])
            .2;
        Some(format!("{page}{}", form_value(t)))
    }
}

/// `example.com`, `localhost:8080/a`, `[::1]`: no spaces, and a dot, a port or a bracket before the path.
fn looks_like_host(text: &str) -> bool {
    if text.chars().any(char::is_whitespace) {
        return false;
    }
    let host = text.split(['/', '?', '#']).next().unwrap_or("");
    host.starts_with('[')
        || host == "localhost"
        || host.starts_with("localhost:")
        || (host.contains('.') && !host.starts_with('.') && !host.ends_with('.'))
}

/// `words` as a form value: UTF-8, spaces as `+`.
fn form_value(words: &str) -> String {
    let mut out = String::new();
    for byte in words.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn engine() -> String {
    crate::gui_prefs::load_search_engine()
        .filter(|id| ENGINES.iter().any(|(known, _, _)| known == id))
        .unwrap_or_else(|| ENGINES[0].0.to_string())
}

fn row(id: &str, label: &str, disabled: bool, checked: bool) -> MenuItem {
    MenuItem {
        id: id.into(),
        label: label.into(),
        disabled,
        checked,
        ..Default::default()
    }
}

/// The items of the menu beside the address bar.
fn menu_items() -> Vec<MenuItem> {
    let chosen = engine();
    let mut items = vec![row("", "アドレス欄で検索する検索エンジン", true, false)];
    for (id, name, _) in ENGINES {
        items.push(row(&format!("search:{id}"), name, false, id == chosen));
    }
    items.push(MenuItem {
        separator: true,
        ..Default::default()
    });
    items.push(row("clear", "Cookie とキャッシュを消す", false, false));
    items
}

/// Whether the browser can be seen: its tab of the right-hand area is shown beside the chat.
fn shown(app: &AppWindow) -> bool {
    app.get_panel_open()
        && app.global::<SidePanelState>().get_tab() == SIDE_TAB
        && app.global::<Tabs>().get_current() == 0
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Hand `message` to the open view. False when none is open.
fn send(message: Value) -> bool {
    match lock(&LINK).as_ref() {
        Some(tx) => tx.send(Out::Send(message)).is_ok(),
        None => false,
    }
}

fn physical(app: &AppWindow) -> (u32, u32, f32) {
    let st = app.global::<BrowserState>();
    let k = app.window().scale_factor();
    let side = |v: f32, fallback: u32| match (v * k).round() as u32 {
        0 => fallback,
        n => n,
    };
    (side(st.get_view_w(), 800), side(st.get_view_h(), 600), k)
}

/// Open the view in the tab; a view already open is closed first.
fn open(app: &AppWindow) {
    let st = app.global::<BrowserState>();
    close();
    let (w, h, k) = physical(app);
    let url = url_of(&st.get_url(), &engine());
    let (tx, rx) = mpsc::channel();
    *lock(&LINK) = Some(tx);
    let generation = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    let visible = shown(app);
    TOLD.with(|t| *t.borrow_mut() = Some((w, h, k, visible)));
    COMPOSING.with(|c| *c.borrow_mut() = false);
    st.set_error("".into());
    st.set_note("".into());
    st.set_page_menu_open(false);
    st.set_phase(OPENING);
    let weak = app.as_weak();
    std::thread::spawn(move || {
        let end = run(url, (w, h, k), &rx, generation, &weak);
        on_screen(&weak, generation, move |app| {
            *lock(&LINK) = None;
            let st = app.global::<BrowserState>();
            match end {
                Ok(()) => {
                    st.set_error("".into());
                    st.set_phase(IDLE);
                }
                Err(why) => {
                    st.set_error(why.into());
                    st.set_phase(FAILED);
                }
            }
        });
    });
}

fn close() {
    if let Some(tx) = lock(&LINK).take() {
        let _ = tx.send(Out::Close);
    }
}

/// Run `f` on the UI thread if the screen still follows `generation`.
fn on_screen(
    weak: &slint::Weak<AppWindow>,
    generation: u64,
    f: impl FnOnce(&AppWindow) + Send + 'static,
) {
    let weak = weak.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if GENERATION.load(Ordering::SeqCst) != generation {
            return;
        }
        if let Some(app) = weak.upgrade() {
            f(&app);
        }
    });
}

/// Only the newest frame is painted; frames that come while one is queued replace it.
fn paint(weak: &slint::Weak<AppWindow>, generation: u64, picture: SharedPixelBuffer<Rgba8Pixel>) {
    *lock(&LATEST) = Some(picture);
    if PAINT_QUEUED.swap(true, Ordering::SeqCst) {
        return;
    }
    let weak = weak.clone();
    let _ = slint::invoke_from_event_loop(move || {
        PAINT_QUEUED.store(false, Ordering::SeqCst);
        let Some(picture) = lock(&LATEST).take() else {
            return;
        };
        if GENERATION.load(Ordering::SeqCst) != generation {
            return;
        }
        if let Some(app) = weak.upgrade() {
            let st = app.global::<BrowserState>();
            st.set_frame(Image::from_rgba8_premultiplied(picture));
            if st.get_phase() == OPENING {
                st.set_phase(SHOWN);
            }
        }
    });
}

/// The answer to request `id`: its result, or its error's message.
fn reply(frames: &mut Frames, id: u64) -> Result<Value, String> {
    let deadline = Instant::now() + REPLY_WAIT;
    loop {
        for v in frames.poll()? {
            if v.get("id").and_then(Value::as_u64) != Some(id) {
                continue;
            }
            if let Some(e) = v.get("error") {
                return Err(e
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("サーバーがエラーを返しました")
                    .to_string());
            }
            return Ok(v.get("result").cloned().unwrap_or(Value::Null));
        }
        if Instant::now() > deadline {
            return Err("サーバーから応答がありません".into());
        }
    }
}

/// The first enabled plugin of `plugins/list` with a `frames` view that may run a browser:
/// (plugin id, view id).
fn browser_plugin(list: &Value) -> Option<(String, String)> {
    list.get("plugins")?.as_array()?.iter().find_map(|plugin| {
        if plugin.get("enabled") != Some(&Value::Bool(true))
            || plugin.pointer("/inocode/permissions/browser") != Some(&Value::Bool(true))
        {
            return None;
        }
        let view = plugin
            .pointer("/inocode/views")?
            .as_array()?
            .iter()
            .find(|view| view.get("kind").and_then(Value::as_str) == Some("frames"))?;
        Some((
            plugin.get("id")?.as_str()?.to_string(),
            view.get("id")?.as_str()?.to_string(),
        ))
    })
}

/// A buffer the plugin draws into (`buffer.add`).
struct Buffer {
    shm: Shm,
    width: u32,
    height: u32,
    stride: usize,
}

impl Buffer {
    fn add(m: &Value) -> Result<(i64, Buffer), String> {
        let number = |key: &str| m.get(key).and_then(Value::as_u64).unwrap_or(0);
        let (width, height, stride) = (number("width"), number("height"), number("stride"));
        if m.get("format").and_then(Value::as_str) != Some("rgba8_premultiplied")
            || !(1..=MAX_SIDE).contains(&width)
            || !(1..=MAX_SIDE).contains(&height)
            || stride < width * 4
            || stride > MAX_SIDE * 4
        {
            return Err("プラグインのバッファの形が読めません".into());
        }
        let id = m.get("buffer").and_then(Value::as_i64).unwrap_or(0);
        let name = m.get("shm").and_then(Value::as_str).unwrap_or("");
        let shm = Shm::open(name, (stride * height) as usize)?;
        Ok((
            id,
            Buffer {
                shm,
                width: width as u32,
                height: height as u32,
                stride: stride as usize,
            },
        ))
    }

    fn picture(&self) -> SharedPixelBuffer<Rgba8Pixel> {
        let mut out = SharedPixelBuffer::<Rgba8Pixel>::new(self.width, self.height);
        let row = self.width as usize * 4;
        let from = self.shm.bytes();
        for (y, line) in out.make_mut_bytes().chunks_exact_mut(row).enumerate() {
            line.copy_from_slice(&from[y * self.stride..y * self.stride + row]);
        }
        out
    }
}

/// A shared memory the plugin named, mapped for reading.
struct Shm {
    ptr: *const u8,
    len: usize,
    #[cfg(windows)]
    handle: windows_sys::Win32::Foundation::HANDLE,
}

impl Shm {
    #[cfg(windows)]
    fn open(name: &str, len: usize) -> Result<Shm, String> {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Memory::{MapViewOfFile, OpenFileMappingW, FILE_MAP_READ};
        let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        let handle = unsafe { OpenFileMappingW(FILE_MAP_READ, 0, wide.as_ptr()) };
        if handle.is_null() {
            return Err(format!("プラグインの共有メモリ {name} を開けません"));
        }
        let view = unsafe { MapViewOfFile(handle, FILE_MAP_READ, 0, 0, len) };
        if view.Value.is_null() {
            unsafe { CloseHandle(handle) };
            return Err(format!("プラグインの共有メモリ {name} を読めません"));
        }
        Ok(Shm {
            ptr: view.Value as *const u8,
            len,
            handle,
        })
    }

    #[cfg(unix)]
    fn open(name: &str, len: usize) -> Result<Shm, String> {
        let cname = std::ffi::CString::new(name).map_err(|e| e.to_string())?;
        let fd = unsafe { libc::shm_open(cname.as_ptr(), libc::O_RDONLY, 0) };
        if fd < 0 {
            return Err(format!("プラグインの共有メモリ {name} を開けません"));
        }
        let mut stat: libc::stat = unsafe { std::mem::zeroed() };
        let big_enough =
            unsafe { libc::fstat(fd, &mut stat) } == 0 && stat.st_size as u64 >= len as u64;
        let ptr = match big_enough {
            true => unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    len,
                    libc::PROT_READ,
                    libc::MAP_SHARED,
                    fd,
                    0,
                )
            },
            false => libc::MAP_FAILED,
        };
        unsafe { libc::close(fd) };
        if ptr == libc::MAP_FAILED {
            return Err(format!("プラグインの共有メモリ {name} を読めません"));
        }
        Ok(Shm {
            ptr: ptr as *const u8,
            len,
        })
    }

    fn bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}

impl Drop for Shm {
    fn drop(&mut self) {
        #[cfg(windows)]
        unsafe {
            use windows_sys::Win32::Foundation::CloseHandle;
            use windows_sys::Win32::System::Memory::{UnmapViewOfFile, MEMORY_MAPPED_VIEW_ADDRESS};
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: self.ptr as *mut _,
            });
            CloseHandle(self.handle);
        }
        #[cfg(unix)]
        unsafe {
            libc::munmap(self.ptr as *mut _, self.len);
        }
    }
}

/// The view's own connection to the server, from opening until it closes.
fn run(
    url: Option<String>,
    (width, height, scale): (u32, u32, f32),
    rx: &Receiver<Out>,
    generation: u64,
    weak: &slint::Weak<AppWindow>,
) -> Result<(), String> {
    let mut frames = Frames::connect(crate::client::port())
        .map_err(|e| format!("inocode-server につながりません: {e}"))?;
    let path = crate::client::home().join("server-token");
    let token = std::fs::read_to_string(&path)
        .map_err(|e| format!("{} を読み取れません: {e}", path.display()))?;
    frames.send(
        1,
        &json!({"id": 1, "method": "auth", "params": {"token": token.trim()}}),
    )?;
    reply(&mut frames, 1)?;
    frames.send(2, &json!({"id": 2, "method": "plugins/list", "params": {}}))?;
    let (plugin, view) = browser_plugin(&reply(&mut frames, 2)?)
        .ok_or("ブラウザーのプラグインが入っていないか、無効です")?;
    let args = match url {
        Some(url) => json!({ "url": url }),
        None => json!({}),
    };
    frames.send(
        VIEW,
        &json!({"id": VIEW, "method": "plugins/view/open", "params": {
            "plugin": plugin, "view": view, "width": width, "height": height,
            "scale": scale, "args": args,
        }}),
    )?;
    let mut instance: Option<i64> = None;
    let mut buffers: HashMap<i64, Buffer> = HashMap::new();
    let mut next = VIEW;
    loop {
        loop {
            match rx.try_recv() {
                Ok(Out::Send(message)) => {
                    if let Some(instance) = instance {
                        next += 1;
                        frames.send(
                            next,
                            &json!({"id": next, "method": "plugins/view/send",
                                    "params": {"instance": instance, "message": message}}),
                        )?;
                    }
                }
                Ok(Out::Close) | Err(TryRecvError::Disconnected) => {
                    next += 1;
                    let _ = frames.send(
                        next,
                        &json!({"id": next, "method": "cancel", "params": {"request_id": VIEW}}),
                    );
                    return Ok(());
                }
                Err(TryRecvError::Empty) => break,
            }
        }
        for v in frames.poll()? {
            if v.get("id").and_then(Value::as_u64) != Some(VIEW) {
                continue;
            }
            match v.get("event").and_then(Value::as_str) {
                Some("started") => {
                    instance = v.pointer("/result/instance").and_then(Value::as_i64);
                }
                Some("view") => {
                    let Some(m) = v.get("result") else { continue };
                    from_plugin(m, &mut buffers, &mut frames, &mut next, generation, weak)?;
                }
                Some("lagged") => {}
                _ => {
                    return Err(v
                        .pointer("/error/message")
                        .and_then(Value::as_str)
                        .unwrap_or("ブラウザーの画面が閉じました")
                        .to_string());
                }
            }
        }
    }
}

fn from_plugin(
    m: &Value,
    buffers: &mut HashMap<i64, Buffer>,
    frames: &mut Frames,
    next: &mut u64,
    generation: u64,
    weak: &slint::Weak<AppWindow>,
) -> Result<(), String> {
    let instance = m.get("instance").cloned().unwrap_or(Value::Null);
    match m.get("type").and_then(Value::as_str) {
        Some("buffer.add") => {
            let (id, buffer) = Buffer::add(m)?;
            buffers.insert(id, buffer);
        }
        Some("buffer.remove") => {
            if let Some(id) = m.get("buffer").and_then(Value::as_i64) {
                buffers.remove(&id);
            }
        }
        Some("frame.ready") => {
            let Some(id) = m.get("buffer").and_then(Value::as_i64) else {
                return Ok(());
            };
            let picture = buffers.get(&id).map(Buffer::picture);
            *next += 1;
            frames.send(
                *next,
                &json!({"id": *next, "method": "plugins/view/send", "params": {
                    "instance": instance,
                    "message": {"type": "frame.release", "buffer": id},
                }}),
            )?;
            if let Some(picture) = picture {
                paint(weak, generation, picture);
            }
        }
        Some("cursor") => {
            let shape = m.get("shape").and_then(Value::as_str).unwrap_or("default");
            let shape = slint::SharedString::from(shape);
            on_screen(weak, generation, move |app| {
                app.global::<BrowserState>().set_cursor(shape);
            });
        }
        Some("context.menu") => {
            let number = |key: &str| m.get(key).and_then(Value::as_f64).unwrap_or(0.0);
            let (x, y) = (number("x"), number("y"));
            let items: Vec<MenuItem> = m
                .get("items")
                .and_then(Value::as_array)
                .map(|items| items.iter().filter_map(page_menu_item).collect())
                .unwrap_or_default();
            on_screen(weak, generation, move |app| {
                let k = app.window().scale_factor() as f64;
                let st = app.global::<BrowserState>();
                st.set_page_menu_x((x / k) as f32);
                st.set_page_menu_y((y / k) as f32);
                st.set_page_menu_items(std::rc::Rc::new(slint::VecModel::from(items)).into());
                st.set_page_menu_open(true);
            });
        }
        Some("browsing-data.cleared") => {
            let cookies = m.get("cookies").and_then(Value::as_i64).unwrap_or(-1);
            let note = match cookies {
                n if n < 0 => "キャッシュは空にしました。Cookie は消せませんでした".to_string(),
                n => format!("Cookie を {n} 件消し、キャッシュを空にしました"),
            };
            on_screen(weak, generation, move |app| {
                app.global::<BrowserState>().set_note(note.into());
            });
        }
        Some("ime.state") => {
            let at = |i: usize| m.pointer(&format!("/rect/{i}")).and_then(Value::as_f64);
            if let (Some(x), Some(y), Some(h)) = (at(0), at(1), at(3)) {
                on_screen(weak, generation, move |app| {
                    let k = app.window().scale_factor() as f64;
                    let st = app.global::<BrowserState>();
                    st.set_ime_x((x / k) as f32);
                    st.set_ime_y((y / k) as f32);
                    st.set_ime_h(((h / k) as f32).max(1.0));
                });
            }
        }
        _ => {}
    }
    Ok(())
}

/// One item of the plugin's `context.menu` as a row of the menu.
fn page_menu_item(item: &Value) -> Option<MenuItem> {
    if item.get("separator") == Some(&Value::Bool(true)) {
        return Some(MenuItem {
            separator: true,
            ..Default::default()
        });
    }
    Some(MenuItem {
        id: item.get("command")?.as_i64()?.to_string().into(),
        label: item.get("label")?.as_str()?.into(),
        disabled: item.get("enabled") != Some(&Value::Bool(true)),
        ..Default::default()
    })
}

/// Slint's key text as the plugin's `key`, `code` and `text`. None for a key with no text (a key the
/// input method takes).
fn key_names(text: &str, plain: bool) -> Option<(String, String, String)> {
    let mut chars = text.chars();
    let c = chars.next()?;
    let one = chars.next().is_none();
    let named = |key: &str, code: &str| Some((key.to_string(), code.to_string(), String::new()));
    if one {
        match c {
            '\u{8}' => return named("Backspace", "Backspace"),
            '\t' => return named("Tab", "Tab"),
            '\n' | '\r' => {
                let text = if plain { "\r" } else { "" };
                return Some(("Enter".into(), "Enter".into(), text.into()));
            }
            '\u{1b}' => return named("Escape", "Escape"),
            '\u{7f}' => return named("Delete", "Delete"),
            '\u{10}' => return named("Shift", "ShiftLeft"),
            '\u{15}' => return named("Shift", "ShiftRight"),
            '\u{11}' => return named("Control", "ControlLeft"),
            '\u{16}' => return named("Control", "ControlRight"),
            '\u{12}' | '\u{13}' => return named("Alt", "AltLeft"),
            '\u{17}' => return named("Meta", "MetaLeft"),
            '\u{18}' => return named("Meta", "MetaRight"),
            '\u{F700}' => return named("ArrowUp", "ArrowUp"),
            '\u{F701}' => return named("ArrowDown", "ArrowDown"),
            '\u{F702}' => return named("ArrowLeft", "ArrowLeft"),
            '\u{F703}' => return named("ArrowRight", "ArrowRight"),
            '\u{F727}' => return named("Insert", "Insert"),
            '\u{F729}' => return named("Home", "Home"),
            '\u{F72B}' => return named("End", "End"),
            '\u{F72C}' => return named("PageUp", "PageUp"),
            '\u{F72D}' => return named("PageDown", "PageDown"),
            '\u{F704}'..='\u{F71B}' => {
                let f = format!("F{}", c as u32 - 0xF704 + 1);
                return Some((f.clone(), f, String::new()));
            }
            _ => {}
        }
    }
    if c.is_control() || ('\u{F700}'..='\u{F8FF}').contains(&c) {
        return None;
    }
    let code = match (one, c) {
        (true, 'a'..='z' | 'A'..='Z') => format!("Key{}", c.to_ascii_uppercase()),
        (true, '0'..='9') => format!("Digit{c}"),
        (true, ' ') => "Space".into(),
        _ => String::new(),
    };
    let typed = if plain {
        text.to_string()
    } else {
        String::new()
    };
    Some((text.to_string(), code, typed))
}

fn mods(text: &str) -> Vec<&str> {
    text.split_whitespace().collect()
}

fn on_key(down: bool, text: &str, held: &str, repeat: bool) -> bool {
    let modifiers = mods(held);
    let plain = !modifiers
        .iter()
        .any(|m| matches!(*m, "ctrl" | "alt" | "meta"));
    let Some((key, code, typed)) = key_names(text, plain) else {
        return false;
    };
    send(json!({
        "type": "key", "kind": if down { "down" } else { "up" },
        "key": key, "code": code, "text": if down { typed } else { String::new() },
        "modifiers": modifiers, "repeat": repeat,
    }))
}

fn on_pointer(app: &AppWindow, kind: &str, button: &str, x: f32, y: f32, held: &str) {
    let k = app.window().scale_factor();
    let clicks = match kind {
        "down" if !button.is_empty() => {
            HELD.with(|h| {
                let mut h = h.borrow_mut();
                h.retain(|b| b != button);
                h.push(button.to_string());
            });
            LAST_DOWN.with(|last| {
                let mut last = last.borrow_mut();
                let clicks = match last.as_ref() {
                    Some((b, lx, ly, at, n))
                        if b == button
                            && at.elapsed() < Duration::from_millis(500)
                            && (lx - x).abs() < 4.0
                            && (ly - y).abs() < 4.0 =>
                    {
                        n + 1
                    }
                    _ => 1,
                };
                *last = Some((button.to_string(), x, y, Instant::now(), clicks));
                clicks
            })
        }
        "up" => {
            HELD.with(|h| h.borrow_mut().retain(|b| b != button));
            LAST_DOWN.with(|last| last.borrow().as_ref().map_or(1, |l| l.4))
        }
        _ => 1,
    };
    let buttons = HELD.with(|h| h.borrow().clone());
    send(json!({
        "type": "pointer", "kind": kind,
        "x": (x * k).round(), "y": (y * k).round(),
        "button": button, "buttons": buttons, "modifiers": mods(held), "clicks": clicks,
    }));
}

fn on_wheel(app: &AppWindow, x: f32, y: f32, dx: f32, dy: f32, held: &str) {
    let k = app.window().scale_factor();
    // Slint's deltas grow as the content moves down; the plugin's as the page scrolls down.
    send(json!({
        "type": "wheel", "x": (x * k).round(), "y": (y * k).round(),
        "dx": -(dx * k).round(), "dy": -(dy * k).round(), "unit": "pixel",
        "modifiers": mods(held),
    }));
}

fn on_preedit(text: &str) {
    let was = COMPOSING.with(|c| std::mem::replace(&mut *c.borrow_mut(), !text.is_empty()));
    if text.is_empty() && !was {
        return;
    }
    let units = text.encode_utf16().count();
    send(json!({
        "type": "ime.preedit", "text": text, "cursor": [units, units],
        "segments": [{"range": [0, units], "style": "underline"}],
    }));
}

fn on_commit(text: &str) {
    COMPOSING.with(|c| *c.borrow_mut() = false);
    send(json!({"type": "ime.commit", "text": text}));
}

/// Tell the plugin when the area's size, the scale or the tab's visibility changes.
fn follow(app: &AppWindow) {
    if lock(&LINK).is_none() {
        return;
    }
    let (w, h, k) = physical(app);
    let visible = shown(app);
    let Some(told) = TOLD.with(|t| *t.borrow()) else {
        return;
    };
    if (told.0, told.1, told.2) != (w, h, k) {
        send(json!({"type": "view.resize", "width": w, "height": h, "scale": k}));
    }
    if told.3 != visible {
        send(json!({"type": "view.visible", "visible": visible}));
    }
    TOLD.with(|t| *t.borrow_mut() = Some((w, h, k, visible)));
}

pub fn install(app: &AppWindow, _host: &Host) {
    let st = app.global::<BrowserState>();
    let weak = app.as_weak();
    st.on_open(move || {
        if let Some(app) = weak.upgrade() {
            open(&app);
        }
    });
    st.on_close(close);
    st.on_key(|down, text, held, repeat| on_key(down, &text, &held, repeat));
    let weak = app.as_weak();
    st.on_pointer(move |kind, button, x, y, held| {
        if let Some(app) = weak.upgrade() {
            on_pointer(&app, &kind, &button, x, y, &held);
        }
    });
    let weak = app.as_weak();
    st.on_wheel(move |x, y, dx, dy, held| {
        if let Some(app) = weak.upgrade() {
            on_wheel(&app, x, y, dx, dy, &held);
        }
    });
    st.on_focused(|on| {
        send(json!({"type": "focus", "focused": on}));
    });
    st.on_preedit(|text| on_preedit(&text));
    st.on_commit(|text| on_commit(&text));
    st.on_page_menu_pick(|id| {
        match id.parse::<i64>() {
            Ok(command) => send(json!({"type": "context.select", "command": command})),
            Err(_) => send(json!({"type": "context.cancel"})),
        };
    });
    st.set_menu_items(std::rc::Rc::new(slint::VecModel::from(menu_items())).into());
    let weak = app.as_weak();
    st.on_menu_pick(move |id| {
        let Some(app) = weak.upgrade() else { return };
        let st = app.global::<BrowserState>();
        if let Some(engine) = id.strip_prefix("search:") {
            crate::gui_prefs::save_search_engine(engine);
            st.set_menu_items(std::rc::Rc::new(slint::VecModel::from(menu_items())).into());
        } else if id == "clear" {
            let note = match send(json!({"type": "browsing-data.clear"})) {
                true => "Cookie とキャッシュを消しています…",
                false => "ブラウザーを開いてから消してください",
            };
            st.set_note(note.into());
        }
    });
    let weak = app.as_weak();
    let timer = slint::Timer::default();
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(33),
        move || {
            if let Some(app) = weak.upgrade() {
                follow(&app);
            }
        },
    );
    TICKER.with(|t| *t.borrow_mut() = Some(timer));
}

/// The browser's tab of the right-hand area was opened: open the view if none is.
pub fn opened(app: &AppWindow, _host: &Host) {
    let phase = app.global::<BrowserState>().get_phase();
    if phase == IDLE {
        open(app);
    }
}

#[cfg(test)]
mod tests {
    use super::{browser_plugin, key_names, url_of};
    use serde_json::json;

    #[test]
    fn a_bare_host_gets_https_and_an_empty_field_names_no_page() {
        assert_eq!(
            url_of("example.com", "google").as_deref(),
            Some("https://example.com")
        );
        assert_eq!(
            url_of(" http://a/b ", "google").as_deref(),
            Some("http://a/b")
        );
        assert_eq!(url_of("", "google"), None);
        assert_eq!(
            url_of("about:blank", "google").as_deref(),
            Some("about:blank")
        );
        assert_eq!(
            url_of("localhost:8080/a", "google").as_deref(),
            Some("https://localhost:8080/a")
        );
    }

    #[test]
    fn words_that_are_not_an_address_are_searched_with_the_chosen_engine() {
        assert_eq!(
            url_of("rust cef", "google").as_deref(),
            Some("https://www.google.com/search?q=rust+cef")
        );
        assert_eq!(
            url_of("天気", "yahoo-japan").as_deref(),
            Some("https://search.yahoo.co.jp/search?p=%E5%A4%A9%E6%B0%97")
        );
        assert_eq!(
            url_of("a&b=c", "bing").as_deref(),
            Some("https://www.bing.com/search?q=a%26b%3Dc")
        );
        assert_eq!(
            url_of("example", "duckduckgo").as_deref(),
            Some("https://duckduckgo.com/?q=example")
        );
        assert_eq!(
            url_of("example.com is", "unknown").as_deref(),
            Some("https://www.google.com/search?q=example.com+is")
        );
    }

    #[test]
    fn the_browser_is_the_enabled_plugin_with_a_frames_view_and_the_browser_permission() {
        let list = json!({"plugins": [
            {"id": "off@x", "enabled": false, "inocode": {
                "permissions": {"browser": true}, "views": [{"id": "b", "kind": "frames"}]}},
            {"id": "panel@x", "enabled": true, "inocode": {
                "permissions": {"browser": false}, "views": [{"id": "p", "kind": "frames"}]}},
            {"id": "cef-browser@local", "enabled": true, "inocode": {
                "permissions": {"browser": true},
                "views": [{"id": "list", "kind": "web"}, {"id": "browser", "kind": "frames"}]}},
        ]});
        assert_eq!(
            browser_plugin(&list),
            Some(("cef-browser@local".into(), "browser".into()))
        );
        assert_eq!(browser_plugin(&json!({"plugins": []})), None);
    }

    #[test]
    fn keys_are_named_as_the_plugin_reads_them() {
        let k = |t: &str, plain| key_names(t, plain);
        assert_eq!(k("a", true), Some(("a".into(), "KeyA".into(), "a".into())));
        assert_eq!(k("a", false), Some(("a".into(), "KeyA".into(), "".into())));
        assert_eq!(
            k("\u{8}", true),
            Some(("Backspace".into(), "Backspace".into(), "".into()))
        );
        assert_eq!(
            k("\n", true),
            Some(("Enter".into(), "Enter".into(), "\r".into()))
        );
        assert_eq!(
            k("\u{F702}", true),
            Some(("ArrowLeft".into(), "ArrowLeft".into(), "".into()))
        );
        assert_eq!(
            k("\u{F70F}", true),
            Some(("F12".into(), "F12".into(), "".into()))
        );
        assert_eq!(k("", true), None);
    }
}
