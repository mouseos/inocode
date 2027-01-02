//! The settings screen's switches (`flags`) and values (`params`) for
//! behaviour that exists: the colleague, the rule guard, the lessons and
//! notes `recall` reaches, the team screen's events, the comparison with the
//! person's request, and the numbers the
//! colleague's monitor and automatic compaction use. Kept in the top-level
//! `flags` and `params` objects of `settings.json`, holding only what
//! differs from the default; `advisor.model` is `roles.colleague`.
//! Design: docs/evidence/settings-screen.md.

use std::path::Path;

use serde_json::{json, Map, Value};

use crate::{Core, ErrorInfo};

/// The switches, each on when absent.
pub(crate) const FLAGS: [&str; 6] = [
    "advisor.enabled",
    "knowledge.guard",
    "knowledge.enabled",
    "evidence.enabled",
    "metrics.enabled",
    "request.check",
];

/// The colleague's model: kept as `roles.colleague`, not in `params`.
pub(crate) const MODEL: &str = "advisor.model";

/// A whole-number value and the range it may take.
struct Number {
    key: &'static str,
    default: u64,
    min: u64,
    max: u64,
}

const NUMBERS: [Number; 4] = [
    Number {
        key: "advisor.same_failure_k",
        default: crate::turn::REPEAT_WARNING as u64,
        min: 1,
        max: 100,
    },
    Number {
        key: "advisor.repeat_n",
        default: crate::colleague::SAME_CALL as u64,
        min: 1,
        max: 100,
    },
    // Counts the colleague monitor's steps, not turns; the name is the
    // settings screen's.
    Number {
        key: "advisor.no_progress_turns",
        default: crate::colleague::SAME_KIND_STEPS as u64,
        min: 1,
        max: 100,
    },
    // 0: no limit.
    Number {
        key: "compaction.max_consecutive_failures",
        default: 0,
        min: 0,
        max: 100,
    },
];

/// The keys of `params`, in the order they are listed.
pub(crate) fn param_keys() -> Vec<&'static str> {
    std::iter::once(MODEL)
        .chain(NUMBERS.iter().map(|number| number.key))
        .collect()
}

/// The switches and values a turn works with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tuning {
    pub advisor: bool,
    pub guard: bool,
    pub knowledge: bool,
    pub evidence: bool,
    pub metrics: bool,
    /// Whether what a turn did is compared with what the person asked.
    pub request_check: bool,
    pub same_failure_k: u32,
    pub repeat_n: u32,
    pub no_progress_steps: usize,
    /// Failed compactions in a row after which a turn no longer compacts
    /// by itself; 0 for no limit.
    pub compaction_failures: u64,
}

impl Default for Tuning {
    fn default() -> Self {
        Self::from_value(&json!({})).expect("the defaults are valid")
    }
}

/// The object `name` of the file; `None` when absent or `null`.
fn section<'a>(file: &'a Value, name: &str) -> Result<Option<&'a Map<String, Value>>, String> {
    match file.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(section)) => Ok(Some(section)),
        Some(_) => Err(format!("\"{name}\" is not an object")),
    }
}

impl Tuning {
    pub(crate) fn from_value(file: &Value) -> Result<Self, String> {
        let flags = section(file, "flags")?;
        let params = section(file, "params")?;
        for (key, value) in flags.into_iter().flatten() {
            if !FLAGS.contains(&key.as_str()) {
                return Err(format!("unknown flag {key:?}"));
            }
            if !value.is_boolean() {
                return Err(format!("\"flags.{key}\" is not true or false"));
            }
        }
        let mut numbers = [0; NUMBERS.len()];
        for (index, number) in NUMBERS.iter().enumerate() {
            numbers[index] = match params.and_then(|params| params.get(number.key)) {
                None | Some(Value::Null) => number.default,
                Some(value) => in_range(number, value)?,
            };
        }
        if let Some(unknown) = params
            .into_iter()
            .flatten()
            .map(|(key, _)| key)
            .find(|key| !NUMBERS.iter().any(|number| number.key == key.as_str()))
        {
            return Err(format!("unknown param {unknown:?}"));
        }
        let on = |key: &str| {
            flags
                .and_then(|flags| flags.get(key))
                .and_then(Value::as_bool)
                .unwrap_or(true)
        };
        Ok(Self {
            advisor: on("advisor.enabled"),
            guard: on("knowledge.guard"),
            knowledge: on("knowledge.enabled"),
            evidence: on("evidence.enabled"),
            metrics: on("metrics.enabled"),
            request_check: on("request.check"),
            same_failure_k: numbers[0] as u32,
            repeat_n: numbers[1] as u32,
            no_progress_steps: numbers[2] as usize,
            compaction_failures: numbers[3],
        })
    }

    fn flag(&self, key: &str) -> bool {
        match key {
            "advisor.enabled" => self.advisor,
            "knowledge.guard" => self.guard,
            "knowledge.enabled" => self.knowledge,
            "evidence.enabled" => self.evidence,
            "request.check" => self.request_check,
            _ => self.metrics,
        }
    }

    fn number(&self, key: &str) -> u64 {
        match key {
            "advisor.same_failure_k" => self.same_failure_k.into(),
            "advisor.repeat_n" => self.repeat_n.into(),
            "advisor.no_progress_turns" => self.no_progress_steps as u64,
            _ => self.compaction_failures,
        }
    }

    fn flags_view(&self) -> Value {
        let flags: Map<String, Value> = FLAGS
            .iter()
            .map(|key| (key.to_string(), json!(self.flag(key))))
            .collect();
        json!({ "flags": flags })
    }
}

fn in_range(number: &Number, value: &Value) -> Result<u64, String> {
    value
        .as_u64()
        .filter(|value| (number.min..=number.max).contains(value))
        .ok_or_else(|| {
            format!(
                "\"{}\" must be a whole number from {} to {}",
                number.key, number.min, number.max
            )
        })
}

/// Sets `key` of the object `name` to `value`, or removes it for `None`,
/// and gives back what the file then holds.
async fn write(path: &Path, name: &str, key: &str, value: Option<Value>) -> Result<Tuning, String> {
    crate::settings::update(path, |file| {
        let entry = file.entry(name).or_insert_with(|| json!({}));
        if entry.is_null() {
            *entry = json!({});
        }
        let section = entry
            .as_object_mut()
            .ok_or_else(|| format!("\"{name}\" is not an object"))?;
        match value {
            Some(value) => section.insert(key.to_string(), value),
            None => section.remove(key),
        };
        if section.is_empty() {
            file.remove(name);
        }
        Tuning::from_value(&Value::Object(file.clone()))
    })
    .await
}

fn invalid(message: impl Into<String>) -> ErrorInfo {
    ErrorInfo::new("invalid_params", message)
}

impl Core {
    /// The switches and values in the settings file; the defaults for a
    /// core without a store.
    pub(crate) async fn tuning(&self) -> Result<Tuning, ErrorInfo> {
        if self.store.is_none() {
            return Ok(Tuning::default());
        }
        let file = crate::settings::read(&self.settings_path()?)
            .await
            .map_err(|error| ErrorInfo::new("settings_invalid", error))?;
        Tuning::from_value(&file).map_err(|error| ErrorInfo::new("settings_invalid", error))
    }

    /// `flags/read`: `{flags: {key: on}}`.
    pub async fn flags_read(&self) -> Result<Value, ErrorInfo> {
        Ok(self.tuning().await?.flags_view())
    }

    /// `flags/write {key, value}`: turns one switch on or off; the
    /// switches as they then are.
    pub async fn flags_write(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let key = params["key"]
            .as_str()
            .filter(|key| FLAGS.contains(key))
            .ok_or_else(|| invalid(format!("\"key\" must be one of {}", FLAGS.join(", "))))?;
        let on = params["value"]
            .as_bool()
            .ok_or_else(|| invalid("\"value\" must be true or false"))?;
        let path = self.settings_path()?;
        let tuning = write(&path, "flags", key, (!on).then_some(json!(false)))
            .await
            .map_err(invalid)?;
        Ok(tuning.flags_view())
    }

    /// `params/read`: `{params: [{key, kind, value, default}]}`.
    pub async fn params_read(&self) -> Result<Value, ErrorInfo> {
        let tuning = self.tuning().await?;
        let model = self
            .settings()
            .await?
            .roles
            .colleague
            .and_then(|role| role.model)
            .unwrap_or_default();
        let mut params = vec![json!({
            "key": MODEL, "kind": "string", "value": model, "default": "",
        })];
        params.extend(NUMBERS.iter().map(|number| {
            json!({
                "key": number.key, "kind": "int",
                "value": tuning.number(number.key), "default": number.default,
            })
        }));
        Ok(json!({ "params": params }))
    }

    /// `params/write {key, value}`: sets one value, or puts it back to its
    /// default when `value` is `null`; the values as they then are.
    /// `advisor.model` sets the colleague's model (keeping its provider,
    /// else the default provider), and `""` or `null` removes the colleague.
    pub async fn params_write(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let key = params["key"].as_str().unwrap_or_default();
        let value = &params["value"];
        if key == MODEL {
            let colleague = match value {
                Value::Null => Value::Null,
                Value::String(model) if model.trim().is_empty() => Value::Null,
                Value::String(model) => {
                    let settings = self.settings().await?;
                    let mut role = settings.roles.colleague.unwrap_or_default();
                    role.provider = role.provider.or(settings.default.provider);
                    role.model = Some(model.trim().to_string());
                    json!(role)
                }
                _ => return Err(invalid(format!("\"{MODEL}\" must be a string or null"))),
            };
            self.set_settings(&json!({ "roles": { "colleague": colleague } }))
                .await?;
            return self.params_read().await;
        }
        let number = NUMBERS
            .iter()
            .find(|number| number.key == key)
            .ok_or_else(|| {
                invalid(format!(
                    "\"key\" must be one of {}",
                    param_keys().join(", ")
                ))
            })?;
        let stored = match value {
            Value::Null => None,
            value => Some(in_range(number, value).map_err(invalid)?),
        }
        .filter(|value| *value != number.default)
        .map(Value::from);
        write(&self.settings_path()?, "params", key, stored)
            .await
            .map_err(invalid)?;
        self.params_read().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absent_switches_are_on_and_absent_values_their_defaults() {
        let tuning = Tuning::default();
        assert!(tuning.advisor && tuning.guard && tuning.knowledge);
        assert!(tuning.evidence && tuning.metrics);
        assert_eq!(tuning.same_failure_k, crate::turn::REPEAT_WARNING);
        assert_eq!(tuning.repeat_n, crate::colleague::SAME_CALL);
        assert_eq!(tuning.no_progress_steps, crate::colleague::SAME_KIND_STEPS);
        assert_eq!(tuning.compaction_failures, 0);
    }

    #[test]
    fn stored_switches_and_values_are_read_and_bad_ones_refused() {
        let tuning = Tuning::from_value(&json!({
            "flags": {"advisor.enabled": false, "metrics.enabled": true},
            "params": {"advisor.repeat_n": 5, "compaction.max_consecutive_failures": 2},
        }))
        .unwrap();
        assert!(!tuning.advisor && tuning.metrics && tuning.guard);
        assert_eq!((tuning.repeat_n, tuning.compaction_failures), (5, 2));
        for bad in [
            json!({"flags": {"wait.event_driven": false}}),
            json!({"flags": {"advisor.enabled": "no"}}),
            json!({"flags": []}),
            json!({"params": {"advisor.repeat_n": 0}}),
            json!({"params": {"advisor.repeat_n": 101}}),
            json!({"params": {"advisor.repeat_n": 2.5}}),
            json!({"params": {"advisor.model": "x"}}),
            json!({"params": {"team.task_secs": 600}}),
        ] {
            assert!(Tuning::from_value(&bad).is_err(), "{bad}");
        }
    }
}
