//! What the model picker tells about a model besides its name: how it ranks in the benchmarks of
//! a use (coding, reasoning, ...), and its price (the list price, a price the user set, or what
//! was measured; never mixed). Contract: inocode/models/enrich (ref/docs/16, "追加 10").
//! Benchmark data is shown with the attribution the sources ask for.

use crate::state::*;
use crate::view::refresh_pickers;
use crate::*;
use serde_json::{json, Value};
use std::collections::HashMap;

thread_local! {
    static HANDLE: RefCell<Option<Rc<client::Handle>>> = const { RefCell::new(None) };
    /// The models the last request was made for (a new request only when they change).
    static ASKED: RefCell<Vec<(String, String)>> = const { RefCell::new(Vec::new()) };
}

pub(crate) fn register(handle: &Rc<client::Handle>) {
    HANDLE.with(|c| *c.borrow_mut() = Some(handle.clone()));
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Score {
    pub(crate) use_: String,
    pub(crate) value: f64,
    pub(crate) unit: String,
    pub(crate) metric: String,
    pub(crate) rank: i64,
    pub(crate) n: i64,
}

/// What is known of one model.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Enrich {
    pub(crate) scores: Vec<Score>,
    /// "参考 $10 / $50", "設定 …" or "実測 …"; empty when no price is known.
    pub(crate) price_text: String,
    /// The output price in USD per million tokens, to put the cheap first.
    pub(crate) price_out: Option<f64>,
    /// The price as the picker and the table show it: "$10 / $50", "無料", "Theos 3 / 回".
    pub(crate) price_plain: String,
    /// The context window in tokens, when the server knows it.
    pub(crate) ctx: Option<i64>,
    /// Tokens per second, and whether it was measured by this app (else it is a benchmark's value).
    pub(crate) speed: Option<(f64, bool)>,
    /// `price.billing`: "api", "plan_included", "theos", "free" (empty when not said).
    pub(crate) billing: String,
    /// The Theos one request costs (DeepAI), when it is said and not free.
    pub(crate) theos: Option<String>,
    /// The badge the provider's model list gives the model (Claude's CVP state); empty when none.
    pub(crate) badge: String,
}

/// The orders of the picker's 「並び」 menu: (the use the list is sorted by, label). None keeps the
/// catalog's own order; "price" puts the cheap first.
pub(crate) const SORTS: [(Option<&str>, &str); 7] = [
    (None, crate::i18n::mark("おすすめ")),
    (Some("price"), crate::i18n::mark("安い順")),
    (Some("general"), crate::i18n::mark("総合順位")),
    (Some("coding"), crate::i18n::mark("コーディング")),
    (Some("agentic"), crate::i18n::mark("エージェント")),
    (Some("reasoning"), crate::i18n::mark("推論")),
    (Some("speed"), crate::i18n::mark("速さ")),
];

/// The place of a use in [`SORTS`] (0 for one that is not there).
pub(crate) fn sort_index(use_: Option<&str>) -> usize {
    SORTS.iter().position(|s| s.0 == use_).unwrap_or(0)
}

fn money(v: f64) -> String {
    let s = format!("{v:.3}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

fn amount(p: &Value, key: &str) -> Option<f64> {
    p.get(key).and_then(Value::as_f64)
}

/// The price line: the user's own price first, then what was measured, then the list price.
fn price_of(price: &Value) -> (String, Option<f64>) {
    let line = |label: &str, p: &Value, suffix: &str| -> Option<(String, Option<f64>)> {
        let (i, o) = (amount(p, "input"), amount(p, "output"));
        if i.is_none() && o.is_none() {
            return None;
        }
        let parts: Vec<String> = [i, o]
            .iter()
            .flatten()
            .map(|v| format!("${}", money(*v)))
            .collect();
        Some((format!("{label} {}{suffix}", parts.join(" / ")), o.or(i)))
    };
    if let Some(r) = price
        .get("userOverride")
        .filter(|v| v.is_object())
        .and_then(|p| line("設定", p, ""))
    {
        return r;
    }
    if let Some(m) = price.get("measured").filter(|v| v.is_object()) {
        let upper = m
            .get("upperBound")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if let Some(r) = line("実測", m, if upper { "(上限)" } else { "" }) {
            return r;
        }
    }
    if let Some(r) = price
        .get("reference")
        .filter(|v| v.get("kind").and_then(Value::as_str) == Some("per_token_list"))
    {
        if let Some(x) = line("参考", r, "") {
            return x;
        }
    }
    (String::new(), None)
}

type Parsed = (HashMap<(String, String), Enrich>, Vec<String>, Vec<String>);

/// The enrich reply as what the picker keeps: per model, and the attributions to show.
pub(crate) fn parse(v: &Value) -> Parsed {
    let mut out = HashMap::new();
    for m in v
        .get("models")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
    {
        let key = (
            m.get("provider")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            m.get("modelId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        );
        let scores = m
            .get("scores")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|s| {
                        Some(Score {
                            use_: s.get("use")?.as_str()?.to_string(),
                            value: s.get("value")?.as_f64()?,
                            unit: s
                                .get("unit")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                            metric: s
                                .get("metric")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                            rank: s.get("rank").and_then(Value::as_i64).unwrap_or(0),
                            n: s.get("nModelsInMetric")
                                .and_then(Value::as_i64)
                                .unwrap_or(0),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let (mut price_text, mut price_out) = m.get("price").map(price_of).unwrap_or_default();
        let mut theos = None;
        // DeepAI (Theos) and free models: only "free" or the Theos a request costs. A list price or a
        // measured $ is for the models that are paid per token, so it is not shown for these.
        let billing = m
            .pointer("/price/billing")
            .and_then(Value::as_str)
            .unwrap_or("");
        if let Some(t) = m.get("theos").filter(|t| t.is_object()) {
            price_text = if t.get("isFree").and_then(Value::as_bool).unwrap_or(false) {
                "無料".to_string()
            } else {
                match t.get("theosPerRequest").and_then(Value::as_str) {
                    Some(n) => {
                        theos = Some(n.to_string());
                        format!("Theos {n} / 回")
                    }
                    None => "Theos 消費".to_string(),
                }
            };
            price_out = None;
        } else if billing == "free" {
            price_text = "無料".to_string();
            price_out = None;
        } else if billing == "theos" {
            price_text = "Theos 消費".to_string();
            price_out = None;
        }
        let price_plain = ["参考 ", "設定 ", "実測 "]
            .iter()
            .find_map(|label| price_text.strip_prefix(label))
            .unwrap_or(&price_text)
            .trim_end_matches("(上限)")
            .to_string();
        let ctx = m
            .get("contextWindow")
            .and_then(Value::as_i64)
            .filter(|c| *c > 0);
        let speed = m
            .pointer("/speed/tokensPerSecond")
            .and_then(Value::as_f64)
            .map(|v| {
                (
                    v,
                    m.pointer("/speed/source").and_then(Value::as_str) == Some("inocode_measured"),
                )
            });
        out.insert(
            key,
            Enrich {
                scores,
                price_text,
                price_out,
                price_plain,
                ctx,
                speed,
                billing: billing.to_string(),
                theos,
                badge: m
                    .pointer("/badge/message")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            },
        );
    }
    let credits = v
        .get("sources")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|s| s.get("attribution").and_then(Value::as_str))
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    // The uses that have a metric.
    let uses = v
        .get("useMap")
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter(|(_, l)| l.as_array().map(|a| !a.is_empty()).unwrap_or(false))
                .map(|(k, _)| k.clone())
                .collect()
        })
        .unwrap_or_default();
    (out, credits, uses)
}

/// The name of a model without what differs between providers' spellings (case, "." or "-").
fn base_name(id: &str) -> String {
    id.to_lowercase().replace('.', "-")
}

/// The scores of a model: its own, else those of the same base model through another provider (the
/// ranking is of the model, not of the provider it runs on). The price stays the provider's own.
pub(crate) fn scores_of<'a>(st: &'a State, m: &ModelInfo) -> &'a [Score] {
    if let Some(e) = st.enrich.get(&(m.provider.clone(), m.id.clone())) {
        if !e.scores.is_empty() {
            return &e.scores;
        }
    }
    let name = base_name(&m.id);
    let mut keys: Vec<&(String, String)> = st
        .enrich
        .keys()
        .filter(|k| base_name(&k.1) == name)
        .collect();
    keys.sort();
    keys.iter()
        .map(|k| &st.enrich[*k].scores)
        .find(|s| !s.is_empty())
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

/// The best rank of a model in a use (lower is better), None when it was not measured.
#[cfg(test)]
pub(crate) fn rank_in(e: &Enrich, use_: &str) -> Option<i64> {
    e.scores
        .iter()
        .filter(|s| s.use_ == use_ && s.rank > 0)
        .map(|s| s.rank)
        .min()
}

/// The order key of a model for the use that is chosen: the best first, the unknown last. By price:
/// the free first, then the output price in USD, then the Theos a request costs (not comparable to
/// a dollar price, so after all of them).
pub(crate) fn order_key(st: &State, m: &ModelInfo) -> f64 {
    let Some(use_) = st.use_filter.as_deref() else {
        return 0.0;
    };
    let e = st.enrich.get(&(m.provider.clone(), m.id.clone()));
    let key = if use_ == "price" {
        e.and_then(price_key)
    } else {
        rank_of(st, m, use_).map(|r| r as f64)
    };
    key.unwrap_or(f64::MAX)
}

fn price_key(e: &Enrich) -> Option<f64> {
    if e.price_plain == "無料" {
        return Some(0.0);
    }
    if let Some(n) = &e.theos {
        return n.parse::<f64>().ok().map(|n| 1e9 + n);
    }
    e.price_out
}

/// The best rank of a model in a use, its own or that of the same model through another provider.
fn rank_of(st: &State, m: &ModelInfo, use_: &str) -> Option<i64> {
    scores_of(st, m)
        .iter()
        .filter(|s| s.use_ == use_ && s.rank > 0)
        .map(|s| s.rank)
        .min()
}

/// The price at the right edge of a model's row: "$5/$25", "無料", "3 Theos/回", "サブスク内", or
/// "—" when it is not known.
pub(crate) fn price_label(e: Option<&Enrich>) -> String {
    let Some(e) = e else {
        return "—".to_string();
    };
    if e.price_plain == "無料" {
        crate::i18n::tr("無料")
    } else if let Some(n) = &e.theos {
        crate::i18n::trf("{} Theos/回", &[n])
    } else if e.billing == "plan_included" {
        crate::i18n::tr("サブスク内")
    } else if e.price_plain.starts_with('$') {
        e.price_plain.replace(" / ", "/")
    } else {
        "—".to_string()
    }
}

/// The rank at the right edge of a model's row: in the use the list is sorted by, else the overall
/// one ("総合 4位"); "—" when it was not measured.
pub(crate) fn rank_label(st: &State, m: &ModelInfo) -> String {
    let use_ = match st.use_filter.as_deref() {
        None | Some("price") => "general",
        Some(u) => u,
    };
    let word = match use_ {
        "general" => crate::i18n::tr("総合"),
        "coding" => crate::i18n::tr("コーディング"),
        "agentic" => crate::i18n::tr("エージェント"),
        "reasoning" => crate::i18n::tr("推論"),
        "speed" => crate::i18n::tr("速さ"),
        other => other.to_string(),
    };
    match rank_of(st, m, use_) {
        Some(r) => crate::i18n::trf("{} {}位", &[&word, &r]),
        None => "—".to_string(),
    }
}

/// Ask for what is known of the models of the picker (when they changed).
pub(crate) fn request() {
    let models: Vec<(String, String)> = STATE.with(|s| {
        let st = s.borrow();
        visible_models(&st)
            .iter()
            .map(|m| (m.provider.clone(), m.id.clone()))
            .collect()
    });
    if models.is_empty() || ASKED.with(|a| *a.borrow() == models) {
        return;
    }
    let list: Vec<Value> = models
        .iter()
        .map(|(p, m)| json!({ "provider": p, "modelId": m }))
        .collect();
    ASKED.with(|a| *a.borrow_mut() = models);
    if let Some(h) = HANDLE.with(|c| c.borrow().clone()) {
        h.send(Command::Rpc {
            tag: "model.enrich".into(),
            method: "inocode/models/enrich".into(),
            params: json!({ "models": list }),
        });
    }
}

pub(crate) fn on_rpc(app: &AppWindow, tag: &str, result: &Result<Value, String>) {
    if tag != "model.enrich" {
        return;
    }
    // INOCODE_GUI_RPC_LOG=<file>: what the server answered.
    if let Ok(path) = std::env::var("INOCODE_GUI_RPC_LOG") {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(
                f,
                "enrich reply {}",
                match result {
                    Ok(v) => v.to_string().chars().take(2500).collect::<String>(),
                    Err(e) => format!("error {e}"),
                }
            );
        }
    }
    // A server that does not know the call: the picker stays as it is.
    let Ok(v) = result else { return };
    let (map, credits, _) = parse(v);
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        st.enrich = map;
        st.enrich_credits = credits;
        refresh_pickers(app, &st);
    });
    crate::accounts_page::on_enrich(app);
    crate::compare::refresh_if_open(app);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_price_of_the_user_goes_before_the_list_price() {
        let p = json!({
            "reference": { "kind": "per_token_list", "input": 10.0, "output": 50.0 },
            "userOverride": { "input": 7.0, "output": 33.0 },
            "billing": "plan_included"
        });
        assert_eq!(price_of(&p), ("設定 $7 / $33".to_string(), Some(33.0)));
        let q = json!({ "reference": { "kind": "per_token_list", "input": 0.1, "output": 0.075 } });
        assert_eq!(price_of(&q).0, "参考 $0.1 / $0.075");
        let unknown = json!({ "reference": { "kind": "unknown", "reason": "not_listed" } });
        assert_eq!(price_of(&unknown), (String::new(), None));
    }

    #[test]
    fn a_free_or_theos_model_shows_no_dollar_price() {
        let v = json!({ "models": [
            { "provider": "deepai", "modelId": "a", "scores": [],
              "theos": { "isFree": true },
              "price": { "reference": { "kind": "per_token_list", "input": 1.0, "output": 2.0 }, "measured": { "input": 1.0, "output": 2.0, "upperBound": false }, "billing": "theos" } },
            { "provider": "deepai", "modelId": "b", "scores": [],
              "theos": { "isFree": false, "theosPerRequest": "3" },
              "price": { "reference": { "kind": "per_token_list", "input": 1.0, "output": 2.0 }, "billing": "theos" } },
            { "provider": "x", "modelId": "c", "scores": [],
              "price": { "reference": { "kind": "per_token_list", "input": 1.0, "output": 2.0 }, "billing": "free" } } ] });
        let (map, _, _) = parse(&v);
        let get = |p: &str, m: &str| map[&(p.to_string(), m.to_string())].clone();
        assert_eq!(
            (
                get("deepai", "a").price_text.as_str(),
                get("deepai", "a").price_out
            ),
            ("無料", None)
        );
        assert_eq!(
            (
                get("deepai", "b").price_text.as_str(),
                get("deepai", "b").price_out
            ),
            ("Theos 3 / 回", None)
        );
        assert_eq!(
            (get("x", "c").price_text.as_str(), get("x", "c").price_out),
            ("無料", None)
        );
    }

    #[test]
    fn unmeasured_has_no_scores_and_the_rank_is_the_best_of_a_use() {
        let v = json!({ "models": [
            { "provider": "openai", "modelId": "a", "scores": [
                { "use": "coding", "metric": "m1", "value": 0.8, "unit": "ratio", "nModelsInMetric": 30, "rank": 4 },
                { "use": "coding", "metric": "m2", "value": 70.0, "unit": "points", "nModelsInMetric": 20, "rank": 2 } ],
              "price": { "reference": { "kind": "unknown" }, "billing": "unknown" } },
            { "provider": "openai", "modelId": "b", "scores": [], "price": { "reference": { "kind": "unknown" }, "billing": "unknown" } } ],
            "sources": [ { "name": "x", "attribution": "A" }, { "name": "y" } ],
            "useMap": { "coding": ["m1"], "long_context": [] } });
        let (map, credits, uses) = parse(&v);
        let a = &map[&("openai".to_string(), "a".to_string())];
        assert_eq!(rank_in(a, "coding"), Some(2));
        assert_eq!(
            rank_in(&map[&("openai".to_string(), "b".to_string())], "coding"),
            None
        );
        assert_eq!(credits, vec!["A".to_string()]);
        assert_eq!(uses, vec!["coding".to_string()]);
    }

    fn model(provider: &str, id: &str) -> ModelInfo {
        ModelInfo {
            id: id.into(),
            provider: provider.into(),
            name: id.into(),
            description: String::new(),
            efforts: Vec::new(),
            default_effort: String::new(),
            hidden: false,
            is_default: false,
            programs: Vec::new(),
            service_tiers: Vec::new(),
            default_service_tier: None,
            min_version: None,
        }
    }

    fn catalog() -> Value {
        json!({ "models": [
            { "provider": "x", "modelId": "paid", "billing": "api",
              "scores": [ { "use": "general", "metric": "aa", "value": 50.0, "rank": 2, "nModelsInMetric": 9 } ],
              "price": { "reference": { "kind": "per_token_list", "input": 5.0, "output": 25.0 }, "billing": "api" } },
            { "provider": "x", "modelId": "free", "scores": [ { "use": "general", "metric": "aa", "value": 60.0, "rank": 1, "nModelsInMetric": 9 } ],
              "price": { "billing": "free" } },
            { "provider": "x", "modelId": "theos", "scores": [], "theos": { "isFree": false, "theosPerRequest": "3" },
              "price": { "billing": "theos" } },
            { "provider": "x", "modelId": "sub", "scores": [],
              "price": { "reference": { "kind": "per_token_list", "input": 1.0, "output": 2.0 }, "billing": "plan_included" } } ] })
    }

    fn order(st: &State) -> Vec<String> {
        shown_models(st)
            .iter()
            .filter_map(|it| match it {
                Item::Model(m) => Some(m.id.clone()),
                Item::More(_) => None,
            })
            .collect()
    }

    #[test]
    fn the_price_labels_of_the_rows() {
        let (map, _, _) = parse(&catalog());
        let label = |id: &str| price_label(map.get(&("x".to_string(), id.to_string())));
        assert_eq!(label("paid"), "$5/$25");
        assert_eq!(label("free"), "無料");
        assert_eq!(label("theos"), "3 Theos/回");
        assert_eq!(label("sub"), "サブスク内");
        assert_eq!(label("not-in-the-catalog"), "—");
    }

    #[test]
    fn a_chosen_order_puts_the_unknown_last() {
        let mut st = State {
            models: ["unknown", "theos", "paid", "sub", "free"]
                .iter()
                .map(|id| model("x", id))
                .collect(),
            ..Default::default()
        };
        st.enrich = parse(&catalog()).0;
        st.rail = "x".into();
        assert_eq!(order(&st), ["unknown", "theos", "paid", "sub", "free"]);
        st.use_filter = Some("price".into());
        assert_eq!(order(&st), ["free", "sub", "paid", "theos", "unknown"]);
        st.use_filter = Some("general".into());
        assert_eq!(&order(&st)[..2], ["free", "paid"]);
        assert_eq!(rank_label(&st, &st.models[2]), "総合 2位");
        assert_eq!(rank_label(&st, &st.models[0]), "—");
        st.use_filter = Some("coding".into());
        assert_eq!(rank_label(&st, &st.models[2]), "—");
    }
}

/// The window works with another machine now: what the one before said is dropped.
pub(crate) fn machine_changed() {
    ASKED.with(|a| a.borrow_mut().clear());
}
