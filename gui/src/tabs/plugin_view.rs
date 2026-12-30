//! 右の作業域の、プラグインの frames の画面(docs/plugin-spec.md 5)。`plugins/list` で、有効なプラグインのうち
//! `places` に `side` のある frames の画面を最初に持つものを使い、開いた 1 枚(instance)ごとにタブを描く。
//! タブの名前はプラグインの `view.title`、来るまでは説明書の `title`。「＋」は args なしで開き、× は閉じる
//! (`plugins/view/open` の流れを cancel する)。最後のタブを閉じると新しい 1 枚を開き、タブの無い状態を作らない。
//! 帯の「⋯」には、説明書の `menus` のうち place が `view/<画面の id>/title` の命令を出し、選ぶと
//! `plugins/command/run` で動かして、結果を帯の下の一行に出す。タブの中身はプラグインが描く。
//! キー・マウス・日本語入力は選んでいるタブにだけ送り、`view.visible: true` も選んでいるタブにだけ送る。
//! 1 枚ごとに、サーバーへの接続とスレッドを 1 つ持つ。
//! 状態: 開いていない → 開いている途中(スピナー)→ 表示中(最初の絵が届いた)。失敗はサーバーかプラグインの理由。

use super::Host;
use crate::client::Frames;
use crate::{AppWindow, MenuItem, PluginViewState, SidePanelState, Tabs, ViewTab};
use serde_json::{json, Value};
use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer, SharedString};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const IDLE: i32 = 0;
const OPENING: i32 = 1;
const SHOWN: i32 = 2;
const FAILED: i32 = 3;
/// ui/side_panel.slint の SidePanelState.titles での位置。
pub(crate) const SIDE_TAB: i32 = 6;
/// The stream id of `plugins/view/open` on a tab's own connection.
const VIEW: u64 = 3;
const REPLY_WAIT: Duration = Duration::from_secs(10);
/// Larger buffers than this are refused: a frame is copied whole on every paint.
const MAX_SIDE: u64 = 16384;
/// The longest tab name shown, in characters.
const TITLE_LIMIT: usize = 100;
/// How long the line under the strip stays.
const NOTE_TIME: Duration = Duration::from_secs(8);

enum Out {
    /// A message for the plugin (`plugins/view/send`).
    Send(Value),
    /// Run this command of the plugin (`plugins/command/run`).
    Run(String),
    Close,
}

/// The view the tabs show, as `plugins/list` declares it.
#[derive(Clone, Debug, PartialEq)]
struct Found {
    plugin: String,
    view: String,
    /// The view's `title` in the manifest; empty when it has none.
    title: String,
    /// The commands of its strip's menu: (command id, title).
    menu: Vec<(String, String)>,
}

/// What the plugin was last told: physical width, height, scale, visible.
type Told = (u32, u32, f32, bool);

/// One open instance of the view.
struct Tab {
    id: u64,
    link: Sender<Out>,
    /// The latest `view.title`.
    title: Option<String>,
    phase: i32,
    error: String,
    frame: Image,
    cursor: SharedString,
    ime: (f32, f32, f32),
    told: Told,
}

/// The newest frame of a tab not yet put on the screen, and whether a paint is already queued.
#[derive(Default)]
struct Pending {
    picture: Mutex<Option<SharedPixelBuffer<Rgba8Pixel>>>,
    queued: AtomicBool,
}

static NEXT_TAB: AtomicU64 = AtomicU64::new(1);

/// Button, x, y, time and clicks.
type Press = (String, f32, f32, Instant, u32);

thread_local! {
    static TABS: RefCell<Vec<Tab>> = const { RefCell::new(Vec::new()) };
    /// The id of the tab shown; 0 when there is none.
    static ACTIVE: Cell<u64> = const { Cell::new(0) };
    static FOUND: RefCell<Option<Found>> = const { RefCell::new(None) };
    static TICKER: RefCell<Option<slint::Timer>> = const { RefCell::new(None) };
    static NOTE_TIMER: RefCell<Option<slint::Timer>> = const { RefCell::new(None) };
    /// Text is being composed in the view.
    static COMPOSING: RefCell<bool> = const { RefCell::new(false) };
    /// Buttons held, and the last press to count double clicks.
    static HELD: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    static LAST_DOWN: RefCell<Option<Press>> = const { RefCell::new(None) };
}

/// The name of a tab: the plugin's `view.title`, else the view's title, else a placeholder.
fn tab_label(own: Option<&str>, view_title: &str) -> String {
    let placeholder = crate::i18n::tr("新しいタブ");
    let name = [own.unwrap_or(""), view_title]
        .into_iter()
        .map(str::trim)
        .find(|name| !name.is_empty())
        .unwrap_or(placeholder.as_str());
    match name.chars().count() > TITLE_LIMIT {
        true => name
            .chars()
            .take(TITLE_LIMIT - 1)
            .chain(Some('…'))
            .collect(),
        false => name.to_string(),
    }
}

/// The commands the plugin puts in the strip's menu of `view`: those whose `menus` place is
/// `view/<view>/title`, named by their `title`.
fn title_menu(inocode: &Value, view: &str) -> Vec<(String, String)> {
    let place = format!("view/{view}/title");
    let list = |key: &str| {
        inocode
            .get(key)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let commands = list("commands");
    list("menus")
        .iter()
        .filter(|menu| menu.get("place").and_then(Value::as_str) == Some(place.as_str()))
        .filter_map(|menu| menu.get("command")?.as_str())
        .map(|id| {
            let title = commands
                .iter()
                .find(|command| command.get("id").and_then(Value::as_str) == Some(id))
                .and_then(|command| command.get("title")?.as_str())
                .filter(|title| !title.trim().is_empty())
                .unwrap_or(id);
            (id.to_string(), title.to_string())
        })
        .collect()
}

/// The first enabled plugin of `plugins/list` with a `frames` view that may be put in the side area.
fn frames_view(list: &Value) -> Option<Found> {
    list.get("plugins")?.as_array()?.iter().find_map(|plugin| {
        if plugin.get("enabled") != Some(&Value::Bool(true)) {
            return None;
        }
        let inocode = plugin.get("inocode")?;
        let view = inocode.get("views")?.as_array()?.iter().find(|view| {
            view.get("kind").and_then(Value::as_str) == Some("frames")
                && view
                    .get("places")
                    .and_then(Value::as_array)
                    .is_some_and(|places| places.iter().any(|place| place == "side"))
        })?;
        let id = view.get("id")?.as_str()?;
        Some(Found {
            plugin: plugin.get("id")?.as_str()?.to_string(),
            view: id.to_string(),
            title: view
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            menu: title_menu(inocode, id),
        })
    })
}

/// Whether the view can be seen: its tab of the right-hand area is shown beside the chat.
fn shown(app: &AppWindow) -> bool {
    // The view draws into memory shared with this machine's server only.
    !crate::hosts::remote()
        && app.get_panel_open()
        && app.global::<SidePanelState>().get_tab() == SIDE_TAB
        && app.global::<Tabs>().get_current() == 0
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Hand `out` to the tab shown. False when there is none.
fn to_active(out: Out) -> bool {
    let active = ACTIVE.with(Cell::get);
    TABS.with(|tabs| {
        tabs.borrow()
            .iter()
            .find(|tab| tab.id == active)
            .is_some_and(|tab| tab.link.send(out).is_ok())
    })
}

fn send(message: Value) -> bool {
    to_active(Out::Send(message))
}

fn physical(app: &AppWindow) -> (u32, u32, f32) {
    let st = app.global::<PluginViewState>();
    let k = app.window().scale_factor();
    let side = |v: f32, fallback: u32| match (v * k).round() as u32 {
        0 => fallback,
        n => n,
    };
    (side(st.get_view_w(), 800), side(st.get_view_h(), 600), k)
}

/// Put the tabs' names on the strip.
fn show_tabs(app: &AppWindow) {
    let active = ACTIVE.with(Cell::get);
    let view_title = FOUND.with(|f| {
        f.borrow()
            .as_ref()
            .map(|f| f.title.clone())
            .unwrap_or_default()
    });
    let tabs: Vec<ViewTab> = TABS.with(|tabs| {
        tabs.borrow()
            .iter()
            .map(|tab| ViewTab {
                title: tab_label(tab.title.as_deref(), &view_title).into(),
                active: tab.id == active,
            })
            .collect()
    });
    app.global::<PluginViewState>()
        .set_tabs(std::rc::Rc::new(slint::VecModel::from(tabs)).into());
}

/// Put the shown tab's picture and state in the area.
fn show_active(app: &AppWindow) {
    let st = app.global::<PluginViewState>();
    let active = ACTIVE.with(Cell::get);
    TABS.with(|tabs| {
        let tabs = tabs.borrow();
        match tabs.iter().find(|tab| tab.id == active) {
            Some(tab) => {
                st.set_phase(tab.phase);
                st.set_error(tab.error.as_str().into());
                st.set_frame(tab.frame.clone());
                st.set_cursor(tab.cursor.clone());
                st.set_ime_x(tab.ime.0);
                st.set_ime_y(tab.ime.1);
                st.set_ime_h(tab.ime.2);
            }
            None => {
                st.set_phase(IDLE);
                st.set_error("".into());
                st.set_frame(Image::default());
            }
        }
    });
}

/// Forget the input that belongs to the tab shown so far.
fn reset_input(app: &AppWindow) {
    COMPOSING.with(|c| *c.borrow_mut() = false);
    HELD.with(|h| h.borrow_mut().clear());
    LAST_DOWN.with(|l| *l.borrow_mut() = None);
    let st = app.global::<PluginViewState>();
    if st.get_page_menu_open() {
        st.set_page_menu_open(false);
        send(json!({"type": "context.cancel"}));
    }
}

/// Open a new instance of the view in a new tab and show it.
fn open_tab(app: &AppWindow) {
    if crate::hosts::remote() {
        return;
    }
    reset_input(app);
    let (w, h, k) = physical(app);
    let (tx, rx) = mpsc::channel();
    let id = NEXT_TAB.fetch_add(1, Ordering::SeqCst);
    TABS.with(|tabs| {
        tabs.borrow_mut().push(Tab {
            id,
            link: tx,
            title: None,
            phase: OPENING,
            error: String::new(),
            frame: Image::default(),
            cursor: "default".into(),
            ime: (0.0, 0.0, 16.0),
            told: (w, h, k, shown(app)),
        })
    });
    ACTIVE.with(|a| a.set(id));
    show_tabs(app);
    show_active(app);
    let weak = app.as_weak();
    std::thread::spawn(move || {
        let end = run(id, (w, h, k), &rx, &weak);
        on_tab(&weak, id, move |_, tab| match end {
            Ok(()) => {
                tab.error.clear();
                tab.phase = IDLE;
            }
            Err(why) => {
                tab.error = why;
                tab.phase = FAILED;
                // The view may not open because the plugin's tools wait to be approved again.
                crate::plugin_waiting::refresh();
            }
        });
    });
}

/// Open the tabs that could not open again, as one new tab (their plugin was just approved
/// again).
pub fn reopen_failed(app: &AppWindow) {
    let failed = TABS.with(|tabs| {
        let mut tabs = tabs.borrow_mut();
        let before = tabs.len();
        tabs.retain(|tab| tab.phase != FAILED);
        before != tabs.len()
    });
    if failed {
        open_tab(app);
    }
}

/// Close the tab at `index`; the one beside it is shown. The last tab closed, a new one opens.
fn close_tab(app: &AppWindow, index: usize) {
    let active = ACTIVE.with(Cell::get);
    let closing = TABS.with(|tabs| tabs.borrow().get(index).map(|tab| tab.id));
    if closing == Some(active) {
        reset_input(app);
    }
    let next = TABS.with(|tabs| {
        let mut tabs = tabs.borrow_mut();
        if index >= tabs.len() {
            return None;
        }
        let tab = tabs.remove(index);
        let _ = tab.link.send(Out::Close);
        match tab.id == active {
            true => tabs
                .get(index.min(tabs.len().saturating_sub(1)))
                .map(|t| t.id),
            false => Some(active),
        }
    });
    match next {
        Some(id) => {
            ACTIVE.with(|a| a.set(id));
            show_tabs(app);
            show_active(app);
        }
        None if closing.is_some() => open_tab(app),
        None => {}
    }
}

fn select_tab(app: &AppWindow, index: usize) {
    let Some(id) = TABS.with(|tabs| tabs.borrow().get(index).map(|tab| tab.id)) else {
        return;
    };
    if id == ACTIVE.with(Cell::get) {
        return;
    }
    reset_input(app);
    ACTIVE.with(|a| a.set(id));
    show_tabs(app);
    show_active(app);
}

/// Show the tab after the one shown, the first after the last.
fn next_tab(app: &AppWindow) {
    let active = ACTIVE.with(Cell::get);
    let (at, count) = TABS.with(|tabs| {
        let tabs = tabs.borrow();
        (tabs.iter().position(|tab| tab.id == active), tabs.len())
    });
    if let Some(at) = at {
        select_tab(app, (at + 1) % count);
    }
}

fn close_active(app: &AppWindow) {
    let active = ACTIVE.with(Cell::get);
    if let Some(at) = TABS.with(|tabs| tabs.borrow().iter().position(|tab| tab.id == active)) {
        close_tab(app, at);
    }
}

/// Show `text` under the strip for a while.
fn set_note(app: &AppWindow, text: &str) {
    app.global::<PluginViewState>().set_note(text.into());
    let weak = app.as_weak();
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::SingleShot, NOTE_TIME, move || {
        if let Some(app) = weak.upgrade() {
            app.global::<PluginViewState>().set_note("".into());
        }
    });
    NOTE_TIMER.with(|t| *t.borrow_mut() = Some(timer));
}

/// Run `f` on the UI thread with tab `id`, if it is still open, then show what changed.
fn on_tab(
    weak: &slint::Weak<AppWindow>,
    id: u64,
    f: impl FnOnce(&AppWindow, &mut Tab) + Send + 'static,
) {
    let weak = weak.clone();
    let _ = slint::invoke_from_event_loop(move || {
        let Some(app) = weak.upgrade() else { return };
        let found = TABS.with(|tabs| {
            let mut tabs = tabs.borrow_mut();
            let tab = tabs.iter_mut().find(|tab| tab.id == id)?;
            f(&app, tab);
            Some(())
        });
        if found.is_some() {
            show_tabs(&app);
            if ACTIVE.with(Cell::get) == id {
                show_active(&app);
            }
        }
    });
}

/// Only the newest frame is painted; frames that come while one is queued replace it.
fn paint(
    weak: &slint::Weak<AppWindow>,
    id: u64,
    pending: &Arc<Pending>,
    picture: SharedPixelBuffer<Rgba8Pixel>,
) {
    *lock(&pending.picture) = Some(picture);
    if pending.queued.swap(true, Ordering::SeqCst) {
        return;
    }
    let weak = weak.clone();
    let pending = pending.clone();
    let _ = slint::invoke_from_event_loop(move || {
        pending.queued.store(false, Ordering::SeqCst);
        let Some(picture) = lock(&pending.picture).take() else {
            return;
        };
        let Some(app) = weak.upgrade() else { return };
        let frame = Image::from_rgba8_premultiplied(picture);
        let first = TABS.with(|tabs| {
            let mut tabs = tabs.borrow_mut();
            let tab = tabs.iter_mut().find(|tab| tab.id == id)?;
            tab.frame = frame.clone();
            let first = tab.phase == OPENING;
            if first {
                tab.phase = SHOWN;
            }
            Some(first)
        });
        if first.is_some() && ACTIVE.with(Cell::get) == id {
            let st = app.global::<PluginViewState>();
            st.set_frame(frame);
            if first == Some(true) {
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
            return answer(&v);
        }
        if Instant::now() > deadline {
            return Err(crate::i18n::tr("サーバーから応答がありません"));
        }
    }
}

fn answer(v: &Value) -> Result<Value, String> {
    if let Some(e) = v.get("error") {
        return Err(e
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| crate::i18n::tr("サーバーがエラーを返しました")));
    }
    Ok(v.get("result").cloned().unwrap_or(Value::Null))
}

/// A command's outcome as the line under the strip.
fn outcome(result: Result<Value, String>) -> String {
    match result {
        Ok(v) => match v.get("text").and_then(Value::as_str).map(str::trim) {
            Some(text) if !text.is_empty() => text.split_whitespace().collect::<Vec<_>>().join(" "),
            _ => crate::i18n::tr("実行しました"),
        },
        Err(why) => crate::i18n::trf("実行できませんでした: {}", &[&why]),
    }
}

/// The view's plugin was found: name the right-hand area's tab after the view, and fill the menu.
fn on_found(app: &AppWindow, found: Found) {
    let items: Vec<MenuItem> = found
        .menu
        .iter()
        .map(|(id, title)| MenuItem {
            id: id.as_str().into(),
            label: title.as_str().into(),
            ..Default::default()
        })
        .collect();
    app.global::<PluginViewState>()
        .set_menu_items(std::rc::Rc::new(slint::VecModel::from(items)).into());
    if !found.title.trim().is_empty() {
        app.global::<SidePanelState>()
            .set_view_title(found.title.as_str().into());
    }
    FOUND.with(|f| *f.borrow_mut() = Some(found));
    show_tabs(app);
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
            return Err(crate::i18n::tr(
                "プラグインのバッファの形式を読み取れません",
            ));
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
            return Err(crate::i18n::trf(
                "プラグインの共有メモリ {} を開けません",
                &[&name],
            ));
        }
        let view = unsafe { MapViewOfFile(handle, FILE_MAP_READ, 0, 0, len) };
        if view.Value.is_null() {
            unsafe { CloseHandle(handle) };
            return Err(crate::i18n::trf(
                "プラグインの共有メモリ {} を読めません",
                &[&name],
            ));
        }
        Ok(Shm {
            ptr: view.Value as *const u8,
            len,
            handle,
        })
    }

    // Android has no named shared memory, and no plugin runs on the phone.
    #[cfg(target_os = "android")]
    fn open(name: &str, _len: usize) -> Result<Shm, String> {
        Err(crate::i18n::trf(
            "プラグインの共有メモリ {} を開けません",
            &[&name],
        ))
    }

    #[cfg(all(unix, not(target_os = "android")))]
    fn open(name: &str, len: usize) -> Result<Shm, String> {
        let cname = std::ffi::CString::new(name).map_err(|e| e.to_string())?;
        let fd = unsafe { libc::shm_open(cname.as_ptr(), libc::O_RDONLY, 0) };
        if fd < 0 {
            return Err(crate::i18n::trf(
                "プラグインの共有メモリ {} を開けません",
                &[&name],
            ));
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
            return Err(crate::i18n::trf(
                "プラグインの共有メモリ {} を読めません",
                &[&name],
            ));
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

/// One tab's connection to the server, from opening until it closes.
struct Conn {
    frames: Frames,
    next: u64,
    tab: u64,
    weak: slint::Weak<AppWindow>,
    pending: Arc<Pending>,
    buffers: HashMap<i64, Buffer>,
}

impl Conn {
    fn request(&mut self, method: &str, params: Value) -> Result<u64, String> {
        self.next += 1;
        let id = self.next;
        self.frames
            .send(id, &json!({"id": id, "method": method, "params": params}))?;
        Ok(id)
    }

    fn send_to_view(&mut self, instance: i64, message: Value) -> Result<(), String> {
        self.request(
            "plugins/view/send",
            json!({"instance": instance, "message": message}),
        )
        .map(|_| ())
    }
}

fn run(
    tab: u64,
    (width, height, scale): (u32, u32, f32),
    rx: &Receiver<Out>,
    weak: &slint::Weak<AppWindow>,
) -> Result<(), String> {
    let mut frames = Frames::connect(crate::client::port())
        .map_err(|e| crate::i18n::trf("inocode-server につながりません: {}", &[&e]))?;
    let path = crate::client::home().join("server-token");
    let token = std::fs::read_to_string(&path)
        .map_err(|e| crate::i18n::trf("{} を読み取れません: {}", &[&path.display(), &e]))?;
    frames.send(
        1,
        &json!({"id": 1, "method": "auth", "params": {"token": token.trim()}}),
    )?;
    reply(&mut frames, 1)?;
    frames.send(2, &json!({"id": 2, "method": "plugins/list", "params": {}}))?;
    let found = frames_view(&reply(&mut frames, 2)?).ok_or(crate::i18n::tr(
        "右パネルに表示できるプラグインがインストールされていないか、無効になっています",
    ))?;
    {
        let found = found.clone();
        let weak = weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(app) = weak.upgrade() {
                on_found(&app, found);
            }
        });
    }
    frames.send(
        VIEW,
        &json!({"id": VIEW, "method": "plugins/view/open", "params": {
            "plugin": found.plugin, "view": found.view, "width": width, "height": height,
            "scale": scale, "args": {},
        }}),
    )?;
    let mut conn = Conn {
        frames,
        next: VIEW,
        tab,
        weak: weak.clone(),
        pending: Arc::new(Pending::default()),
        buffers: HashMap::new(),
    };
    let mut instance: Option<i64> = None;
    // Messages for the plugin before the server named the instance.
    let mut waiting: Vec<Value> = Vec::new();
    let mut running: HashSet<u64> = HashSet::new();
    loop {
        loop {
            match rx.try_recv() {
                Ok(Out::Send(message)) => match instance {
                    Some(instance) => conn.send_to_view(instance, message)?,
                    None => waiting.push(message),
                },
                Ok(Out::Run(command)) => {
                    let id = conn.request(
                        "plugins/command/run",
                        json!({"plugin": found.plugin, "command": command}),
                    )?;
                    running.insert(id);
                }
                Ok(Out::Close) | Err(TryRecvError::Disconnected) => {
                    let _ = conn.request("cancel", json!({"request_id": VIEW}));
                    return Ok(());
                }
                Err(TryRecvError::Empty) => break,
            }
        }
        for v in conn.frames.poll()? {
            let Some(id) = v.get("id").and_then(Value::as_u64) else {
                continue;
            };
            if running.remove(&id) {
                let line = outcome(answer(&v));
                let weak = conn.weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(app) = weak.upgrade() {
                        set_note(&app, &line);
                    }
                });
                continue;
            }
            if id != VIEW {
                continue;
            }
            match v.get("event").and_then(Value::as_str) {
                Some("started") => {
                    instance = v.pointer("/result/instance").and_then(Value::as_i64);
                    if let Some(instance) = instance {
                        for message in waiting.drain(..) {
                            conn.send_to_view(instance, message)?;
                        }
                    }
                }
                Some("view") => {
                    let Some(m) = v.get("result") else { continue };
                    from_plugin(m, &mut conn)?;
                }
                Some("lagged") => {}
                _ => {
                    return Err(v
                        .pointer("/error/message")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .unwrap_or_else(|| crate::i18n::tr("プラグインの画面が閉じました")));
                }
            }
        }
    }
}

fn from_plugin(m: &Value, conn: &mut Conn) -> Result<(), String> {
    let tab = conn.tab;
    match m.get("type").and_then(Value::as_str) {
        Some("buffer.add") => {
            let (id, buffer) = Buffer::add(m)?;
            conn.buffers.insert(id, buffer);
        }
        Some("buffer.remove") => {
            if let Some(id) = m.get("buffer").and_then(Value::as_i64) {
                conn.buffers.remove(&id);
            }
        }
        Some("frame.ready") => {
            let Some(id) = m.get("buffer").and_then(Value::as_i64) else {
                return Ok(());
            };
            let picture = conn.buffers.get(&id).map(Buffer::picture);
            let instance = m.get("instance").and_then(Value::as_i64).unwrap_or(0);
            conn.send_to_view(instance, json!({"type": "frame.release", "buffer": id}))?;
            if let Some(picture) = picture {
                paint(&conn.weak, tab, &conn.pending, picture);
            }
        }
        Some("cursor") => {
            let shape = m.get("shape").and_then(Value::as_str).unwrap_or("default");
            let shape = SharedString::from(shape);
            on_tab(&conn.weak, tab, move |_, tab| tab.cursor = shape);
        }
        Some("view.title") => {
            let title = m.get("title").and_then(Value::as_str).unwrap_or("").trim();
            let title = (!title.is_empty()).then(|| tab_label(Some(title), ""));
            on_tab(&conn.weak, tab, move |_, tab| tab.title = title);
        }
        Some("context.menu") => {
            let number = |key: &str| m.get(key).and_then(Value::as_f64).unwrap_or(0.0);
            let (x, y) = (number("x"), number("y"));
            let items: Vec<(SharedString, SharedString, bool, bool)> = m
                .get("items")
                .and_then(Value::as_array)
                .map(|items| items.iter().filter_map(context_item).collect())
                .unwrap_or_default();
            on_tab(&conn.weak, tab, move |app, tab| {
                if ACTIVE.with(Cell::get) != tab.id {
                    let _ = tab.link.send(Out::Send(json!({"type": "context.cancel"})));
                    return;
                }
                let items: Vec<MenuItem> = items
                    .into_iter()
                    .map(|(id, label, disabled, separator)| MenuItem {
                        id,
                        label,
                        disabled,
                        separator,
                        ..Default::default()
                    })
                    .collect();
                let k = app.window().scale_factor() as f64;
                let st = app.global::<PluginViewState>();
                st.set_page_menu_x((x / k) as f32);
                st.set_page_menu_y((y / k) as f32);
                st.set_page_menu_items(std::rc::Rc::new(slint::VecModel::from(items)).into());
                st.set_page_menu_open(true);
            });
        }
        Some("ime.state") => {
            let at = |i: usize| m.pointer(&format!("/rect/{i}")).and_then(Value::as_f64);
            if let (Some(x), Some(y), Some(h)) = (at(0), at(1), at(3)) {
                on_tab(&conn.weak, tab, move |app, tab| {
                    let k = app.window().scale_factor() as f64;
                    tab.ime = ((x / k) as f32, (y / k) as f32, ((h / k) as f32).max(1.0));
                });
            }
        }
        _ => {}
    }
    Ok(())
}

/// One item of the plugin's `context.menu`: id, label, disabled, separator.
fn context_item(item: &Value) -> Option<(SharedString, SharedString, bool, bool)> {
    if item.get("separator") == Some(&Value::Bool(true)) {
        return Some((SharedString::new(), SharedString::new(), false, true));
    }
    Some((
        item.get("command")?.as_i64()?.to_string().into(),
        item.get("label")?.as_str()?.into(),
        item.get("enabled") != Some(&Value::Bool(true)),
        false,
    ))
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

/// The tab keys, Ctrl+T, Ctrl+W and Ctrl+Tab, pressed while the view has the focus.
fn tab_key(app: &AppWindow, text: &str, modifiers: &[&str]) -> bool {
    if modifiers != ["ctrl"] {
        return false;
    }
    match text {
        "t" | "T" => open_tab(app),
        "w" | "W" => close_active(app),
        "\t" => next_tab(app),
        _ => return false,
    }
    true
}

fn on_key(app: &AppWindow, down: bool, text: &str, held: &str, repeat: bool) -> bool {
    let modifiers = mods(held);
    if down && tab_key(app, text, &modifiers) {
        return true;
    }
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

/// Tell each tab's plugin when the area's size or the scale changes, and whether it is the one
/// seen; open a tab when the area is shown with none.
fn follow(app: &AppWindow) {
    let seen = shown(app);
    if seen && TABS.with(|tabs| tabs.borrow().is_empty()) {
        open_tab(app);
        return;
    }
    let (w, h, k) = physical(app);
    let active = ACTIVE.with(Cell::get);
    TABS.with(|tabs| {
        for tab in tabs.borrow_mut().iter_mut() {
            let visible = seen && tab.id == active;
            let (tw, th, tk, tv) = tab.told;
            if (tw, th, tk) != (w, h, k) {
                let _ = tab.link.send(Out::Send(
                    json!({"type": "view.resize", "width": w, "height": h, "scale": k}),
                ));
            }
            if tv != visible {
                let _ = tab.link.send(Out::Send(
                    json!({"type": "view.visible", "visible": visible}),
                ));
            }
            tab.told = (w, h, k, visible);
        }
    });
}

pub fn install(app: &AppWindow, _host: &Host) {
    let st = app.global::<PluginViewState>();
    let weak = app.as_weak();
    st.on_new_tab(move || {
        if let Some(app) = weak.upgrade() {
            open_tab(&app);
        }
    });
    let weak = app.as_weak();
    st.on_select_tab(move |i| {
        if let Some(app) = weak.upgrade() {
            select_tab(&app, i.max(0) as usize);
        }
    });
    let weak = app.as_weak();
    st.on_close_tab(move |i| {
        if let Some(app) = weak.upgrade() {
            close_tab(&app, i.max(0) as usize);
        }
    });
    let weak = app.as_weak();
    st.on_key(move |down, text, held, repeat| match weak.upgrade() {
        Some(app) => on_key(&app, down, &text, &held, repeat),
        None => false,
    });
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
    let weak = app.as_weak();
    st.on_menu_pick(move |id| {
        let Some(app) = weak.upgrade() else { return };
        let title = FOUND.with(|f| {
            f.borrow()
                .as_ref()
                .and_then(|f| f.menu.iter().find(|(command, _)| *command == id.as_str()))
                .map(|(_, title)| title.clone())
        });
        let Some(title) = title else { return };
        match to_active(Out::Run(id.to_string())) {
            true => set_note(
                &app,
                &crate::i18n::trf("「{}」を実行しています…", &[&title]),
            ),
            false => set_note(&app, &crate::i18n::tr("画面を開いてから実行してください")),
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

/// The view's tab of the right-hand area was opened: open an instance if none is.
pub fn opened(app: &AppWindow, _host: &Host) {
    if TABS.with(|tabs| tabs.borrow().is_empty()) {
        open_tab(app);
    }
}

#[cfg(test)]
mod tests {
    use super::{frames_view, key_names, outcome, tab_label, title_menu, Found, TITLE_LIMIT};
    use serde_json::json;

    #[test]
    fn the_view_is_the_first_enabled_frames_view_that_may_be_in_the_side_area() {
        let list = json!({"plugins": [
            {"id": "off@x", "enabled": false, "inocode": {
                "views": [{"id": "b", "kind": "frames", "places": ["side"]}]}},
            {"id": "window@x", "enabled": true, "inocode": {
                "views": [{"id": "w", "kind": "frames", "places": ["window"]}]}},
            {"id": "cef-browser@local", "enabled": true, "inocode": {
                "views": [{"id": "list", "kind": "html", "places": ["side"]},
                          {"id": "browser", "kind": "frames", "title": "ブラウザー",
                           "places": ["side", "expanded", "window"]}],
                "commands": [{"id": "cef-browser.clearBrowsingData", "title": "Cookie とキャッシュを消す"}],
                "menus": [{"place": "view/browser/title", "command": "cef-browser.clearBrowsingData"}]}},
        ]});
        assert_eq!(
            frames_view(&list),
            Some(Found {
                plugin: "cef-browser@local".into(),
                view: "browser".into(),
                title: "ブラウザー".into(),
                menu: vec![(
                    "cef-browser.clearBrowsingData".into(),
                    "Cookie とキャッシュを消す".into()
                )],
            })
        );
        assert_eq!(frames_view(&json!({"plugins": []})), None);
    }

    #[test]
    fn the_strips_menu_holds_the_commands_placed_on_the_views_title() {
        let inocode = json!({
        "commands": [{"id": "p.clear", "title": "クリア"}, {"id": "p.other", "title": ""}],
        "menus": [
            {"place": "view/browser/title", "command": "p.clear"},
            {"place": "view/other/title", "command": "p.clear"},
            {"place": "commandPalette", "command": "p.other"},
            {"place": "view/browser/title", "command": "p.other"},
        ]});
        assert_eq!(
            title_menu(&inocode, "browser"),
            [
                ("p.clear".to_string(), "クリア".to_string()),
                ("p.other".to_string(), "p.other".to_string())
            ]
        );
        assert!(title_menu(&json!({}), "browser").is_empty());
    }

    #[test]
    fn a_tab_is_named_by_the_plugin_then_the_view_then_a_placeholder() {
        assert_eq!(
            tab_label(Some("天気 - Yahoo!検索"), "ブラウザー"),
            "天気 - Yahoo!検索"
        );
        assert_eq!(tab_label(Some("  "), "ブラウザー"), "ブラウザー");
        assert_eq!(tab_label(None, ""), "新しいタブ");
        let long = "あ".repeat(TITLE_LIMIT + 5);
        let shown = tab_label(Some(&long), "");
        assert_eq!(shown.chars().count(), TITLE_LIMIT);
        assert!(shown.ends_with('…'));
    }

    #[test]
    fn a_commands_outcome_is_one_line() {
        assert_eq!(
            outcome(Ok(json!({"text": "消しました\n3 件"}))),
            "消しました 3 件"
        );
        assert_eq!(outcome(Ok(json!({"view": "browser"}))), "実行しました");
        assert_eq!(
            outcome(Err("no tool".into())),
            "実行できませんでした: no tool"
        );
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
