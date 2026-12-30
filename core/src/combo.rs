//! Combos: several providers' models chosen as one model, and the models
//! turned off one by one (docs/evidence/model-combos.md).
//!
//! A combo is chosen as the model [`Combo`]'s name of the provider
//! [`PROVIDER`]. Its strategy places a thread on one target when its first
//! turn starts; the thread stays there until that target cannot answer.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::llm::Llm;
use crate::settings::{self, Settings};
use crate::store::{store_error, SessionId, Store};
use crate::{Choice, Core, ErrorInfo, ModelInfo};

/// The provider id under which combos are chosen; no provider may have it.
pub const PROVIDER: &str = "combo";

/// The largest weight of a target.
pub const MAX_WEIGHT: u32 = 100;

/// How far back `least-used` counts requests.
const USED_WITHIN_MS: i64 = 7 * 24 * 3_600_000;

/// How long a target that could not answer is passed over when the provider
/// names no time.
pub(crate) const REST_MS: u64 = 60_000;
/// The same after a refused credential or an unpaid account.
pub(crate) const CREDENTIAL_REST_MS: u64 = 10 * 60_000;

/// How a combo places a new thread.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Strategy {
    /// The first target that can answer, in the order written.
    #[default]
    Failover,
    /// In turn, each target as often as its weight says.
    RoundRobin,
    /// By chance, each target as likely as its weight says.
    Random,
    /// The target with the fewest completed requests of the last week.
    LeastUsed,
    /// The target whose provider's usage window resets soonest.
    ResetWindow,
}

/// One target of a combo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub provider: String,
    pub model: String,
    /// Used by `round-robin` and `random`.
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub weight: u32,
}

fn one() -> u32 {
    1
}

fn is_one(weight: &u32) -> bool {
    *weight == 1
}

/// An entry of the settings' `combos`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Combo {
    #[serde(default)]
    pub strategy: Strategy,
    pub targets: Vec<Target>,
}

impl Combo {
    /// Whether the fields are valid; whether the providers exist is for
    /// the caller to check.
    pub(crate) fn check(&self) -> Result<(), String> {
        if self.targets.is_empty() {
            return Err("\"targets\" names no model".into());
        }
        for (index, target) in self.targets.iter().enumerate() {
            if target.model.trim().is_empty() {
                return Err(format!("target {} names no model", index + 1));
            }
            if !(1..=MAX_WEIGHT).contains(&target.weight) {
                return Err(format!(
                    "the weight of {}/{} must be from 1 to {MAX_WEIGHT}",
                    target.provider, target.model
                ));
            }
            if self.targets[..index]
                .iter()
                .any(|other| other.provider == target.provider && other.model == target.model)
            {
                return Err(format!(
                    "{}/{} is given twice",
                    target.provider, target.model
                ));
            }
        }
        Ok(())
    }

    fn holds(&self, placed: &Placed) -> bool {
        self.targets
            .iter()
            .any(|target| target.provider == placed.provider && target.model == placed.model)
    }
}

/// The target a thread is on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Placed {
    pub provider: String,
    pub model: String,
}

/// The targets passed over for now, by provider id and model, with the time
/// each may be asked again.
#[derive(Default)]
pub(crate) struct Rests(Mutex<HashMap<(String, String), u64>>);

impl Rests {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<(String, String), u64>> {
        self.0.lock().unwrap_or_else(|error| error.into_inner())
    }

    pub(crate) fn failed(&self, provider: &str, model: &str, rest_ms: u64) {
        self.lock().insert(
            (provider.to_string(), model.to_string()),
            crate::pool::now_ms().saturating_add(rest_ms),
        );
    }

    pub(crate) fn answered(&self, provider: &str, model: &str) {
        self.lock()
            .remove(&(provider.to_string(), model.to_string()));
    }

    /// Until when the target is passed over; `None` when it may be asked.
    pub(crate) fn until(&self, provider: &str, model: &str) -> Option<u64> {
        self.lock()
            .get(&(provider.to_string(), model.to_string()))
            .copied()
            .filter(|until| *until > crate::pool::now_ms())
    }
}

/// How long a target rests after its provider answered `outcome`, when
/// another target may answer the same request; `None` for a failure any
/// target would share.
pub(crate) fn rest_after(outcome: &crate::pool::Outcome, now: u64) -> Option<u64> {
    use crate::pool::{quota_cooldown, retry_after_ms, Outcome, Refusal};
    let Outcome::Status {
        status,
        retry_after,
        resets,
        refusal,
        ..
    } = outcome
    else {
        return Some(REST_MS);
    };
    match (refusal, status) {
        (Refusal::ModelDenied | Refusal::Account, _) | (_, 401..=403) => Some(CREDENTIAL_REST_MS),
        (_, 429) => Some(quota_cooldown(retry_after.as_deref(), resets, now).0 - now),
        (_, 404 | 408 | 500..=599) => {
            Some(retry_after_ms(retry_after.as_deref(), now).unwrap_or(REST_MS))
        }
        _ => None,
    }
}

/// What the strategies compare, one entry per target.
struct Facts {
    /// The threads among the latest placed on each target.
    recent: Vec<u32>,
    /// The completed requests of the last week.
    used: Vec<u64>,
    /// The soonest reset of the provider's usage windows.
    resets: Vec<Option<u64>>,
    /// A number from 0 to 1 by chance.
    chance: Vec<f64>,
}

/// The targets of `combo` in the order they are tried.
fn order(combo: &Combo, facts: &Facts) -> Vec<usize> {
    let key = |index: usize| -> f64 {
        let weight = f64::from(combo.targets[index].weight);
        match combo.strategy {
            Strategy::Failover => 0.0,
            // Over the latest `total weight - 1` threads this gives each
            // target its share.
            Strategy::RoundRobin => (f64::from(facts.recent[index]) + 1.0) / weight,
            // The first of exponential clocks, each as fast as its weight.
            Strategy::Random => -facts.chance[index].max(f64::MIN_POSITIVE).ln() / weight,
            Strategy::LeastUsed => facts.used[index] as f64,
            Strategy::ResetWindow => facts.resets[index].map_or(f64::INFINITY, |at| at as f64),
        }
    };
    let mut indexes: Vec<usize> = (0..combo.targets.len()).collect();
    indexes.sort_by(|a, b| key(*a).total_cmp(&key(*b)));
    indexes
}

/// The combo a running turn works on: its targets in the order they are
/// tried, the one the turn started on first.
pub struct Run {
    name: String,
    rests: Arc<Rests>,
    targets: Vec<(Placed, Arc<Llm>)>,
    now: usize,
    /// The targets that failed since the last answer.
    failed: Vec<usize>,
}

/// A move of a turn from one target to the next.
pub(crate) struct Move {
    pub event: Value,
    pub to: Placed,
}

impl Run {
    /// The model to ask: the target the turn is on, unless the person chose
    /// another model since the turn started.
    pub(crate) fn model(&self, main: &Arc<Llm>) -> Arc<Llm> {
        if Arc::ptr_eq(main, &self.targets[0].1) {
            self.targets[self.now].1.clone()
        } else {
            main.clone()
        }
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    pub(crate) fn answered(&mut self) {
        self.failed.clear();
    }

    /// Moves to the next target after `asked` failed with `error`; `None`
    /// when the failure is not the target's own or none is left.
    pub(crate) fn next(&mut self, asked: &Arc<Llm>, error: &ErrorInfo) -> Option<Move> {
        error.elsewhere_ms?;
        if !Arc::ptr_eq(asked, &self.targets[self.now].1) {
            return None;
        }
        self.failed.push(self.now);
        let next = (0..self.targets.len()).find(|index| {
            let placed = &self.targets[*index].0;
            !self.failed.contains(index)
                && self.rests.until(&placed.provider, &placed.model).is_none()
        })?;
        let from = self.targets[self.now].0.clone();
        let to = self.targets[next].0.clone();
        self.now = next;
        Some(Move {
            event: json!({
                "combo": self.name,
                "from": from,
                "to": to,
                "error": error.message,
            }),
            to,
        })
    }
}

/// `name` as models are compared across providers: without the maker a
/// router puts before it, in small letters, `.` as `-`.
fn same_name(name: &str) -> String {
    name.rsplit('/')
        .next()
        .unwrap_or(name)
        .to_ascii_lowercase()
        .replace('.', "-")
}

/// A combo name made of the model name `model` that no combo of `taken` has.
fn free_name(model: &str, taken: &BTreeMap<String, Combo>) -> String {
    let base: String = model
        .rsplit('/')
        .next()
        .unwrap_or(model)
        .chars()
        .map(|c| match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '-' | '_' | '.' => c,
            _ => '-',
        })
        .take(60)
        .collect();
    if !taken.contains_key(&base) {
        return base;
    }
    (2..)
        .map(|number| format!("{base}-{number}"))
        .find(|name| !taken.contains_key(name))
        .expect("numbers do not end")
}

/// The models `lists` (provider id, models) have under the same name with
/// two providers or more, as combos that do not exist yet.
fn suggest(lists: &[(String, Vec<String>)], combos: &BTreeMap<String, Combo>) -> Vec<Value> {
    let mut same: BTreeMap<String, Vec<Target>> = BTreeMap::new();
    for (provider, models) in lists {
        for model in models {
            let targets = same.entry(same_name(model)).or_default();
            if targets.iter().all(|target| &target.provider != provider) {
                targets.push(Target {
                    provider: provider.clone(),
                    model: model.clone(),
                    weight: 1,
                });
            }
        }
    }
    same.into_values()
        .filter(|targets| targets.len() > 1)
        .filter(|targets| {
            !combos.values().any(|combo| {
                targets.iter().all(|target| {
                    combo.holds(&Placed {
                        provider: target.provider.clone(),
                        model: target.model.clone(),
                    })
                })
            })
        })
        .map(|targets| {
            let shortest = targets
                .iter()
                .map(|target| target.model.as_str())
                .min_by_key(|model| model.len())
                .unwrap_or_default();
            json!({ "name": free_name(shortest, combos), "targets": targets })
        })
        .collect()
}

/// The targets typed as `provider/model` or `provider/model=weight`,
/// separated by commas or spaces.
pub(crate) fn parse_targets(text: &str) -> Result<Vec<Target>, String> {
    text.split([',', ' '])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let (named, weight) = match part.rsplit_once('=') {
                Some((named, weight)) => (
                    named,
                    weight
                        .parse()
                        .map_err(|_| format!("the weight {weight:?} is not a number"))?,
                ),
                None => (part, 1),
            };
            let (provider, model) = named
                .split_once('/')
                .ok_or_else(|| format!("{named:?} is not provider/model"))?;
            Ok(Target {
                provider: provider.to_string(),
                model: model.to_string(),
                weight,
            })
        })
        .collect()
}

fn invalid(message: impl Into<String>) -> ErrorInfo {
    ErrorInfo::new("invalid_params", message)
}

fn text<'a>(params: &'a Value, name: &str) -> Result<&'a str, ErrorInfo> {
    params[name]
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .ok_or_else(|| invalid(format!("\"{name}\" must be a string")))
}

impl Core {
    /// `choice` on the target `placed`.
    fn on_target(choice: &Choice, placed: &Placed) -> Choice {
        Choice {
            provider: Some(placed.provider.clone()),
            model: Some(placed.model.clone()),
            combo_target: None,
            ..choice.clone()
        }
    }

    fn combo_of<'a>(
        settings: &'a Settings,
        choice: &'a Choice,
    ) -> Result<(&'a str, &'a Combo), ErrorInfo> {
        let name = choice
            .model
            .as_deref()
            .ok_or_else(|| ErrorInfo::new("model_missing", "no combo is chosen: pick one"))?;
        settings
            .combos
            .get(name)
            .map(|combo| (name, combo))
            .ok_or_else(|| {
                ErrorInfo::new("combo_unknown", format!("there is no combo named {name}"))
            })
    }

    /// The model `choice` runs on now: a combo's target its thread is on,
    /// else the first that can be asked. Any other choice is itself.
    pub(crate) fn placed(&self, settings: &Settings, choice: &Choice) -> Result<Choice, ErrorInfo> {
        if choice.provider.as_deref() != Some(PROVIDER) {
            return Ok(choice.clone());
        }
        let (name, combo) = Self::combo_of(settings, choice)?;
        if let Some(placed) = &choice.combo_target {
            let on = Self::on_target(choice, placed);
            if combo.holds(placed) && self.client(settings, &on).is_ok() {
                return Ok(on);
            }
        }
        let indexes: Vec<usize> = (0..combo.targets.len()).collect();
        self.usable_targets(settings, choice, name, combo, &indexes)
            .map(|usable| Self::on_target(choice, &usable[0].0))
    }

    /// The targets of `combo` that a client can be made for, in the order
    /// of `indexes` with the resting ones last; an error when none is left.
    fn usable_targets(
        &self,
        settings: &Settings,
        choice: &Choice,
        name: &str,
        combo: &Combo,
        indexes: &[usize],
    ) -> Result<Vec<(Placed, Arc<Llm>)>, ErrorInfo> {
        let mut ready = Vec::new();
        let mut resting = Vec::new();
        let mut why = Vec::new();
        for target in indexes.iter().map(|index| &combo.targets[*index]) {
            let placed = Placed {
                provider: target.provider.clone(),
                model: target.model.clone(),
            };
            match self.client(settings, &Self::on_target(choice, &placed)) {
                Ok(llm) if self.rests.until(&target.provider, &target.model).is_some() => {
                    resting.push((placed, llm))
                }
                Ok(llm) => ready.push((placed, llm)),
                Err(error) => why.push(error.message),
            }
        }
        ready.extend(resting);
        if ready.is_empty() {
            return Err(ErrorInfo::new(
                "combo_unavailable",
                format!(
                    "no model of the combo {name} can be used: {}",
                    why.join("; ")
                ),
            ));
        }
        Ok(ready)
    }

    /// The targets of the combo `choice` names, in the order its strategy
    /// tries them.
    async fn ordered(
        &self,
        settings: &Settings,
        choice: &Choice,
    ) -> Result<(String, Vec<(Placed, Arc<Llm>)>), ErrorInfo> {
        let (name, combo) = Self::combo_of(settings, choice)?;
        let count = combo.targets.len();
        let mut facts = Facts {
            recent: vec![0; count],
            used: vec![0; count],
            resets: vec![None; count],
            chance: vec![0.5; count],
        };
        match (combo.strategy, &self.store) {
            (Strategy::RoundRobin, Some(store)) => {
                let total: u32 = combo.targets.iter().map(|target| target.weight).sum();
                let latest = store.combo_places(name, total - 1).await?;
                for (count, target) in facts.recent.iter_mut().zip(&combo.targets) {
                    *count = latest
                        .iter()
                        .filter(|(provider, model)| {
                            *provider == target.provider && *model == target.model
                        })
                        .count() as u32;
                }
            }
            (Strategy::LeastUsed, Some(store)) => {
                for (used, target) in facts.used.iter_mut().zip(&combo.targets) {
                    let placed = Placed {
                        provider: target.provider.clone(),
                        model: target.model.clone(),
                    };
                    // A target without a client is left out below.
                    if let Ok(llm) = self.client(settings, &Self::on_target(choice, &placed)) {
                        *used = store
                            .requests_since(&llm.provider_label(), &target.model, USED_WITHIN_MS)
                            .await?;
                    }
                }
            }
            (Strategy::ResetWindow, _) => {
                for (reset, target) in facts.resets.iter_mut().zip(&combo.targets) {
                    *reset = settings.provider(&target.provider).and_then(|provider| {
                        self.pool
                            .next_reset(&settings::account_store(&target.provider, provider.kind))
                    });
                }
            }
            (Strategy::Random, _) => {
                for chance in &mut facts.chance {
                    let mut bytes = [0u8; 4];
                    getrandom::getrandom(&mut bytes)
                        .map_err(|error| ErrorInfo::new("internal", error.to_string()))?;
                    *chance = f64::from(u32::from_le_bytes(bytes)) / f64::from(u32::MAX);
                }
            }
            _ => {}
        }
        let targets = self.usable_targets(settings, choice, name, combo, &order(combo, &facts))?;
        Ok((name.to_string(), targets))
    }

    /// The model a helper of a turn runs on: a combo's strategy places it
    /// anew each turn.
    pub(crate) async fn settled(
        &self,
        settings: &Settings,
        choice: &Choice,
    ) -> Result<Choice, ErrorInfo> {
        if choice.provider.as_deref() != Some(PROVIDER) {
            return Ok(choice.clone());
        }
        let (_, targets) = self.ordered(settings, choice).await?;
        Ok(Self::on_target(choice, &targets[0].0))
    }

    /// Puts `thread`, about to start a turn, on a target when it chose a
    /// combo: it stays on the one it has unless that one rests.
    pub(crate) async fn place_thread(&self, thread: SessionId) -> Result<(), ErrorInfo> {
        let settings = self.settings().await?;
        let choice = Choice::of(&self.thread_choice(thread).await?, &settings.default);
        if choice.provider.as_deref() != Some(PROVIDER) {
            return Ok(());
        }
        let (name, combo) = Self::combo_of(&settings, &choice)?;
        if let Some(placed) = &choice.combo_target {
            if combo.holds(placed)
                && self.rests.until(&placed.provider, &placed.model).is_none()
                && self
                    .client(&settings, &Self::on_target(&choice, placed))
                    .is_ok()
            {
                return Ok(());
            }
        }
        let (_, targets) = self.ordered(&settings, &choice).await?;
        self.store()?
            .place_on_combo(thread, name, &targets[0].0)
            .await
    }

    /// The combo of a turn that chose `choice` and starts on `main`; `None`
    /// for another choice.
    pub(crate) async fn combo_run(
        &self,
        settings: &Settings,
        choice: &Choice,
        main: &Arc<Llm>,
    ) -> Result<Option<Run>, ErrorInfo> {
        if choice.provider.as_deref() != Some(PROVIDER) {
            return Ok(None);
        }
        let (name, mut targets) = self.ordered(settings, choice).await?;
        let Some(first) = targets.iter().position(|(_, llm)| Arc::ptr_eq(llm, main)) else {
            return Ok(None);
        };
        let first = targets.remove(first);
        targets.insert(0, first);
        Ok(Some(Run {
            name,
            rests: Arc::clone(&self.rests),
            targets,
            now: 0,
            failed: Vec::new(),
        }))
    }

    /// The combos as models to choose, each with what all its targets
    /// offer. A provider whose list cannot be read says nothing about its
    /// targets.
    pub(crate) async fn combo_models(
        &self,
        settings: &Settings,
    ) -> Result<Vec<ModelInfo>, ErrorInfo> {
        let mut lists: HashMap<&str, Vec<ModelInfo>> = HashMap::new();
        let targets = settings.combos.values().flat_map(|combo| &combo.targets);
        for target in targets {
            if !lists.contains_key(target.provider.as_str()) {
                let models = Box::pin(self.models(Some(&target.provider), None, true))
                    .await
                    .unwrap_or_default();
                lists.insert(&target.provider, models);
            }
        }
        Ok(settings
            .combos
            .iter()
            .map(|(name, combo)| {
                let mut shown = crate::listed_model(name);
                for info in combo.targets.iter().filter_map(|target| {
                    lists[target.provider.as_str()]
                        .iter()
                        .find(|info| info.id == target.model)
                }) {
                    if let Some(levels) = &info.reasoning_levels {
                        match &mut shown.reasoning_levels {
                            Some(common) => common.retain(|level| levels.contains(level)),
                            common => *common = Some(levels.clone()),
                        }
                    }
                    shown.context_window = [shown.context_window, info.context_window]
                        .into_iter()
                        .flatten()
                        .min();
                }
                shown
            })
            .collect())
    }

    /// `combos/list`: the combos, each target with whether it can be used
    /// and until when it rests.
    pub async fn combos(&self) -> Result<Value, ErrorInfo> {
        let settings = self.settings().await?;
        let combos: Vec<Value> = settings
            .combos
            .iter()
            .map(|(name, combo)| {
                let targets: Vec<Value> = combo
                    .targets
                    .iter()
                    .map(|target| {
                        let choice = Choice {
                            provider: Some(target.provider.clone()),
                            model: Some(target.model.clone()),
                            ..Choice::default()
                        };
                        let problem = self.client(&settings, &choice).err();
                        json!({
                            "provider": target.provider,
                            "model": target.model,
                            "weight": target.weight,
                            "error": problem,
                            "rests_until_ms": self.rests.until(&target.provider, &target.model),
                        })
                    })
                    .collect();
                json!({ "name": name, "strategy": combo.strategy, "targets": targets })
            })
            .collect();
        Ok(json!({ "combos": combos }))
    }

    /// `combos/set {name, strategy?, targets?}`: makes the combo `name`, or
    /// changes the fields given; the combos as they then are.
    pub async fn set_combo(&self, params: &Value) -> Result<Value, ErrorInfo> {
        settings::set_combo(
            &self.writable_settings().await?,
            text(params, "name")?,
            params.get("strategy").filter(|value| !value.is_null()),
            params.get("targets").filter(|value| !value.is_null()),
        )
        .await
        .map_err(invalid)?;
        self.combos().await
    }

    /// `combos/remove {name}`: refused while `default` or a role uses it.
    /// Its threads keep the model they are on.
    pub async fn remove_combo(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let name = text(params, "name")?;
        let combo = settings::remove_combo(&self.writable_settings().await?, name)
            .await
            .map_err(|error| match error {
                settings::RemoveError::Invalid(error) => invalid(error),
                settings::RemoveError::InUse(uses) => ErrorInfo::new(
                    "combo_in_use",
                    format!("the combo is still used by {}", uses.join(", ")),
                ),
            })?;
        if let Some(first) = combo.targets.first() {
            self.store()?.leave_combo(name, first).await?;
        }
        self.combos().await
    }

    /// `combos/suggest`: the models several providers list under the same
    /// name, as combos to make, the providers that were compared and the ones
    /// whose models could not be read. Nothing is changed. Two providers' models of
    /// the same name need not be the same model.
    pub async fn suggest_combos(&self) -> Result<Value, ErrorInfo> {
        let settings = self.settings().await?;
        let mut lists = Vec::new();
        let mut errors = Vec::new();
        // Asked together: one that does not answer holds up none of the others.
        let read = futures_util::future::join_all(
            settings
                .providers
                .iter()
                .flatten()
                .filter(|(_, provider)| !provider.disabled && !provider.hidden)
                .map(|(id, _)| async move { (id, self.models(Some(id), None, false).await) }),
        )
        .await;
        for (id, models) in read {
            match models {
                Ok(models) => lists.push((
                    id.clone(),
                    models.into_iter().map(|model| model.id).collect(),
                )),
                Err(error) => errors.push(json!({ "provider": id, "error": error })),
            }
        }
        let checked: Vec<&String> = lists.iter().map(|(id, _)| id).collect();
        Ok(json!({
            "suggestions": suggest(&lists, &settings.combos),
            "checked": checked,
            "errors": errors,
        }))
    }

    /// Makes the suggested combo of the model `model`.
    pub(crate) async fn merge_same_model(&self, model: &str) -> Result<Value, ErrorInfo> {
        let suggested = self.suggest_combos().await?;
        let wanted = same_name(model);
        let suggestion = suggested["suggestions"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|suggestion| {
                suggestion["targets"][0]["model"]
                    .as_str()
                    .is_some_and(|model| same_name(model) == wanted)
            })
            .ok_or_else(|| {
                invalid(format!(
                    "no two providers list {model}, or a combo has them already"
                ))
            })?;
        self.set_combo(suggestion).await
    }

    /// `models/enabled {provider, model, enabled}`: turns one model of a
    /// provider on or off. A model turned off is not used anywhere.
    pub async fn set_model_enabled(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let enabled = params["enabled"]
            .as_bool()
            .ok_or_else(|| invalid("\"enabled\" must be true or false"))?;
        let provider = settings::set_model_listed(
            &self.writable_settings().await?,
            settings::DISABLED_MODELS,
            text(params, "provider")?,
            text(params, "model")?,
            !enabled,
        )
        .await
        .map_err(invalid)?;
        Ok(json!({ "disabled_models": provider.disabled_models }))
    }

    /// The models of `provider` that are turned off.
    pub async fn disabled_models(&self, provider: &str) -> Result<Vec<String>, ErrorInfo> {
        Ok(self
            .settings()
            .await?
            .provider(provider)
            .map(|provider| provider.disabled_models.clone())
            .unwrap_or_default())
    }
}

impl Store {
    /// The targets of the latest `limit` threads placed on the combo `name`.
    async fn combo_places(
        &self,
        name: &str,
        limit: u32,
    ) -> Result<Vec<(String, String)>, ErrorInfo> {
        let name = name.to_string();
        self.read(std::time::Duration::from_secs(10), move |db| {
            let mut statement = db
                .prepare_cached(
                    "SELECT json_extract(settings, '$.combo_target.provider'),
                            json_extract(settings, '$.combo_target.model')
                     FROM thread_settings
                     WHERE json_extract(settings, '$.provider') = ?1
                       AND json_extract(settings, '$.model') = ?2
                       AND json_extract(settings, '$.combo_target') IS NOT NULL
                     ORDER BY session_id DESC LIMIT ?3",
                )
                .map_err(store_error)?;
            let rows = statement
                .query_map(rusqlite::params![PROVIDER, name, limit], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })
                .map_err(store_error)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(store_error)
        })
        .await
    }

    /// The completed requests of `model` on the provider label `provider`
    /// in the last `within_ms`.
    async fn requests_since(
        &self,
        provider: &str,
        model: &str,
        within_ms: i64,
    ) -> Result<u64, ErrorInfo> {
        let (provider, model) = (provider.to_string(), model.to_string());
        let since = crate::store::now() - within_ms;
        self.read(std::time::Duration::from_secs(10), move |db| {
            db.query_row(
                "SELECT COUNT(*) FROM requests
                 WHERE provider = ?1 AND model = ?2 AND at >= ?3 AND outcome = 'completed'",
                rusqlite::params![provider, model, since],
                |row| row.get::<_, i64>(0),
            )
            .map(|count| count.max(0) as u64)
            .map_err(store_error)
        })
        .await
    }

    /// Gives the threads that chose the combo `name` the model they are on,
    /// or `first` before their first turn.
    async fn leave_combo(&self, name: &str, first: &Target) -> Result<(), ErrorInfo> {
        let (name, provider, model) = (
            name.to_string(),
            first.provider.clone(),
            first.model.clone(),
        );
        self.write(move |db| {
            db.execute(
                "UPDATE thread_settings
                 SET settings = json_remove(json_set(settings,
                     '$.provider', ifnull(json_extract(settings, '$.combo_target.provider'), ?3),
                     '$.model', ifnull(json_extract(settings, '$.combo_target.model'), ?4)),
                     '$.combo_target')
                 WHERE json_extract(settings, '$.provider') = ?1
                   AND json_extract(settings, '$.model') = ?2",
                rusqlite::params![PROVIDER, name, provider, model],
            )
            .map(drop)
            .map_err(store_error)
        })
        .await
    }

    /// Notes that `thread` is on the target `placed` of the combo `name`,
    /// unless it chose another model meanwhile.
    pub(crate) async fn place_on_combo(
        &self,
        thread: SessionId,
        name: &str,
        placed: &Placed,
    ) -> Result<(), ErrorInfo> {
        let name = name.to_string();
        let placed = serde_json::to_string(placed)
            .map_err(|error| ErrorInfo::new("internal", error.to_string()))?;
        self.write(move |db| {
            db.execute(
                "UPDATE thread_settings
                 SET settings = json_set(settings, '$.combo_target', json(?4))
                 WHERE session_id = ?1
                   AND json_extract(settings, '$.provider') = ?2
                   AND json_extract(settings, '$.model') = ?3",
                rusqlite::params![thread.0, PROVIDER, name, placed],
            )
            .map(drop)
            .map_err(store_error)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(provider: &str, model: &str, weight: u32) -> Target {
        Target {
            provider: provider.into(),
            model: model.into(),
            weight,
        }
    }

    fn combo(strategy: Strategy, weights: &[u32]) -> Combo {
        Combo {
            strategy,
            targets: weights
                .iter()
                .enumerate()
                .map(|(index, weight)| target(&format!("p{index}"), "m", *weight))
                .collect(),
        }
    }

    fn facts(count: usize) -> Facts {
        Facts {
            recent: vec![0; count],
            used: vec![0; count],
            resets: vec![None; count],
            chance: vec![0.5; count],
        }
    }

    #[test]
    fn round_robin_gives_each_target_its_share() {
        for weights in [vec![2, 1], vec![1, 1, 1], vec![3, 1, 2], vec![1]] {
            let combo = combo(Strategy::RoundRobin, &weights);
            let window = weights.iter().sum::<u32>() as usize - 1;
            let mut placed: Vec<usize> = Vec::new();
            for _ in 0..(window + 1) * 4 {
                let mut facts = facts(weights.len());
                for index in placed.iter().rev().take(window) {
                    facts.recent[*index] += 1;
                }
                placed.push(order(&combo, &facts)[0]);
            }
            for (index, weight) in weights.iter().enumerate() {
                let count = placed.iter().filter(|chosen| **chosen == index).count();
                assert_eq!(count, *weight as usize * 4, "{weights:?}: {placed:?}");
            }
        }
    }

    #[test]
    fn the_other_strategies_order_the_targets_by_what_they_name() {
        let mut facts = facts(3);
        facts.used = vec![5, 0, 2];
        facts.resets = vec![None, Some(900), Some(400)];
        facts.chance = vec![0.1, 0.9, 0.5];
        let order_by = |strategy| order(&combo(strategy, &[1, 1, 1]), &facts);
        assert_eq!(order_by(Strategy::Failover), [0, 1, 2]);
        assert_eq!(order_by(Strategy::LeastUsed), [1, 2, 0]);
        assert_eq!(order_by(Strategy::ResetWindow), [2, 1, 0]);
        assert_eq!(order_by(Strategy::Random), [1, 2, 0]);
    }

    #[test]
    fn random_draws_by_weight() {
        let combo = combo(Strategy::Random, &[3, 1]);
        let steps = 400;
        let mut first = 0;
        for a in 0..steps {
            for b in 0..steps {
                let mut facts = facts(2);
                facts.chance = vec![
                    (f64::from(a) + 0.5) / f64::from(steps),
                    (f64::from(b) + 0.5) / f64::from(steps),
                ];
                first += u32::from(order(&combo, &facts)[0] == 0);
            }
        }
        let share = f64::from(first) / f64::from(steps * steps);
        assert!((share - 0.75).abs() < 0.01, "{share}");
    }

    #[test]
    fn a_failure_of_the_request_itself_is_not_tried_elsewhere() {
        use crate::pool::{Outcome, Refusal};
        let outcome = |status, retry_after: Option<&str>| Outcome::Status {
            status,
            retry_after: retry_after.map(str::to_string),
            resets: Vec::new(),
            denial: false,
            refusal: Refusal::Plain,
            message: String::new(),
        };
        let rest = |outcome: &Outcome| rest_after(outcome, 1_000);
        assert_eq!(rest(&outcome(400, None)), None);
        assert_eq!(rest(&outcome(413, None)), None);
        assert_eq!(rest(&outcome(401, None)), Some(CREDENTIAL_REST_MS));
        assert_eq!(rest(&outcome(503, None)), Some(REST_MS));
        assert_eq!(rest(&outcome(503, Some("7"))), Some(7_000));
        assert_eq!(rest(&outcome(429, Some("30"))), Some(30_000));
        assert_eq!(rest(&Outcome::Broken(String::new())), Some(REST_MS));
    }

    #[test]
    fn models_of_the_same_name_are_suggested_until_a_combo_has_them() {
        let lists = [
            ("a".to_string(), vec!["gpt-6-luna".into(), "only-a".into()]),
            (
                "b".to_string(),
                vec!["openai/GPT-6-Luna".into(), "claude-haiku-5.5".into()],
            ),
            ("c".to_string(), vec!["claude-haiku-5-5".into()]),
        ];
        let mut combos = BTreeMap::new();
        let suggested = suggest(&lists, &combos);
        assert_eq!(suggested.len(), 2, "{suggested:?}");
        let luna = suggested
            .iter()
            .find(|suggestion| suggestion["name"] == "gpt-6-luna")
            .expect("luna");
        assert_eq!(
            luna["targets"],
            json!([
                {"provider": "a", "model": "gpt-6-luna"},
                {"provider": "b", "model": "openai/GPT-6-Luna"},
            ])
        );
        combos.insert(
            "x".to_string(),
            Combo {
                strategy: Strategy::Failover,
                targets: vec![
                    target("b", "openai/GPT-6-Luna", 1),
                    target("a", "gpt-6-luna", 1),
                ],
            },
        );
        assert_eq!(suggest(&lists, &combos).len(), 1);
        combos.insert("claude-haiku-5.5".into(), Combo::default());
        assert_eq!(free_name("claude-haiku-5.5", &combos), "claude-haiku-5.5-2");
    }

    #[test]
    fn targets_are_typed_with_an_optional_weight() {
        assert_eq!(
            parse_targets("a/m:free=2, b/x/y"),
            Ok(vec![target("a", "m:free", 2), target("b", "x/y", 1)])
        );
        assert!(parse_targets("nothing").is_err());
        assert!(parse_targets("a/m=x").is_err());
    }
}
