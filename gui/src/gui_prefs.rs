//! GUI-only preferences kept next to the version-discovery settings: the colour scheme and the
//! configurable shortcuts (palette, model menu).

use crate::*;
use serde_json::{json, Value};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Shortcut {
    pub key: String,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

impl Shortcut {
    pub(crate) fn label(&self) -> String {
        let mut parts = Vec::new();
        if self.ctrl {
            parts.push("Ctrl".to_string());
        }
        if self.shift {
            parts.push("Shift".to_string());
        }
        if self.alt {
            parts.push("Alt".to_string());
        }
        parts.push(self.key.to_uppercase());
        parts.join("+")
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Prefs {
    /// 0 follow the system, 1 light, 2 dark
    pub scheme: i32,
    pub sidebar_open: bool,
    pub palette: Shortcut,
    pub model: Shortcut,
    /// A message sent while a turn runs is added to that turn instead of waiting for its end.
    pub follow_steer: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs {
            scheme: 0,
            sidebar_open: true,
            palette: Shortcut {
                key: "k".into(),
                ctrl: true,
                shift: false,
                alt: false,
            },
            model: Shortcut {
                key: "m".into(),
                ctrl: true,
                shift: true,
                alt: false,
            },
            follow_steer: false,
        }
    }
}

fn path() -> PathBuf {
    crate::platform::data_dir().join("gui.json")
}

fn shortcut_from(v: &Value, default: Shortcut) -> Shortcut {
    let Some(key) = v
        .get("key")
        .and_then(Value::as_str)
        .filter(|k| !k.is_empty())
    else {
        return default;
    };
    Shortcut {
        key: key.to_string(),
        ctrl: v.get("ctrl").and_then(Value::as_bool).unwrap_or(false),
        shift: v.get("shift").and_then(Value::as_bool).unwrap_or(false),
        alt: v.get("alt").and_then(Value::as_bool).unwrap_or(false),
    }
}

pub(crate) fn load() -> Prefs {
    let d = Prefs::default();
    let Ok(text) = std::fs::read_to_string(path()) else {
        return d;
    };
    let Ok(v) = serde_json::from_str::<Value>(&text) else {
        return d;
    };
    Prefs {
        sidebar_open: v
            .get("sidebarOpen")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        scheme: v
            .get("scheme")
            .and_then(Value::as_i64)
            .map(|n| (n as i32).clamp(0, 2))
            .unwrap_or(0),
        palette: v
            .get("palette")
            .map(|s| shortcut_from(s, d.palette.clone()))
            .unwrap_or(d.palette),
        model: v
            .get("model")
            .map(|s| shortcut_from(s, d.model.clone()))
            .unwrap_or(d.model),
        follow_steer: v
            .get("followSteer")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    }
}

/// The object that holds the last model and folder: the file itself for this machine, and one for
/// each other machine, whose folders and models are its own.
fn of_machine(v: &mut Value) -> &mut Value {
    match crate::hosts::current_id() {
        Some(id) => {
            if !v["machines"].is_object() {
                v["machines"] = json!({});
            }
            if !v["machines"][&id].is_object() {
                v["machines"][&id] = json!({});
            }
            &mut v["machines"][&id]
        }
        None => v,
    }
}

fn load_last(key: &str) -> Option<String> {
    of_machine(&mut read_file())
        .get(key)
        .and_then(Value::as_str)
        .filter(|c| !c.is_empty())
        .map(str::to_string)
}

/// The model chosen last: (id, provider).
pub(crate) fn load_last_model() -> Option<(String, String)> {
    let id = load_last("lastModel")?;
    let provider = load_last("lastModelProvider").unwrap_or_else(|| "openai".to_string());
    Some((id, provider))
}

pub(crate) fn save_last_model(id: &str, provider: &str) {
    let mut v = read_file();
    let machine = of_machine(&mut v);
    machine["lastModel"] = json!(id);
    machine["lastModelProvider"] = json!(provider);
    write_file(&v);
}

/// The working folder that was used last (where a new chat starts after a restart).
pub(crate) fn load_last_cwd() -> Option<String> {
    load_last("lastCwd")
}

pub(crate) fn save_last_cwd(cwd: &str) {
    let mut v = read_file();
    of_machine(&mut v)["lastCwd"] = json!(cwd);
    write_file(&v);
}

/// The machine `id` is no longer among the saved ones.
pub(crate) fn forget_machine(id: &str) {
    let mut v = read_file();
    if let Some(machines) = v.get_mut("machines").and_then(Value::as_object_mut) {
        machines.remove(id);
        write_file(&v);
    }
}

fn read_file() -> Value {
    std::fs::read_to_string(path())
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}))
}

fn write_file(v: &Value) {
    let path = path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, v.to_string());
}

/// The order of the model picker's list: the use it is sorted by (None: the catalog's own order).
/// The language the screen is shown in (`ja`, `en`…, or `system`).
pub(crate) fn load_language() -> Option<String> {
    let text = std::fs::read_to_string(path()).ok()?;
    let v = serde_json::from_str::<Value>(&text).ok()?;
    v.get("language")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub(crate) fn save_language(code: &str) {
    write_key("language", json!(code));
}

pub(crate) fn load_model_sort() -> Option<String> {
    let text = std::fs::read_to_string(path()).ok()?;
    let v = serde_json::from_str::<Value>(&text).ok()?;
    v.get("modelSort")
        .and_then(Value::as_str)
        .filter(|c| !c.is_empty())
        .map(str::to_string)
}

pub(crate) fn save_model_sort(key: Option<&str>) {
    write_key("modelSort", json!(key.unwrap_or("")));
}

/// The models marked with a star in the picker: (provider, id).
pub(crate) fn load_favorites() -> Vec<(String, String)> {
    let Some(v) = std::fs::read_to_string(path())
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
    else {
        return Vec::new();
    };
    v.get("favoriteModels")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|f| {
                    Some((
                        f.get("provider")?.as_str()?.to_string(),
                        f.get("model")?.as_str()?.to_string(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn save_favorites(list: &[(String, String)]) {
    let items: Vec<Value> = list
        .iter()
        .map(|(p, m)| json!({ "provider": p, "model": m }))
        .collect();
    write_key("favoriteModels", json!(items));
}

fn write_key(key: &str, value: Value) {
    let mut v = read_file();
    v[key] = value;
    write_file(&v);
}

pub(crate) fn save(p: &Prefs) {
    let s = |x: &Shortcut| json!({ "key": x.key, "ctrl": x.ctrl, "shift": x.shift, "alt": x.alt });
    // The other keys of the file (last model, folder, the picker's choices) stay.
    let path = path();
    let mut v = std::fs::read_to_string(&path)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    v["scheme"] = json!(p.scheme);
    v["sidebarOpen"] = json!(p.sidebar_open);
    v["palette"] = s(&p.palette);
    v["model"] = s(&p.model);
    v["followSteer"] = json!(p.follow_steer);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, v.to_string());
}

/// Push the preferences into the window's globals.
pub(crate) fn apply(app: &AppWindow, p: &Prefs) {
    app.global::<Theme>().set_scheme(p.scheme);
    app.set_kept_sidebar(p.sidebar_open);
    app.set_sidebar_open(p.sidebar_open && !app.get_compact());
    let s = app.global::<ShortcutState>();
    s.set_palette_key(p.palette.key.as_str().into());
    s.set_palette_ctrl(p.palette.ctrl);
    s.set_palette_shift(p.palette.shift);
    s.set_palette_alt(p.palette.alt);
    s.set_model_key(p.model.key.as_str().into());
    s.set_model_ctrl(p.model.ctrl);
    s.set_model_shift(p.model.shift);
    s.set_model_alt(p.model.alt);
    crate::prompts::set_follow_steer(p.follow_steer);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcut_label() {
        let p = Prefs::default();
        assert_eq!(p.palette.label(), "Ctrl+K");
        assert_eq!(p.model.label(), "Ctrl+Shift+M");
    }
}
