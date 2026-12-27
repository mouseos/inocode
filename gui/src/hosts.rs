//! The machines whose inocode-server the window can work with (docs/evidence/remote-client.md):
//! this one (on a phone too, where the app's service runs it), and the ones saved in `hosts.json` of the GUI's own folder. The passwords are in that
//! file only: they are never written to a log, shown again or put into an address.

use crate::client::{Command, Event};
use crate::*;
use serde_json::{json, Value};
use std::cell::Cell;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, OnceLock};

pub(crate) const DEFAULT_PORT: u16 = 8788;
/// The id of the phone the window runs on.
const THIS_PHONE: &str = "phone";
/// The server refuses a longer password without comparing it.
const PASSWORD_MAX: usize = 1024;

/// Another machine. It has no Debug: the password must not get into a message.
#[derive(Clone, Default, PartialEq)]
pub struct Host {
    pub(crate) id: String,
    pub(crate) name: String,
    /// A host name or an address, with or without the port.
    pub(crate) address: String,
    pub(crate) password: String,
}

impl Host {
    /// The phone the window runs on: its server is reached like that of a PC on the PC itself.
    pub(crate) fn this_phone(&self) -> bool {
        crate::platform::PHONE && self.id == THIS_PHONE
    }
}

#[derive(Clone, Default)]
struct Book {
    hosts: Vec<Host>,
    /// The id of the machine the window works with; empty for this PC.
    current: String,
}

impl Book {
    fn current(&self) -> Option<&Host> {
        self.hosts.iter().find(|h| h.id == self.current)
    }
}

thread_local! {
    static HANDLE: RefCell<Option<Rc<client::Handle>>> = const { RefCell::new(None) };
    /// The machine being changed in the dialog; empty while adding one.
    static EDITING: RefCell<String> = const { RefCell::new(String::new()) };
    static FOUND: RefCell<Vec<(String, String)>> = const { RefCell::new(Vec::new()) };
    /// The folder of the picker whose list was asked for, and its folders.
    static FOLDER: RefCell<(String, Vec<String>)> = const { RefCell::new((String::new(), Vec::new())) };
    /// Switches the client has not carried out yet: what it says until then is of the machine before.
    static SWITCHING: Cell<u32> = const { Cell::new(0) };
}

fn path() -> PathBuf {
    crate::platform::data_dir().join("hosts.json")
}

fn book() -> MutexGuard<'static, Book> {
    static BOOK: OnceLock<Mutex<Book>> = OnceLock::new();
    BOOK.get_or_init(|| {
        Mutex::new(if cfg!(test) {
            Book::default()
        } else {
            std::fs::read_to_string(path())
                .ok()
                .and_then(|text| serde_json::from_str(&text).ok())
                .map_or_else(|| parse(&Value::Null), |v| parse(&v))
        })
    })
    .lock()
    .unwrap_or_else(|e| e.into_inner())
}

fn parse(v: &Value) -> Book {
    let hosts: Vec<Host> = v["hosts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|h| {
            let text = |k: &str| h[k].as_str().unwrap_or("").to_string();
            let host = Host {
                id: text("id"),
                name: text("name"),
                address: text("address"),
                password: text("password"),
            };
            (!host.id.is_empty() && split_address(&host.address).is_some()).then_some(host)
        })
        .collect();
    let mut current = v["current"].as_str().unwrap_or("").to_string();
    if !hosts.iter().any(|h| h.id == current) && current != own_id() {
        current = first(&hosts);
    }
    Book { hosts, current }
}

/// The id the machine the window runs on has in the list.
fn own_id() -> &'static str {
    match crate::platform::PHONE {
        true => THIS_PHONE,
        false => "",
    }
}

/// The machine to work with when none is chosen.
fn first(hosts: &[Host]) -> String {
    match hosts.first() {
        Some(host) if crate::platform::PHONE => host.id.clone(),
        _ => own_id().to_string(),
    }
}

fn own_name() -> String {
    match crate::platform::PHONE {
        true => crate::i18n::tr("このスマホ"),
        false => crate::i18n::tr("この PC"),
    }
}

fn to_json(book: &Book) -> Value {
    let hosts: Vec<Value> = book
        .hosts
        .iter()
        .map(
            |h| json!({ "id": h.id, "name": h.name, "address": h.address, "password": h.password }),
        )
        .collect();
    json!({ "hosts": hosts, "current": book.current })
}

/// Writes the list beside the old one and puts it in its place; only the person may read it.
fn write(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let new = path.with_extension("json.new");
    let _ = std::fs::remove_file(&new);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&new)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&new, path)
}

/// Changes the list: only once the change is saved is it the one the window works with.
fn change(
    book: &mut Book,
    path: &std::path::Path,
    how: impl FnOnce(&mut Book),
) -> Result<(), String> {
    let mut new = book.clone();
    how(&mut new);
    write(path, &to_json(&new).to_string())
        .map_err(|e| crate::i18n::trf("保存できませんでした: {}", &[&e]))?;
    *book = new;
    Ok(())
}

/// Whether the server's folders and files are out of the window's reach: those of another machine,
/// and on a phone all of them, where there are no file dialogs and no programs to open a file with.
pub(crate) fn remote() -> bool {
    crate::platform::PHONE || book().current().is_some()
}

/// The id of the machine the window works with; none for this PC.
pub(crate) fn current_id() -> Option<String> {
    current().map(|h| h.id)
}

/// The machine the window works with; none for this PC.
pub(crate) fn current() -> Option<Host> {
    let book = book();
    if crate::platform::PHONE && book.current == THIS_PHONE {
        return Some(Host {
            id: THIS_PHONE.to_string(),
            name: own_name(),
            ..Host::default()
        });
    }
    book.current().cloned()
}

/// Whether the window works with the server of the phone it runs on.
pub(crate) fn on_this_phone() -> bool {
    current().is_some_and(|h| h.this_phone())
}

/// `address` as host and port: `name`, `name:port`, `1.2.3.4:port`, `[v6]:port` or a bare v6 address.
pub(crate) fn split_address(address: &str) -> Option<(String, u16)> {
    let address = address.trim();
    let (host, port) = if let Some(rest) = address.strip_prefix('[') {
        let (host, rest) = rest.split_once(']')?;
        match rest {
            "" => (host, None),
            rest => (host, Some(rest.strip_prefix(':')?)),
        }
    } else if address.matches(':').count() == 1 {
        let (host, port) = address.split_once(':')?;
        (host, Some(port))
    } else {
        (address, None)
    };
    let port = match port {
        Some(port) => port.parse().ok().filter(|p| *p != 0)?,
        None => DEFAULT_PORT,
    };
    let odd = |c: char| c.is_whitespace() || c.is_control() || "/@?#\\[]".contains(c);
    (!host.is_empty() && !host.contains(odd)).then(|| (host.to_string(), port))
}

/// What `tailscale status --json` says; none when Tailscale is not here or not running.
/// It starts a program: not for the UI thread.
#[cfg(not(target_os = "android"))]
pub(crate) fn tailscale() -> Option<Value> {
    let installed = [
        "tailscale",
        r"C:\Program Files\Tailscale\tailscale.exe",
        "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
    ];
    let output = installed.iter().find_map(|program| {
        let mut command = std::process::Command::new(program);
        command
            .args(["status", "--json"])
            .stdin(std::process::Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        command.output().ok()
    })?;
    let status: Value = serde_json::from_slice(&output.stdout).ok()?;
    (status["BackendState"].as_str() == Some("Running")).then_some(status)
}

#[cfg(target_os = "android")]
pub(crate) fn tailscale() -> Option<Value> {
    None
}

/// The IPv4 address of a machine of the status, else its first one.
fn address_of(machine: &Value) -> Option<String> {
    let all = || {
        machine["TailscaleIPs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
    };
    all()
        .find(|a| !a.contains(':'))
        .or_else(|| all().next())
        .map(str::to_string)
}

/// The machines of the tailnet that are online and can run the server: name and address.
fn peers(status: &Value) -> Vec<(String, String)> {
    let mut list: Vec<(String, String)> = status["Peer"]
        .as_object()
        .into_iter()
        .flat_map(|peers| peers.values())
        .filter(|p| p["Online"].as_bool() == Some(true))
        .filter(|p| !matches!(p["OS"].as_str(), Some("iOS" | "android" | "tvOS")))
        .filter_map(|p| Some((machine_name(p), address_of(p)?)))
        .collect();
    list.sort();
    list
}

fn machine_name(machine: &Value) -> String {
    let name = machine["DNSName"]
        .as_str()
        .unwrap_or("")
        .split('.')
        .next()
        .unwrap_or("");
    if name.is_empty() {
        machine["HostName"].as_str().unwrap_or("").to_string()
    } else {
        name.to_string()
    }
}

/// This machine's name in its tailnet and its address there.
pub(crate) fn own_address(status: &Value) -> Option<(String, String)> {
    let own = &status["Self"];
    let name = own["DNSName"].as_str().unwrap_or("").trim_end_matches('.');
    Some((name.to_string(), address_of(own)?))
}

fn show(app: &AppWindow) {
    let name = current().map(|h| h.name).unwrap_or_default();
    app.global::<HostState>().set_this_phone(on_this_phone());
    let book = book();
    let mut rows = vec![HostRow {
        id: own_id().into(),
        name: own_name().into(),
        address: "".into(),
        current: book.current == own_id(),
    }];
    rows.extend(book.hosts.iter().map(|h| HostRow {
        id: h.id.as_str().into(),
        name: h.name.as_str().into(),
        address: h.address.as_str().into(),
        current: h.id == book.current,
    }));
    let remote = crate::platform::PHONE || book.current().is_some();
    drop(book);
    let s = app.global::<HostState>();
    s.set_name(name.into());
    s.set_remote(remote);
    s.set_hosts(ModelRc::from(Rc::new(VecModel::from(rows))));
}

fn menu() -> Vec<MenuItem> {
    use crate::sidebar::{separator, simple_item};
    let book = book();
    let mut own = simple_item(&format!("host:use:{}", own_id()), &own_name(), "");
    own.checked = book.current == own_id();
    let mut items = vec![own];
    for h in &book.hosts {
        let mut item = simple_item(&format!("host:use:{}", h.id), &h.name, "");
        item.checked = h.id == book.current;
        items.push(item);
    }
    items.push(separator());
    items.push(simple_item(
        "host:add",
        &crate::i18n::tr("接続先を追加"),
        "\u{e145}",
    ));
    if !book.hosts.is_empty() {
        items.push(simple_item(
            "host:edit",
            &crate::i18n::tr("接続先を編集"),
            "\u{e745}",
        ));
    }
    items.push(simple_item(
        "host:again",
        &crate::i18n::tr("再接続"),
        "\u{e627}",
    ));
    items
}

/// A row of the menu of machines was picked. True when the action was ours.
pub(crate) fn menu_pick(app: &AppWindow, action: &str) -> bool {
    let Some(action) = action.strip_prefix("host:") else {
        return false;
    };
    match action.split_once(':') {
        Some(("use", id)) => switch(app, id),
        Some(("edit", id)) => edit(app, id, ""),
        _ => match action {
            "add" => add(app),
            "edit" => {
                let hosts: Vec<(String, String)> = book()
                    .hosts
                    .iter()
                    .map(|h| (h.id.clone(), h.name.clone()))
                    .collect();
                match hosts.as_slice() {
                    [(id, _)] => edit(app, id, ""),
                    hosts => {
                        let items = hosts
                            .iter()
                            .map(|(id, name)| {
                                crate::sidebar::simple_item(
                                    &format!("host:edit:{id}"),
                                    name,
                                    "\u{e745}",
                                )
                            })
                            .collect();
                        let s = app.global::<SidebarState>();
                        let (x, y) = (s.get_menu_x(), s.get_menu_y());
                        crate::sidebar::open_menu(app, items, x, y);
                    }
                }
            }
            "again" => send(Command::Reconnect),
            _ => {}
        },
    }
    true
}

fn send(cmd: Command) {
    if let Some(h) = HANDLE.with(|c| c.borrow().clone()) {
        h.send(cmd);
    }
}

/// Works with the machine `id` from now on.
fn switch(app: &AppWindow, id: &str) {
    if book().current == id {
        return send(Command::Reconnect);
    }
    let saved = change(&mut book(), &path(), |b| b.current = id.to_string());
    match saved {
        Ok(()) => changed(app),
        Err(e) => crate::prompts::show_banner(app, &e, 2),
    }
}

/// The service that runs the server shows a notification, from which it is stopped; the phone asks
/// the person whether it may.
fn ask_notices() {
    use crate::platform::{has, Given};
    if on_this_phone() && !has(Given::Notices) {
        let _ = crate::platform::ask_notices();
    }
}

/// The machine, or how to reach it, is another now.
fn changed(app: &AppWindow) {
    ask_notices();
    show(app);
    app.global::<HostState>().set_folder_open(false);
    FOLDER.with(|f| f.borrow_mut().0.clear());
    crate::events::machine_changed(app);
    SWITCHING.with(|s| s.set(s.get() + 1));
    send(Command::SwitchHost(current()));
    let settings = STATE.with(|s| s.borrow().settings.clone());
    send(Command::SetSettings(Box::new(settings)));
}

/// Whether an event is of the machine the window worked with before. A message that comes back is
/// the person's: it goes to the composer whichever machine is chosen now.
pub(crate) fn stale(event: &Event) -> bool {
    SWITCHING.with(|s| {
        if s.get() == 0 {
            return false;
        }
        if matches!(event, Event::HostChanged) {
            s.set(s.get() - 1);
        }
        !matches!(event, Event::Unsent { .. })
    })
}

fn add(app: &AppWindow) {
    open_dialog(app, "", &Host::default(), "");
    let weak = app.as_weak();
    std::thread::spawn(move || {
        let Some(found) = tailscale().map(|status| peers(&status)) else {
            return;
        };
        let _ = slint::invoke_from_event_loop(move || {
            let Some(app) = weak.upgrade() else { return };
            let s = app.global::<HostState>();
            if s.get_dialog_open() && !s.get_editing() {
                show_found(&app, found);
            }
        });
    });
}

fn show_found(app: &AppWindow, found: Vec<(String, String)>) {
    let rows: Vec<HostRow> = found
        .iter()
        .map(|(name, address)| HostRow {
            id: "".into(),
            name: name.as_str().into(),
            address: address.as_str().into(),
            current: false,
        })
        .collect();
    FOUND.with(|f| *f.borrow_mut() = found);
    app.global::<HostState>()
        .set_found(ModelRc::from(Rc::new(VecModel::from(rows))));
}

fn edit(app: &AppWindow, id: &str, error: &str) {
    let Some(host) = book().hosts.iter().find(|h| h.id == id).cloned() else {
        return;
    };
    open_dialog(app, id, &host, error);
}

fn open_dialog(app: &AppWindow, id: &str, host: &Host, error: &str) {
    EDITING.with(|e| *e.borrow_mut() = id.to_string());
    show_found(app, Vec::new());
    let s = app.global::<HostState>();
    s.set_editing(!id.is_empty());
    s.set_field_name(host.name.as_str().into());
    s.set_field_address(host.address.as_str().into());
    s.set_field_password("".into());
    s.set_error(error.into());
    s.set_dialog_open(true);
}

/// The server refused the password: the dialog asks for the right one.
pub(crate) fn refused(app: &AppWindow, message: &str) {
    if let (Some(id), false) = (current_id(), app.global::<HostState>().get_dialog_open()) {
        edit(app, &id, message);
    }
}

fn close_dialog(app: &AppWindow) {
    let s = app.global::<HostState>();
    s.set_dialog_open(false);
    s.set_field_password("".into());
}

/// A Japanese keyboard writes digits, points and colons in full width.
fn half_width(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '\u{ff01}'..='\u{ff5e}' => char::from_u32(c as u32 - 0xfee0).unwrap_or(c),
            '。' => '.',
            'ー' => '-',
            _ => c,
        })
        .collect()
}

/// The fields of the dialog as a machine: `old` is the one being changed.
fn from_fields(
    old: Option<&Host>,
    name: &str,
    address: &str,
    password: &str,
) -> Result<Host, String> {
    let address = half_width(address.trim());
    let address = address.as_str();
    let Some((host, _)) = split_address(address) else {
        return Err(crate::i18n::tr(
            "アドレスは「ホスト名:ポート」の形で入力してください",
        ));
    };
    let password = match (password, old) {
        ("", Some(old)) => old.password.clone(),
        (password, _) => password.to_string(),
    };
    if password.is_empty() {
        return Err(crate::i18n::tr("パスワードを入力してください"));
    }
    if password.len() > PASSWORD_MAX {
        return Err(crate::i18n::trf(
            "パスワードは {} バイト以内にしてください",
            &[&PASSWORD_MAX],
        ));
    }
    Ok(Host {
        id: old.map_or_else(new_id, |old| old.id.clone()),
        name: Some(name.trim())
            .filter(|n| !n.is_empty())
            .unwrap_or(&host)
            .to_string(),
        address: address.to_string(),
        password,
    })
}

fn new_id() -> String {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
        .to_string()
}

fn save(app: &AppWindow) {
    let s = app.global::<HostState>();
    let id = EDITING.with(|e| e.borrow().clone());
    let mut book = book();
    let old = book.hosts.iter().find(|h| h.id == id).cloned();
    let host = match from_fields(
        old.as_ref(),
        &s.get_field_name(),
        &s.get_field_address(),
        &s.get_field_password(),
    ) {
        Ok(host) => host,
        Err(e) => return s.set_error(e.into()),
    };
    let id = host.id.clone();
    let current = book.current == id;
    // A new machine is the one to work with from here on.
    let connect = old.as_ref().is_none_or(|old| {
        current && (old.address != host.address || old.password != host.password)
    });
    let saved = change(&mut book, &path(), |b| {
        match b.hosts.iter_mut().find(|h| h.id == id) {
            Some(old) => *old = host,
            None => {
                b.hosts.push(host);
                b.current = id;
            }
        }
    });
    drop(book);
    if let Err(e) = saved {
        return s.set_error(e.into());
    }
    close_dialog(app);
    if connect {
        return changed(app);
    }
    show(app);
    // The server refused the password before, or was not there: it is asked again as it is.
    if current && app.global::<AppState>().get_disconnected() {
        send(Command::Reconnect);
    }
}

/// Removes the machine `id` from the list (asked first: sidebar.rs).
pub(crate) fn remove(app: &AppWindow, id: &str) {
    let was_current = book().current == id;
    let saved = change(&mut book(), &path(), |b| {
        b.hosts.retain(|h| h.id != id);
        if was_current {
            b.current = first(&b.hosts);
        }
    });
    if let Err(e) = saved {
        return app.global::<HostState>().set_error(e.into());
    }
    crate::gui_prefs::forget_machine(id);
    close_dialog(app);
    if was_current {
        changed(app);
    } else {
        show(app);
    }
}

// ------------------------------------------------------------------ folders of the machine

/// The way a path of the other machine is written: with "\" on Windows.
fn separator_of(path: &str) -> char {
    match path.contains('\\') || path.as_bytes().get(1) == Some(&b':') {
        true => '\\',
        false => '/',
    }
}

/// The last part of a path of either system; the path itself for a root.
pub(crate) fn base_name(path: &str) -> String {
    path.trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .filter(|n| !n.is_empty())
        .unwrap_or(path)
        .to_string()
}

/// The name of a folder of the machine the window works with; empty for a root.
pub(crate) fn folder_name(path: &str) -> String {
    if remote() {
        return Some(base_name(path))
            .filter(|n| n != path)
            .unwrap_or_default();
    }
    std::path::Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default()
}

/// The folder `path` is in; none for a root.
pub(crate) fn parent_of(path: &str) -> Option<String> {
    let path = path.trim_end_matches(['/', '\\']);
    let at = path.rfind(['/', '\\'])?;
    let head = &path[..at];
    // The root keeps its separator: "/" and "C:\".
    Some(if head.is_empty() || head.ends_with(':') {
        path[..=at].to_string()
    } else {
        head.to_string()
    })
}

pub(crate) fn join(folder: &str, name: &str) -> String {
    if folder.ends_with(['/', '\\']) {
        format!("{folder}{name}")
    } else {
        format!("{folder}{}{name}", separator_of(folder))
    }
}

/// Lets the person choose a folder of the machine the window works with.
pub(crate) fn pick_folder(app: &AppWindow) {
    let start = STATE.with(|s| {
        let st = s.borrow();
        Some(st.active_cwd.clone())
            .filter(|c| !c.is_empty())
            .or_else(|| st.project_cwds.first().cloned())
            .unwrap_or_else(|| match on_this_phone() {
                // The folder the phone shows as its storage: an app may not list "/".
                true => "/storage/emulated/0".to_string(),
                false => "/".to_string(),
            })
    });
    app.global::<HostState>().set_folder_open(true);
    go_to(app, &start);
}

fn go_to(app: &AppWindow, path: &str) {
    let path = path.trim().to_string();
    if path.is_empty() {
        return;
    }
    let s = app.global::<HostState>();
    s.set_folder_path(path.as_str().into());
    s.set_folder_error("".into());
    s.set_folder_up_enabled(parent_of(&path).is_some());
    show_folders(app, Vec::new());
    FOLDER.with(|f| f.borrow_mut().0 = path.clone());
    crate::settings_page::rpc(
        &format!("hosts.dir:{path}"),
        "fs/readDirectory",
        json!({ "path": path }),
    );
}

fn show_folders(app: &AppWindow, folders: Vec<String>) {
    app.global::<HostState>()
        .set_folders(crate::state::strings(folders.clone()));
    FOLDER.with(|f| f.borrow_mut().1 = folders);
}

pub(crate) fn on_rpc(app: &AppWindow, tag: &str, result: &Result<Value, String>) {
    let Some(path) = tag.strip_prefix("hosts.dir:") else {
        return;
    };
    if FOLDER.with(|f| f.borrow().0 != path) {
        return;
    }
    match result {
        Ok(v) => {
            let mut folders: Vec<String> = v["entries"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|e| e["isDirectory"].as_bool() == Some(true))
                .filter_map(|e| e["fileName"].as_str().map(str::to_string))
                .collect();
            folders.sort_by_key(|n| (n.starts_with('.'), n.to_lowercase()));
            show_folders(app, folders);
        }
        // "/" was a guess: on Windows the server says that it names no drive.
        Err(e) if path == "/" && e.contains("not an absolute path") => go_to(app, "C:\\"),
        Err(e) => app
            .global::<HostState>()
            .set_folder_error(e.as_str().into()),
    }
}

/// What a picture of the screen shows of this file (snapshot.rs), without another machine.
pub(crate) fn demo(app: &AppWindow, what: &str) {
    let saved = Host {
        id: "demo".into(),
        name: "desktop".into(),
        address: "100.64.0.2:8788".into(),
        password: "demo".into(),
    };
    match what {
        "menu" => {
            book().hosts = vec![saved];
            app.global::<HostState>().invoke_open_menu(8.0, 60.0);
        }
        "edit" => open_dialog(
            app,
            "demo",
            &saved,
            &crate::i18n::tr("パスワードが違います"),
        ),
        "folder" => {
            let s = app.global::<HostState>();
            s.set_folder_path("/home/me/projects".into());
            s.set_folder_up_enabled(true);
            show_folders(app, (1..30).map(|n| format!("project-{n}")).collect());
            s.set_folder_open(true);
        }
        _ => {
            open_dialog(app, "", &Host::default(), "");
            let found = [
                ("desktop", "100.64.0.2"),
                ("notebook-with-a-long-name", "100.64.0.3"),
            ];
            show_found(app, found.map(|(n, a)| (n.into(), a.into())).to_vec());
        }
    }
}

pub(crate) fn install(app: &AppWindow, handle: &Rc<client::Handle>) {
    HANDLE.with(|c| *c.borrow_mut() = Some(handle.clone()));
    show(app);
    let s = app.global::<HostState>();
    let on = |f: fn(&AppWindow)| {
        let weak = app.as_weak();
        move || {
            if let Some(app) = weak.upgrade() {
                f(&app);
            }
        }
    };
    let weak = app.as_weak();
    s.on_open_menu(move |x, y| {
        if let Some(app) = weak.upgrade() {
            crate::sidebar::open_menu(&app, menu(), x, y);
        }
    });
    let weak = app.as_weak();
    s.on_pick_found(move |i| {
        let Some(app) = weak.upgrade() else { return };
        if let Some((name, address)) = FOUND.with(|f| f.borrow().get(i as usize).cloned()) {
            let s = app.global::<HostState>();
            s.set_field_name(name.into());
            s.set_field_address(address.into());
        }
    });
    s.on_save(on(save));
    s.on_cancel(on(close_dialog));
    s.on_remove(on(|app| {
        let id = EDITING.with(|e| e.borrow().clone());
        let name = book()
            .hosts
            .iter()
            .find(|h| h.id == id)
            .map(|h| h.name.clone());
        if let Some(name) = name {
            crate::sidebar::ask_remove_host(app, &id, &name);
        }
    }));
    let weak = app.as_weak();
    s.on_folder_go(move |path| {
        if let Some(app) = weak.upgrade() {
            go_to(&app, &path);
        }
    });
    let weak = app.as_weak();
    s.on_folder_enter(move |i| {
        let Some(app) = weak.upgrade() else { return };
        let into = FOLDER.with(|f| {
            let f = f.borrow();
            f.1.get(i as usize).map(|name| join(&f.0, name))
        });
        if let Some(path) = into {
            go_to(&app, &path);
        }
    });
    s.on_folder_up(on(|app| {
        if let Some(up) = parent_of(&FOLDER.with(|f| f.borrow().0.clone())) {
            go_to(app, &up);
        }
    }));
    s.on_folder_cancel(on(|app| app.global::<HostState>().set_folder_open(false)));
    s.on_folder_choose(on(|app| {
        let s = app.global::<HostState>();
        let path = s.get_folder_path().trim().to_string();
        // A path that was typed is looked at first; one that cannot be opened is not taken.
        if path != FOLDER.with(|f| f.borrow().0.clone()) {
            return go_to(app, &path);
        }
        if s.get_folder_error().is_empty() {
            s.set_folder_open(false);
            crate::attach::use_folder(app, &path);
        }
    }));
    ask_notices();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_has_a_host_and_a_port() {
        let split = |a: &str| split_address(a);
        assert_eq!(split("pc"), Some(("pc".into(), 8788)));
        assert_eq!(
            split(" pc.tail.ts.net:9000 "),
            Some(("pc.tail.ts.net".into(), 9000))
        );
        assert_eq!(split("100.64.0.1:1"), Some(("100.64.0.1".into(), 1)));
        assert_eq!(split("fd7a::1"), Some(("fd7a::1".into(), 8788)));
        assert_eq!(split("[fd7a::1]:9"), Some(("fd7a::1".into(), 9)));
        for bad in [
            "",
            "pc:",
            "pc:0",
            "pc:99999",
            "http://pc",
            "a b",
            "me@pc",
            "[::1",
            "[::1]9",
        ] {
            assert_eq!(split(bad), None, "{bad}");
        }
    }

    #[test]
    fn an_address_of_a_japanese_keyboard_is_understood() {
        assert_eq!(
            half_width("１９２．１６８。１．１０：８７８８"),
            "192.168.1.10:8788"
        );
        assert_eq!(half_width("ｍｙーpc.ts.net"), "my-pc.ts.net");
    }

    #[test]
    fn the_saved_machines_come_back_and_a_missing_current_one_is_this_pc() {
        let host = from_fields(None, "", "pc:9000", "secret").ok().unwrap();
        assert_eq!(host.name, "pc");
        let book = Book {
            current: host.id.clone(),
            hosts: vec![host.clone()],
        };
        let back = parse(&to_json(&book));
        assert!(back.current() == Some(&host));
        let mut gone = to_json(&book);
        gone["hosts"] = json!([]);
        assert!(parse(&gone).current().is_none());
        // Without a new password the old one stays.
        let changed = from_fields(Some(&host), "机", "pc", "").ok().unwrap();
        assert!(changed.id == host.id && changed.password == "secret" && changed.name == "机");
        assert!(from_fields(None, "", "pc", "").is_err());
    }

    #[test]
    fn a_change_that_cannot_be_saved_is_not_made() {
        let folder = std::env::temp_dir().join(format!("inocode-hosts-{}", std::process::id()));
        let mut book = Book::default();
        change(&mut book, &folder.join("hosts.json"), |b| {
            b.current = "a".into()
        })
        .unwrap();
        assert_eq!(book.current, "a");
        // The folder of the file is a file here.
        let nowhere = folder.join("hosts.json").join("hosts.json");
        assert!(change(&mut book, &nowhere, |b| b.current = "b".into()).is_err());
        assert_eq!(book.current, "a");
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn paths_of_both_systems_go_up_and_down() {
        assert_eq!(parent_of("C:\\Users\\a").as_deref(), Some("C:\\Users"));
        assert_eq!(parent_of("C:\\Users").as_deref(), Some("C:\\"));
        assert_eq!(parent_of("C:\\"), None);
        assert_eq!(parent_of("/home").as_deref(), Some("/"));
        assert_eq!(parent_of("/"), None);
        assert_eq!(join("C:\\", "Users"), "C:\\Users");
        assert_eq!(join("D:\\a", "b"), "D:\\a\\b");
        assert_eq!(join("/", "home"), "/home");
        assert_eq!(
            (base_name("D:\\a\\b"), base_name("/x/y/"), base_name("/")),
            ("b".into(), "y".into(), "/".into())
        );
    }

    #[test]
    fn only_online_machines_that_can_run_the_server_are_offered() {
        let status = json!({ "Self": { "DNSName": "me.t.ts.net.", "TailscaleIPs": ["fd7a::9", "100.64.0.9"] }, "Peer": {
            "a": { "DNSName": "box.t.ts.net.", "HostName": "BOX", "TailscaleIPs": ["100.64.0.2", "fd7a::2"], "Online": true, "OS": "linux" },
            "b": { "DNSName": "off.t.ts.net.", "TailscaleIPs": ["100.64.0.3"], "Online": false, "OS": "windows" },
            "c": { "DNSName": "phone.t.ts.net.", "TailscaleIPs": ["100.64.0.4"], "Online": true, "OS": "android" } } });
        assert_eq!(
            peers(&status),
            [("box".to_string(), "100.64.0.2".to_string())]
        );
        assert_eq!(
            own_address(&status),
            Some(("me.t.ts.net".into(), "100.64.0.9".into()))
        );
    }

    #[test]
    fn what_the_machine_before_says_is_dropped_until_the_switch() {
        assert!(!stale(&Event::HostChanged));
        SWITCHING.with(|s| s.set(1));
        assert!(stale(&Event::Delta("old".into())));
        let back = Event::Unsent {
            text: "mine".into(),
            items: Vec::new(),
            why: String::new(),
        };
        assert!(!stale(&back));
        assert!(stale(&Event::HostChanged));
        assert!(!stale(&Event::Delta("new".into())));
    }
}
