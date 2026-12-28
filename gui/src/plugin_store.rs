//! The plugin store (the sidebar's 「プラグイン」), the question before an installation, and the list
//! of the installed plugins in the settings (docs/evidence/plugin-store.md).
//!
//! plugin/list gives every catalog's plugins; plugins/details what one holds; plugins/icon its
//! picture, asked only for the cards that are in the window.

use crate::settings_page::rpc;
use crate::tabs::Host;
use crate::*;
use serde_json::{json, Value};
use slint::{Image, Model, Rgba8Pixel, SharedPixelBuffer};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

/// The cards a section of the store shows before its category is opened.
const IN_SECTION: usize = 6;
const RECOMMENDED: &str = "recommended";

#[derive(Clone, Debug, Default, PartialEq)]
struct Plugin {
    id: String,
    name: String,
    desc: String,
    category: String,
    developer: String,
    website: String,
    /// The marketplace by its name in the requests, and as it is shown.
    market: String,
    marketplace: String,
    logo: bool,
    recommended: bool,
    installed: bool,
    enabled: bool,
}

#[derive(Clone, Default)]
struct Market {
    name: String,
    title: String,
    count: usize,
    source: String,
    removable: bool,
}

/// What the store shows.
#[derive(Clone, Default, PartialEq)]
enum Place {
    #[default]
    Home,
    Category(String),
    Plugin(String),
}

#[derive(Default)]
struct Data {
    plugins: Vec<Plugin>,
    markets: Vec<Market>,
    icons: HashMap<String, Image>,
    /// The plugins whose picture was asked for.
    asked: HashSet<String>,
    /// The pictures are the ones for a dark screen.
    dark: bool,
    busy: HashSet<String>,
    place: Place,
    /// The answers of plugins/details.
    contents: HashMap<String, Value>,
    installing: Option<String>,
    /// The example request to start a chat with once its plugin is installed.
    prompt: Option<String>,
    managed: Option<String>,
    /// The marketplace the store shows; all of them when there is none.
    source: Option<String>,
}

thread_local! {
    static D: RefCell<Data> = RefCell::new(Data::default());
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

fn list<'a>(v: &'a Value, k: &str) -> impl Iterator<Item = &'a Value> {
    v.get(k).and_then(Value::as_array).into_iter().flatten()
}

fn model<T: Clone + 'static>(rows: Vec<T>) -> ModelRc<T> {
    ModelRc::from(Rc::new(VecModel::from(rows)))
}

fn status(app: &AppWindow, text: &str) {
    app.global::<AppState>().set_status(text.into());
    app.global::<AppState>().set_status_level(2);
}

/// The categories of the store and their titles, in the order shown.
fn categories() -> Vec<(&'static str, String)> {
    vec![
        ("development", crate::i18n::tr("開発")),
        ("productivity", crate::i18n::tr("仕事の効率化")),
        ("design", crate::i18n::tr("デザイン・制作")),
        ("data", crate::i18n::tr("データベース・分析")),
        ("operations", crate::i18n::tr("監視・運用")),
        ("security", crate::i18n::tr("セキュリティ")),
        ("communication", crate::i18n::tr("コミュニケーション")),
        ("education", crate::i18n::tr("教育・研究")),
        ("finance", crate::i18n::tr("金融")),
        ("other", crate::i18n::tr("その他")),
    ]
}

fn category_title(key: &str) -> String {
    if key == RECOMMENDED {
        return crate::i18n::tr("おすすめ");
    }
    categories()
        .into_iter()
        .find(|(k, _)| *k == key)
        .map(|(_, title)| title)
        .unwrap_or_default()
}

/// The marketplaces that come with inocode are called after whose plugins they hold.
fn market_title(m: &Value) -> String {
    match (m["removable"] == Value::Bool(false), s(m, "name")) {
        (true, "claude-plugins-official") => crate::i18n::tr("Claude 公式"),
        (true, "openai-curated") => crate::i18n::tr("Codex 公式"),
        (true, "inocode-plugins") => crate::i18n::tr("inocode 公式"),
        (_, name) => match m.pointer("/interface/displayName").and_then(Value::as_str) {
            Some(title) if !title.is_empty() => title.to_string(),
            _ => name.to_string(),
        },
    }
}

/// The marketplaces and plugins of a plugin/list answer.
fn read(v: &Value) -> (Vec<Market>, Vec<Plugin>) {
    let mut markets = Vec::new();
    let mut plugins = Vec::new();
    for m in list(v, "marketplaces") {
        let title = market_title(m);
        markets.push(Market {
            name: s(m, "name").to_string(),
            title: title.clone(),
            count: list(m, "plugins").count(),
            source: match s(m, "path") {
                "" => s(m, "source").to_string(),
                path => path.to_string(),
            },
            removable: m["removable"] == Value::Bool(true),
        });
        for p in list(m, "plugins") {
            let shown = p.get("interface").unwrap_or(&Value::Null);
            let is = |of: &Value, key: &str| of.get(key) == Some(&Value::Bool(true));
            plugins.push(Plugin {
                id: s(p, "id").to_string(),
                name: match s(shown, "displayName") {
                    "" => s(p, "name").to_string(),
                    name => name.to_string(),
                },
                desc: s(shown, "shortDescription").to_string(),
                category: s(shown, "category").to_string(),
                developer: s(shown, "developerName").to_string(),
                website: s(shown, "websiteUrl").to_string(),
                market: s(m, "name").to_string(),
                marketplace: title.clone(),
                logo: is(shown, "logo"),
                recommended: is(p, "recommended"),
                installed: is(p, "installed"),
                enabled: is(p, "enabled"),
            });
        }
    }
    (markets, plugins)
}

/// The plugins of a category; those that bring a picture of their own come first.
fn in_category<'a>(plugins: &'a [Plugin], key: &str) -> Vec<&'a Plugin> {
    if key == RECOMMENDED {
        return plugins.iter().filter(|p| p.recommended).collect();
    }
    let mut found: Vec<&Plugin> = plugins
        .iter()
        .filter(|p| p.category == key && !p.recommended)
        .collect();
    found.sort_by_key(|p| !p.logo);
    found
}

/// The plugins with every word of `query`: by name first, the ones that begin with it at the top.
fn search<'a>(plugins: &'a [Plugin], query: &str) -> Vec<&'a Plugin> {
    let query = query.trim().to_lowercase();
    let words: Vec<&str> = query.split_whitespace().collect();
    if words.is_empty() {
        return Vec::new();
    }
    let mut found: Vec<(u8, &Plugin)> = plugins
        .iter()
        .filter_map(|p| {
            let name = format!("{} {}", p.name, p.id).to_lowercase();
            let all = format!(
                "{name} {} {} {}",
                p.desc.to_lowercase(),
                p.developer.to_lowercase(),
                category_title(&p.category).to_lowercase()
            );
            if !words.iter().all(|w| all.contains(w)) {
                return None;
            }
            let rank = if name.starts_with(&query) {
                0
            } else if words.iter().all(|w| name.contains(w)) {
                1
            } else {
                2
            };
            Some((rank, p))
        })
        .collect();
    found.sort_by_key(|(rank, _)| *rank);
    found.into_iter().map(|(_, p)| p).collect()
}

/// The plugins of the marketplace the store shows.
fn of_source(d: &Data) -> Vec<Plugin> {
    d.plugins
        .iter()
        .filter(|p| d.source.as_ref().is_none_or(|market| *market == p.market))
        .cloned()
        .collect()
}

fn card(d: &Data, p: &Plugin) -> PlugCard {
    PlugCard {
        id: p.id.as_str().into(),
        name: p.name.as_str().into(),
        desc: p.desc.as_str().into(),
        source: p.marketplace.as_str().into(),
        icon: d.icons.get(&p.id).cloned().unwrap_or_default(),
        installed: p.installed,
        enabled: p.enabled,
        busy: d.busy.contains(&p.id),
    }
}

fn cards<'a>(d: &Data, plugins: impl IntoIterator<Item = &'a Plugin>) -> ModelRc<PlugCard> {
    model(plugins.into_iter().map(|p| card(d, p)).collect())
}

fn find(d: &Data, id: &str) -> Option<Plugin> {
    d.plugins.iter().find(|p| p.id == id).cloned()
}

fn by_line(p: &Plugin, rest: &str) -> String {
    let maker = match p.developer.as_str() {
        "" => String::new(),
        maker => crate::i18n::trf("提供元: {}", &[&maker]),
    };
    [maker.as_str(), rest]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ・ ")
}

/// Everything that is made from the plugins.
fn render(app: &AppWindow) {
    let st = app.global::<PluginStoreState>();
    let query = st.get_query().to_string();
    let manage_query = st.get_manage_query().to_string();
    D.with(|d| {
        let d = d.borrow();
        let shown = of_source(&d);
        let all = crate::i18n::tr("すべてのソース");
        let chosen = d
            .markets
            .iter()
            .find(|m| Some(&m.name) == d.source.as_ref());
        st.set_source(chosen.map_or(all.as_str(), |m| m.title.as_str()).into());
        st.set_sources(model(
            std::iter::once(all.as_str())
                .chain(d.markets.iter().map(|m| m.title.as_str()))
                .map(SharedString::from)
                .collect(),
        ));
        let mut keys = vec![RECOMMENDED];
        keys.extend(categories().into_iter().map(|(key, _)| key));
        let sections: Vec<PlugSection> = keys
            .into_iter()
            .filter_map(|key| {
                let plugins = in_category(&shown, key);
                (!plugins.is_empty()).then(|| PlugSection {
                    key: key.into(),
                    title: category_title(key).into(),
                    cards: cards(&d, plugins.into_iter().take(IN_SECTION)),
                })
            })
            .collect();
        st.set_sections(model(sections));
        st.set_found(cards(&d, search(&shown, &query)));
        let installed: Vec<&Plugin> = d.plugins.iter().filter(|p| p.installed).collect();
        st.set_installed_count(installed.len() as i32);
        let shown: Vec<&Plugin> = match manage_query.trim() {
            "" => installed,
            query => search(&d.plugins, query)
                .into_iter()
                .filter(|p| p.installed)
                .collect(),
        };
        st.set_installed(cards(&d, shown));
        st.set_markets(model(
            d.markets
                .iter()
                .map(|m| MarketRow {
                    name: m.name.as_str().into(),
                    title: m.title.as_str().into(),
                    count: crate::i18n::trf("{} 個のプラグイン", &[&m.count]).into(),
                    source: m.source.as_str().into(),
                    removable: m.removable,
                    busy: d.busy.contains(&m.name),
                })
                .collect(),
        ));
    });
    render_place(app);
    render_managed(app);
}

/// The category or the plugin that is open.
fn render_place(app: &AppWindow) {
    let st = app.global::<PluginStoreState>();
    D.with(|d| {
        let d = d.borrow();
        match &d.place {
            Place::Home => st.set_view(0),
            Place::Category(key) => {
                st.set_category_title(category_title(key).into());
                st.set_category_cards(cards(&d, in_category(&of_source(&d), key)));
                st.set_view(1);
            }
            Place::Plugin(id) => {
                let Some(p) = find(&d, id) else {
                    st.set_view(0);
                    return;
                };
                show_plugin(app, &d, &p);
                st.set_view(2);
            }
        }
    });
}

fn lines(contents: &Value, key: &str, glyph: SharedString) -> Vec<PlugLine> {
    list(contents, key)
        .map(|item| PlugLine {
            glyph: glyph.clone(),
            title: s(item, "name").into(),
            detail: s(item, "description").into(),
        })
        .collect()
}

fn show_plugin(app: &AppWindow, d: &Data, p: &Plugin) {
    let st = app.global::<PluginStoreState>();
    let glyph = app.global::<Glyph>();
    let none = Value::Null;
    let contents = d.contents.get(&p.id).unwrap_or(&none);
    st.set_plugin(card(d, p));
    st.set_by_line(by_line(p, &p.desc).into());
    st.set_prompts(model(
        list(contents, "prompts")
            .filter_map(Value::as_str)
            .map(SharedString::from)
            .collect(),
    ));
    let long = s(contents, "description");
    st.set_long_text(if long == p.desc { "" } else { long }.into());
    st.set_servers(model(lines(contents, "servers", glyph.get_dns())));
    st.set_plugin_skills(model(lines(contents, "skills", glyph.get_book())));
    st.set_commands(model(
        list(contents, "commands")
            .filter_map(Value::as_str)
            .map(|name| PlugLine {
                glyph: glyph.get_terminal(),
                title: name.into(),
                detail: "".into(),
            })
            .collect(),
    ));
    st.set_info(model(
        [
            (crate::i18n::tr("開発者"), p.developer.as_str()),
            (
                crate::i18n::tr("カテゴリー"),
                category_title(&p.category).as_str(),
            ),
            (crate::i18n::tr("バージョン"), s(contents, "version")),
            (crate::i18n::tr("ソース"), p.marketplace.as_str()),
        ]
        .into_iter()
        .filter(|(_, value)| !value.is_empty())
        .map(|(title, value)| PlugLine {
            glyph: "".into(),
            title: title.into(),
            detail: value.into(),
        })
        .collect(),
    ));
    st.set_website(
        Some(p.website.as_str())
            .filter(|url| url.starts_with("https://") || url.starts_with("http://"))
            .unwrap_or_default()
            .into(),
    );
}

/// The settings of the plugin that is open in the settings.
fn render_managed(app: &AppWindow) {
    let managed = D.with(|d| {
        let d = d.borrow();
        d.managed.as_ref().and_then(|id| find(&d, id))
    });
    let st = app.global::<PluginStoreState>();
    match managed {
        Some(p) if p.installed => {
            st.set_managed(p.id.as_str().into());
            st.set_managed_name(p.name.as_str().into());
            crate::settings_plugin_options::show(app, &p.id, &p.desc, p.enabled);
        }
        _ => st.set_managed("".into()),
    }
}

/// Reads the plugins again.
pub(crate) fn refresh(app: &AppWindow) {
    app.global::<PluginStoreState>().set_loading(true);
    rpc("store.list", "plugin/list", json!({}));
}

fn refresh_skills() {
    let cwd = STATE.with(|st| st.borrow().active_cwd.clone());
    rpc("store.skills", "skills/list", json!({ "cwds": [cwd] }));
}

fn go(app: &AppWindow, place: Place) {
    if let Place::Plugin(id) = &place {
        let known = D.with(|d| d.borrow().contents.contains_key(id));
        let st = app.global::<PluginStoreState>();
        st.set_detail_error("".into());
        st.set_detail_loading(!known);
        if !known {
            rpc(
                &format!("store.details:{id}"),
                "plugins/details",
                json!({ "plugin": id }),
            );
        }
    }
    D.with(|d| d.borrow_mut().place = place);
    render_place(app);
}

/// Shows a category or a plugin the back and forward arrows lead to.
pub(crate) fn show_at(app: &AppWindow, category: &str, plugin: &str) {
    app.global::<Tabs>()
        .set_current(app.global::<Tabs>().get_store());
    go(
        app,
        match (category, plugin) {
            ("", id) => Place::Plugin(id.to_string()),
            (key, _) => Place::Category(key.to_string()),
        },
    );
}

fn open_plugin(app: &AppWindow, id: &str) {
    app.global::<SettingsPageState>().set_open(false);
    show_at(app, "", id);
    crate::nav::visit(app, crate::nav::Entry::Store(String::new(), id.to_string()));
}

/// Shows the installed plugins in the settings, or the settings of one of them.
pub(crate) fn show_managed(app: &AppWindow, id: &str) {
    D.with(|d| d.borrow_mut().managed = (!id.is_empty()).then(|| id.to_string()));
    render_managed(app);
}

fn open_managed(app: &AppWindow, id: &str) {
    if !crate::settings_page::plugins_shown(app) {
        crate::settings_page::open_plugins(app);
    }
    crate::nav::dialog_visit(app, crate::nav::Entry::Plugin(id.to_string()));
    show_managed(app, id);
}

/// `name@catalog` in the names the requests use.
fn params(id: &str) -> Value {
    let (name, catalog) = id.rsplit_once('@').unwrap_or((id, ""));
    json!({ "pluginName": name, "remoteMarketplaceName": catalog })
}

fn ask_install(app: &AppWindow, id: &str) {
    let st = app.global::<PluginStoreState>();
    let Some((shown, by)) = D.with(|d| {
        let mut d = d.borrow_mut();
        let p = find(&d, id)?;
        d.installing = Some(id.to_string());
        Some((card(&d, &p), by_line(&p, &p.marketplace)))
    }) else {
        return;
    };
    st.set_install_plugin(shown);
    st.set_install_by(by.into());
    st.set_install_lines(model(Vec::new()));
    st.set_install_error("".into());
    st.set_install_ready(false);
    st.set_install_busy(false);
    st.set_install_open(true);
    rpc(&format!("store.preview:{id}"), "plugin/preview", params(id));
}

/// What an installation adds: what plugins/preview says of it, and its skills by name.
fn added(preview: &Value) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = list(preview, "items")
        .map(crate::settings_plugins::shown_item)
        .collect();
    let names = |key: &str| -> Vec<&str> {
        list(&preview["contents"], key)
            .filter_map(|item| item.as_str().or_else(|| item["name"].as_str()))
            .collect()
    };
    let commands = names("commands");
    if !commands.is_empty() {
        out.push((
            crate::i18n::trf("コマンド {} 件", &[&commands.len()]),
            commands.join("、"),
        ));
    }
    let skills = names("skills");
    if !skills.is_empty() {
        out.push((
            crate::i18n::trf("スキル {} 件", &[&skills.len()]),
            skills.join("、"),
        ));
    }
    out
}

fn uninstall(app: &AppWindow, id: &str) {
    D.with(|d| d.borrow_mut().busy.insert(id.to_string()));
    update_card(app, id);
    rpc(
        &format!("store.remove:{id}"),
        "plugin/uninstall",
        json!({ "pluginId": id }),
    );
}

/// Draws the cards of `id` again where they are.
fn update_card(app: &AppWindow, id: &str) {
    let Some(new) = D.with(|d| {
        let d = d.borrow();
        find(&d, id).map(|p| card(&d, &p))
    }) else {
        return;
    };
    let st = app.global::<PluginStoreState>();
    let put = |cards: ModelRc<PlugCard>| {
        for i in 0..cards.row_count() {
            if cards.row_data(i).is_some_and(|c| c.id == new.id) {
                cards.set_row_data(i, new.clone());
            }
        }
    };
    for section in st.get_sections().iter() {
        put(section.cards);
    }
    put(st.get_found());
    put(st.get_category_cards());
    put(st.get_installed());
    if st.get_plugin().id == new.id {
        st.set_plugin(new.clone());
    }
    if st.get_install_plugin().id == new.id {
        st.set_install_plugin(new.clone());
    }
}

/// The picture of a tile: the PNG in the middle of a square with round corners. A small one keeps
/// room around it, as it would be blurred when it filled the tile.
fn tile(png: &[u8]) -> Option<Image> {
    let mut reader = png::Decoder::new(std::io::Cursor::new(png))
        .read_info()
        .ok()?;
    let mut pixels = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut pixels).ok()?;
    if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
        return None;
    }
    let (w, h) = (info.width, info.height);
    let longest = w.max(h);
    let side = match longest >= 64 {
        true => longest,
        false => longest * 8 / 5,
    };
    let (left, top) = ((side - w) / 2, (side - h) / 2);
    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(side, side);
    let radius = side as f32 * 0.225;
    let out = buffer.make_mut_slice();
    for y in 0..h {
        for x in 0..w {
            let from = ((y * w + x) * 4) as usize;
            let (cx, cy) = (x + left, y + top);
            // How far the middle of the pixel is outside the round corner next to it
            let away = |at: u32| {
                let at = at as f32 + 0.5;
                (radius - at).max(at - (side as f32 - radius)).max(0.0)
            };
            let covered = (radius + 0.5 - away(cx).hypot(away(cy))).clamp(0.0, 1.0);
            out[(cy * side + cx) as usize] = Rgba8Pixel {
                r: pixels[from],
                g: pixels[from + 1],
                b: pixels[from + 2],
                a: (pixels[from + 3] as f32 * covered) as u8,
            };
        }
    }
    Some(Image::from_rgba8(buffer))
}

fn want_icon(app: &AppWindow, id: &str) {
    let dark = app.global::<Theme>().get_dark();
    let ask = D.with(|d| {
        let mut d = d.borrow_mut();
        if d.dark != dark {
            d.dark = dark;
            d.asked.clear();
            d.icons.clear();
        }
        d.asked.insert(id.to_string())
    });
    if ask {
        rpc(
            &format!("store.icon:{id}"),
            "plugins/icon",
            json!({ "plugin": id, "dark": dark }),
        );
    }
}

/// Opens a new chat with `text` ready to be sent.
fn start_chat(app: &AppWindow, text: &str) {
    app.global::<Tabs>().invoke_select(0);
    app.global::<AppState>().invoke_new_chat();
    app.set_prompt(text.into());
    app.global::<AttachState>().invoke_text_changed(text.into());
}

pub(crate) fn install(app: &AppWindow, _host: &Host) {
    let st = app.global::<PluginStoreState>();
    macro_rules! on {
        ($set:ident, |$app:ident $(, $arg:ident)*| $body:expr) => {{
            let weak = app.as_weak();
            st.$set(move |$($arg),*| {
                let Some($app) = weak.upgrade() else { return };
                let $app = &$app;
                $body
            });
        }};
    }
    on!(on_home, |app| app
        .global::<Tabs>()
        .invoke_select(app.global::<Tabs>().get_store()));
    on!(on_open, |app, id| open_plugin(app, &id));
    on!(on_open_category, |app, key| {
        go(app, Place::Category(key.to_string()));
        crate::nav::visit(
            app,
            crate::nav::Entry::Store(key.to_string(), String::new()),
        );
    });
    on!(on_search, |app, query| {
        let found = D.with(|d| {
            let d = d.borrow();
            cards(&d, search(&of_source(&d), &query))
        });
        app.global::<PluginStoreState>().set_found(found);
    });
    on!(on_pick_source, |app, index| {
        D.with(|d| {
            let mut d = d.borrow_mut();
            let chosen = usize::try_from(index - 1).ok();
            d.source = chosen.and_then(|i| d.markets.get(i).map(|m| m.name.clone()));
        });
        render(app);
    });
    on!(on_manage_search, |app, _query| render(app));
    on!(on_want_icon, |app, id| want_icon(app, &id));
    on!(on_ask_install, |app, id| {
        D.with(|d| d.borrow_mut().prompt = None);
        ask_install(app, &id);
    });
    on!(on_install, |app| {
        let Some(id) = D.with(|d| d.borrow().installing.clone()) else {
            return;
        };
        let st = app.global::<PluginStoreState>();
        st.set_install_busy(true);
        st.set_install_error("".into());
        rpc(
            &format!("store.install:{id}"),
            "plugin/install",
            params(&id),
        );
    });
    on!(on_cancel, |app| {
        D.with(|d| {
            let mut d = d.borrow_mut();
            d.installing = None;
            d.prompt = None;
        });
        app.global::<PluginStoreState>().set_install_open(false);
    });
    on!(on_card_menu, |app, id, x, y| {
        let mut remove = crate::sidebar::simple_item(
            &format!("plug-remove:{id}"),
            &crate::i18n::tr("アンインストール"),
            &app.global::<Glyph>().get_delete(),
        );
        remove.danger = true;
        let items = vec![
            crate::sidebar::simple_item(
                &format!("plug-settings:{id}"),
                &crate::i18n::tr("設定"),
                &app.global::<Glyph>().get_settings(),
            ),
            crate::sidebar::separator(),
            remove,
        ];
        crate::sidebar::open_menu(app, items, x, y);
    });
    on!(on_add_menu, |app, x, y| {
        let items = vec![
            crate::sidebar::simple_item(
                "plug-add-market",
                &crate::i18n::tr("マーケットプレイスを追加"),
                &app.global::<Glyph>().get_add(),
            ),
            crate::sidebar::simple_item(
                "plug-add-mcp",
                &crate::i18n::tr("MCP サーバーを追加"),
                &app.global::<Glyph>().get_settings(),
            ),
        ];
        crate::sidebar::open_menu(app, items, x, y);
    });
    on!(on_refresh, |app| {
        app.global::<PluginStoreState>().set_loading(true);
        rpc("store.upgrade:", "marketplace/upgrade", json!({}));
        refresh_skills();
    });
    on!(on_manage, |app| crate::settings_page::open_plugins(app));
    on!(on_open_store, |app| {
        app.global::<SettingsPageState>().set_open(false);
        app.global::<PluginStoreState>().invoke_home();
    });
    on!(on_skill_toggle, |_app, path, on| rpc(
        "store.skill",
        "skills/config/write",
        json!({ "path": path.as_str(), "enabled": on }),
    ));
    on!(on_try_prompt, |app, index| {
        let st = app.global::<PluginStoreState>();
        let Some(text) = st.get_prompts().row_data(index as usize) else {
            return;
        };
        let plugin = st.get_plugin();
        if plugin.installed {
            start_chat(app, &text);
        } else {
            D.with(|d| d.borrow_mut().prompt = Some(text.to_string()));
            ask_install(app, &plugin.id);
        }
    });
    on!(on_open_website, |app| crate::settings_page::open_url(
        &app.global::<PluginStoreState>().get_website()
    ));
    on!(on_add_market, |app| {
        let st = app.global::<PluginStoreState>();
        let source = st.get_add_source().trim().to_string();
        if source.is_empty() || st.get_add_busy() {
            return;
        }
        st.set_add_error("".into());
        st.set_add_busy(true);
        rpc(
            "store.market.add",
            "marketplace/add",
            json!({ "source": source }),
        );
    });
    on!(on_manage_open, |app, id| open_managed(app, &id));
    on!(on_enable, |_app, id, on| enable(&id, on));
    on!(on_update_market, |app, name| {
        D.with(|d| d.borrow_mut().busy.insert(name.to_string()));
        render(app);
        rpc(
            &format!("store.upgrade:{name}"),
            "marketplace/upgrade",
            json!({ "marketplaceName": name.as_str() }),
        );
    });
    on!(on_remove_market, |_app, name| rpc(
        "store.market.remove",
        "marketplace/remove",
        json!({ "marketplaceName": name.as_str() }),
    ));
}

pub(crate) fn enable(id: &str, on: bool) {
    // the id may hold dots: it is one quoted part of the key path
    let quoted = id.replace('\\', "\\\\").replace('"', "\\\"");
    rpc(
        "store.enable",
        "config/value/write",
        json!({ "keyPath": format!("plugins.\"{quoted}\".enabled"), "value": on, "mergeStrategy": "replace" }),
    );
}

/// The rows of the settings of one plugin that do something with it.
pub(crate) fn action(app: &AppWindow, id: &str) -> bool {
    if let Some(id) = id.strip_prefix("plug-page:") {
        open_plugin(app, id);
    } else if let Some(id) = id.strip_prefix("plug-remove:") {
        uninstall(app, id);
    } else {
        return false;
    }
    true
}

pub(crate) fn menu_pick(app: &AppWindow, picked: &str) -> bool {
    if let Some(id) = picked.strip_prefix("plug-settings:") {
        open_managed(app, id);
        return true;
    }
    match picked {
        "plug-add-market" => {
            let st = app.global::<PluginStoreState>();
            st.set_add_source("".into());
            st.set_add_error("".into());
            st.set_add_busy(false);
            st.set_add_open(true);
            true
        }
        "plug-add-mcp" => {
            crate::settings_page::open_mcp(app);
            true
        }
        picked => action(app, picked),
    }
}

/// The store was chosen in the sidebar, or a way back leads to its first page.
pub(crate) fn opened(app: &AppWindow, _host: &Host) {
    go(app, Place::Home);
    refresh(app);
    refresh_skills();
}

pub(crate) fn event(app: &AppWindow, _host: &Host, event: &client::Event) {
    let client::Event::Rpc { tag, result } = event else {
        return;
    };
    let Some(tag) = tag.strip_prefix("store.") else {
        return;
    };
    let (what, id) = tag.split_once(':').unwrap_or((tag, ""));
    let st = app.global::<PluginStoreState>();
    let short = |e: &String| crate::errmsg::short(e);
    match (what, result) {
        ("list", Ok(v)) => {
            st.set_loading(false);
            let failed: Vec<String> = list(v, "marketplaceLoadErrors")
                .map(|e| {
                    format!(
                        "{} {}",
                        crate::i18n::trf("{} を読み込めませんでした", &[&s(e, "marketplaceName")]),
                        s(e, "message")
                    )
                })
                .collect();
            st.set_error(failed.join("\n").into());
            let (markets, plugins) = read(v);
            D.with(|d| {
                let mut d = d.borrow_mut();
                // a marketplace that was removed is not the chosen one any more
                let kept = |name: &String| markets.iter().any(|m| m.name == *name);
                d.source = d.source.take().filter(kept);
                d.markets = markets;
                d.plugins = plugins;
            });
            render(app);
        }
        ("list", Err(e)) => {
            st.set_loading(false);
            st.set_error(
                crate::i18n::trf("プラグインを読み込めませんでした: {}", &[&short(e)]).into(),
            );
        }
        ("icon", Ok(v)) => {
            let picture = v["png"]
                .as_str()
                .map(crate::side_panel::b64::decode)
                .and_then(|png| tile(&png));
            if let Some(picture) = picture {
                D.with(|d| d.borrow_mut().icons.insert(id.to_string(), picture));
                update_card(app, id);
            }
        }
        ("details", result) => {
            let open = D.with(|d| d.borrow().place == Place::Plugin(id.to_string()));
            if let Ok(v) = result {
                D.with(|d| {
                    d.borrow_mut()
                        .contents
                        .insert(id.to_string(), v["contents"].clone())
                });
            }
            if open {
                st.set_detail_loading(false);
                if let Err(e) = result {
                    st.set_detail_error(
                        crate::i18n::trf("内容を取得できませんでした: {}", &[&short(e)]).into(),
                    );
                }
                render_place(app);
            }
        }
        ("preview", result) => {
            if D.with(|d| d.borrow().installing.as_deref() != Some(id)) {
                return;
            }
            match result {
                Ok(v) => {
                    let glyph = app.global::<Glyph>().get_extension();
                    st.set_install_lines(model(
                        added(v)
                            .into_iter()
                            .map(|(title, detail)| PlugLine {
                                glyph: glyph.clone(),
                                title: title.into(),
                                detail: detail.into(),
                            })
                            .collect(),
                    ));
                    st.set_install_ready(true);
                }
                Err(e) => st.set_install_error(
                    crate::i18n::trf("内容を取得できませんでした: {}", &[&short(e)]).into(),
                ),
            }
        }
        ("install", result) => {
            let here = D.with(|d| d.borrow().installing.as_deref() == Some(id));
            match result {
                Ok(_) => {
                    let prompt = D.with(|d| {
                        let mut d = d.borrow_mut();
                        d.contents.remove(id);
                        here.then(|| {
                            d.installing = None;
                            d.prompt.take()
                        })
                        .flatten()
                    });
                    if here {
                        st.set_install_open(false);
                    }
                    let place = D.with(|d| d.borrow().place.clone());
                    if place == Place::Plugin(id.to_string()) {
                        go(app, place);
                    }
                    if let Some(prompt) = prompt {
                        start_chat(app, &prompt);
                    }
                }
                Err(e) => {
                    let text = crate::i18n::trf(
                        "プラグインをインストールできませんでした: {}",
                        &[&short(e)],
                    );
                    if here {
                        st.set_install_busy(false);
                        st.set_install_error(text.into());
                    } else {
                        status(app, &text);
                    }
                }
            }
            refresh(app);
            refresh_skills();
        }
        ("remove", result) => {
            D.with(|d| {
                let mut d = d.borrow_mut();
                d.busy.remove(id);
                d.contents.remove(id);
            });
            match result {
                Ok(_) => {
                    if D.with(|d| d.borrow().managed.as_deref() == Some(id)) {
                        show_managed(app, "");
                    }
                    let place = D.with(|d| d.borrow().place.clone());
                    if place == Place::Plugin(id.to_string()) {
                        go(app, place);
                    }
                }
                Err(e) => status(
                    app,
                    &crate::i18n::trf(
                        "プラグインをアンインストールできませんでした: {}",
                        &[&short(e)],
                    ),
                ),
            }
            update_card(app, id);
            refresh(app);
            refresh_skills();
        }
        ("upgrade", result) => {
            D.with(|d| {
                let mut d = d.borrow_mut();
                d.busy.remove(id);
                d.contents.clear();
            });
            if let Err(e) = result {
                status(
                    app,
                    &crate::i18n::trf(
                        "マーケットプレイスをアップデートできませんでした: {}",
                        &[&short(e)],
                    ),
                );
            }
            refresh(app);
        }
        ("market.add", result) => {
            st.set_add_busy(false);
            match result {
                Ok(_) => {
                    st.set_add_open(false);
                    refresh(app);
                }
                Err(e) => st.set_add_error(short(e).into()),
            }
        }
        ("market.remove", result) => {
            if let Err(e) = result {
                status(
                    app,
                    &crate::i18n::trf("マーケットプレイスを削除できませんでした: {}", &[&short(e)]),
                );
            }
            refresh(app);
        }
        ("enable" | "skill", result) => {
            if let Err(e) = result {
                status(
                    app,
                    &crate::i18n::trf("設定を保存できませんでした: {}", &[&short(e)]),
                );
            }
            match what {
                "enable" => refresh(app),
                _ => refresh_skills(),
            }
        }
        ("skills", Ok(v)) => st.set_skills(model(
            list(v, "data")
                .flat_map(|folder| list(folder, "skills"))
                .map(|skill| SkillCard {
                    path: s(skill, "path").into(),
                    name: s(skill, "name").into(),
                    desc: s(skill, "description").into(),
                    on: skill["enabled"].as_bool().unwrap_or(true),
                })
                .collect(),
        )),
        _ => {}
    }
}

/// The window works with another machine now: what the one before said is dropped.
pub(crate) fn machine_changed(app: &AppWindow) {
    D.with(|d| *d.borrow_mut() = Data::default());
    let st = app.global::<PluginStoreState>();
    st.set_install_open(false);
    st.set_add_open(false);
    st.set_error("".into());
    st.set_skills(model(Vec::new()));
    render(app);
    if app.global::<Tabs>().get_current() == app.global::<Tabs>().get_store() {
        refresh(app);
        refresh_skills();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plugin(id: &str, category: &str, logo: bool, recommended: bool) -> Value {
        json!({"id": id, "name": id, "installed": false, "enabled": false, "recommended": recommended,
               "interface": {"displayName": id, "shortDescription": "Works with files", "category": category, "logo": logo}})
    }

    fn sample() -> Vec<Plugin> {
        read(&json!({"marketplaces": [
            {"name": "theirs", "plugins": [plugin("files@theirs", "development", false, false), plugin("git@theirs", "development", true, false)]},
            {"name": "own", "removable": true, "plugins": [plugin("digit@own", "development", true, true)]},
        ]}))
        .1
    }

    fn ids(found: Vec<&Plugin>) -> Vec<&str> {
        found.into_iter().map(|p| p.id.as_str()).collect()
    }

    #[test]
    fn a_recommended_plugin_is_shown_only_among_the_recommended() {
        let plugins = sample();
        assert_eq!(ids(in_category(&plugins, RECOMMENDED)), ["digit@own"]);
        assert_eq!(
            ids(in_category(&plugins, "development")),
            ["git@theirs", "files@theirs"]
        );
        assert!(in_category(&plugins, "finance").is_empty());
    }

    #[test]
    fn a_marketplace_can_be_chosen_and_the_built_in_ones_are_named() {
        let (markets, plugins) = read(&json!({"marketplaces": [
            {"name": "openai-curated", "removable": false, "plugins": [plugin("a@openai-curated", "design", false, false)]},
            {"name": "mine", "removable": true, "interface": {"displayName": "Mine"}, "plugins": [plugin("b@mine", "design", false, false)]},
        ]}));
        assert_eq!(markets[0].title, crate::i18n::tr("Codex 公式"));
        assert_eq!(markets[1].title, "Mine");
        let mut d = Data {
            plugins,
            ..Data::default()
        };
        assert_eq!(of_source(&d).len(), 2);
        d.source = Some("mine".into());
        assert_eq!(ids(of_source(&d).iter().collect()), ["b@mine"]);
    }

    #[test]
    fn a_name_that_begins_with_the_query_is_found_first() {
        let plugins = sample();
        assert_eq!(ids(search(&plugins, "GIT")), ["git@theirs", "digit@own"]);
        assert_eq!(ids(search(&plugins, "files"))[0], "files@theirs");
        assert_eq!(search(&plugins, "files").len(), 3);
        assert!(search(&plugins, "git nowhere").is_empty());
        assert!(search(&plugins, " ").is_empty());
    }

    #[test]
    fn an_installation_names_its_skills_and_commands() {
        let shown = added(&json!({
            "items": [{"kind": "server", "name": "x", "host": "mcp.example"}],
            "contents": {"skills": [{"name": "a"}, {"name": "b"}], "commands": ["/x:run"]},
        }));
        assert_eq!(shown.len(), 3);
        assert_eq!(shown[0].1, "mcp.example");
        assert_eq!(shown[1].1, "/x:run");
        assert_eq!(shown[2].1, "a、b");
    }

    #[test]
    fn a_tile_has_round_corners_and_room_around_a_small_picture() {
        let png = |side: u32| {
            let mut out = Vec::new();
            let mut encoder = png::Encoder::new(&mut out, side, side);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder
                .write_header()
                .unwrap()
                .write_image_data(&vec![255; (side * side * 4) as usize])
                .unwrap();
            out
        };
        let large = tile(&png(100)).unwrap().to_rgba8().unwrap();
        assert_eq!((large.width(), large.height()), (100, 100));
        assert_eq!(large.as_slice()[0].a, 0);
        assert_eq!(large.as_slice()[50 * 100 + 50].a, 255);
        let small = tile(&png(20)).unwrap().to_rgba8().unwrap();
        assert_eq!(small.width(), 32);
        assert_eq!(small.as_slice()[16].a, 0);
        assert!(tile(b"no picture").is_none());
    }
}
