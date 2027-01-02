//! `settings.json` beside the database: the one place for configuration
//! (docs/evidence/account-pool.md). Each section has its own reader; the
//! file is written whole, through a temporary file renamed over it, so a
//! crash never leaves half a file, and every write bumps [`written`] so a
//! running turn sees the change.
//!
//! Secrets are not kept here: a provider that needs a static API key finds
//! it in the credential store under [`api_key_name`].

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::combo::Combo;
use crate::oauth::AuthKind;
use crate::reasoning::{Effort, Summary};
use crate::ProviderKind;

static WRITTEN: AtomicU64 = AtomicU64::new(0);

/// Held from the read to the rename of every write of this process, so two
/// edits made at once cannot both start from the same file.
static WRITING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The settings files this process read or wrote (a server has one), whose
/// times of change [`written`] includes; the oldest go past [`WATCHED_MAX`].
static WATCHED: std::sync::Mutex<Vec<std::path::PathBuf>> = std::sync::Mutex::new(Vec::new());
const WATCHED_MAX: usize = 64;

/// How long a write waits for another process's write of the same file.
const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// A stamp that changes whenever the settings are written, by this process
/// or by another one (a command line `login` or `key set` beside a running
/// server): compared with an earlier stamp, it tells whether to read them
/// again.
pub(crate) fn written() -> u64 {
    let watched = WATCHED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let modified = watched.iter().fold(0u64, |stamp, path| {
        let nanos = std::fs::metadata(path)
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |since| since.as_nanos() as u64);
        stamp.rotate_left(13) ^ nanos
    });
    WRITTEN
        .load(Ordering::SeqCst)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ modified
}

fn watch(path: &Path) {
    let mut watched = WATCHED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !watched.iter().any(|kept| kept == path) {
        if watched.len() >= WATCHED_MAX {
            watched.remove(0);
        }
        watched.push(path.to_path_buf());
    }
}

/// Holds the lock that orders the writes of `path` across processes.
async fn lock_across_processes(path: &Path) -> Result<std::fs::File, String> {
    let lock = crate::secrets::open_lock_file(&crate::secrets::sibling(path, ".lock"))?;
    let deadline = tokio::time::Instant::now() + LOCK_WAIT;
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(lock),
            Err(std::fs::TryLockError::WouldBlock) if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(format!(
                    "another program kept {} locked for {} seconds",
                    path.display(),
                    LOCK_WAIT.as_secs()
                ))
            }
            Err(std::fs::TryLockError::Error(error)) => {
                return Err(format!("cannot lock {}: {error}", path.display()))
            }
        }
    }
}

/// The whole file as JSON; an empty object when it is missing.
pub(crate) async fn read(path: &Path) -> Result<Value, String> {
    watch(path);
    match tokio::fs::read_to_string(path).await {
        Ok(text) => parse(&text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
        Err(error) => Err(error.to_string()),
    }
}

/// [`read`] for callers outside a runtime, such as the server's start.
pub fn read_blocking(path: &Path) -> Result<Value, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => parse(&text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
        Err(error) => Err(error.to_string()),
    }
}

fn parse(text: &str) -> Result<Value, String> {
    let value: Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
    if !value.is_object() {
        return Err("the settings file is not an object".into());
    }
    Ok(value)
}

/// Applies `edit` to the file at `path` and writes the result, keeping the
/// sections `edit` does not touch as they are. Nothing is written when
/// `edit` fails.
pub(crate) async fn update<T>(
    path: &Path,
    edit: impl FnOnce(&mut Map<String, Value>) -> Result<T, String>,
) -> Result<T, String> {
    let _writing = WRITING.lock().await;
    if let Some(folder) = path.parent() {
        tokio::fs::create_dir_all(folder)
            .await
            .map_err(|error| error.to_string())?;
    }
    let _locked = lock_across_processes(path).await?;
    let mut value = read(path).await?;
    let file = value.as_object_mut().expect("read gives an object");
    let result = edit(file)?;
    let text = serde_json::to_string_pretty(&value).map_err(|error| error.to_string())?;
    if let Some(folder) = path.parent() {
        tokio::fs::create_dir_all(folder)
            .await
            .map_err(|error| error.to_string())?;
    }
    // Named after the process, so a command line tool writing beside a
    // running server does not write into the server's temporary file.
    let temporary = path.with_extension(format!("json.{}.tmp", std::process::id()));
    tokio::fs::write(&temporary, text)
        .await
        .map_err(|error| error.to_string())?;
    tokio::fs::rename(&temporary, path)
        .await
        .map_err(|error| error.to_string())?;
    WRITTEN.fetch_add(1, Ordering::SeqCst);
    Ok(result)
}

/// The kinds of provider: the API format, how requests are authenticated,
/// and the endpoint and model used when the settings name none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Kind {
    #[serde(rename = "openai")]
    OpenAi,
    #[serde(rename = "anthropic")]
    Anthropic,
    #[serde(rename = "responses")]
    Responses,
    #[serde(rename = "claude-oauth")]
    ClaudeOauth,
    #[serde(rename = "gpt-oauth")]
    GptOauth,
    #[serde(rename = "muse-code")]
    MuseCode,
    #[serde(rename = "deepai")]
    DeepAi,
}

impl Kind {
    pub const ALL: [Kind; 7] = [
        Kind::OpenAi,
        Kind::Anthropic,
        Kind::Responses,
        Kind::ClaudeOauth,
        Kind::GptOauth,
        Kind::MuseCode,
        Kind::DeepAi,
    ];

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|kind| kind.name().eq_ignore_ascii_case(name.trim()))
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::Anthropic => "anthropic",
            Self::Responses => "responses",
            Self::ClaudeOauth => "claude-oauth",
            Self::GptOauth => "gpt-oauth",
            Self::MuseCode => "muse-code",
            Self::DeepAi => "deepai",
        }
    }

    pub fn auth(self) -> AuthKind {
        match self {
            Self::OpenAi | Self::Anthropic | Self::Responses => AuthKind::ApiKey,
            Self::ClaudeOauth => AuthKind::ClaudeOauth,
            Self::GptOauth => AuthKind::GptOauth,
            Self::MuseCode => AuthKind::MuseSubscription,
            Self::DeepAi => AuthKind::DeepAi,
        }
    }

    /// Whether the provider's key is one the person stores with
    /// `inocode-server key set`, rather than a sign-in.
    pub fn uses_api_key(self) -> bool {
        self.auth() == AuthKind::ApiKey
    }

    /// The API format. DeepAI chooses it per model from the account catalog.
    pub fn format(self) -> ProviderKind {
        match self {
            Self::OpenAi | Self::DeepAi => ProviderKind::OpenAi,
            Self::Anthropic | Self::ClaudeOauth => ProviderKind::Anthropic,
            Self::Responses | Self::GptOauth | Self::MuseCode => ProviderKind::Responses,
        }
    }

    /// Values follow the reference registry
    /// (docs/evidence/oauth-providers.md); the static-key kinds keep the
    /// Logfare endpoint the server always defaulted to.
    pub fn default_base_url(self) -> &'static str {
        match self {
            Self::OpenAi | Self::Anthropic | Self::Responses => crate::DEFAULT_BASE_URL,
            Self::ClaudeOauth => "https://api.anthropic.com",
            Self::GptOauth => "https://chatgpt.com/backend-api/codex",
            Self::MuseCode => "https://api.meta.ai/v1",
            Self::DeepAi => crate::deepai::DEEPAI_BASE,
        }
    }
}

/// The credential store entry holding the API key of the provider `id`.
pub fn api_key_name(id: &str) -> String {
    format!("api-key/{id}")
}

/// The credential store's provider name of the accounts of the provider
/// `id`: its own key entry for a static-key kind, else its sign-in kind's.
pub fn account_store(id: &str, kind: Kind) -> String {
    if kind.uses_api_key() {
        api_key_name(id)
    } else {
        kind.auth().store_name().to_string()
    }
}

/// The thinking depth and summary a provider's models get unless the
/// conversation chooses.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReasoningDefault {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

impl ReasoningDefault {
    fn is_empty(&self) -> bool {
        self.effort.is_none() && self.summary.is_none()
    }
}

/// Translation of what is sent, for models that only speak `model_language`
/// (docs/evidence/translation.md).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutgoingTranslation {
    #[serde(default)]
    pub outgoing: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_language: Option<String>,
}

/// One entry of `providers`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Provider {
    pub kind: Kind,
    /// The kind's endpoint when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// The kind's model when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    /// The models offered; fetched from the provider when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub models: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "ReasoningDefault::is_empty")]
    pub reasoning: ReasoningDefault,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub translation: Option<OutgoingTranslation>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub disabled: bool,
    /// Left out of the model lists shown for choosing; still usable.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hidden: bool,
    /// Models of this provider left out of those lists; still usable.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hidden_models: Vec<String>,
    /// Models of this provider that are turned off: not listed, and not used
    /// by a thread, a role or a combo (docs/evidence/model-combos.md).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disabled_models: Vec<String>,
    /// The `client_version` the ChatGPT models endpoint is asked as.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_version: Option<String>,
    /// The stored account of a sign-in kind its requests prefer while it
    /// can serve them; without it, the pool chooses
    /// (docs/evidence/account-pool.md).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_account: Option<String>,
    /// How requests choose among the kind's accounts; the defaults when
    /// absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool: Option<PoolConfig>,
}

impl Provider {
    /// A provider an inocode plugin serves at `base_url` on this machine.
    pub(crate) fn plugin(base_url: String) -> Self {
        Self {
            kind: Kind::Responses,
            base_url: Some(base_url),
            default_model: None,
            models: None,
            reasoning: ReasoningDefault::default(),
            translation: None,
            disabled: false,
            hidden: false,
            hidden_models: Vec::new(),
            disabled_models: Vec::new(),
            client_version: None,
            active_account: None,
            pool: None,
        }
    }
}

/// The `pool` of a sign-in provider. An absent field takes the default of
/// [`crate::pool::Rules`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PoolConfig {
    /// `quota`, `round-robin`, `fill-first` or `reset-first`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strategy: Option<String>,
    /// New conversations placed on one account in a row under
    /// `round-robin`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sticky_limit: Option<u32>,
    /// Usage percent from which the pool moves to another account; 0 never
    /// moves on usage alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_switch_threshold: Option<u32>,
    /// Failures in a row that make the pool leave an account; 0 never
    /// leaves on failures alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failover_threshold: Option<u32>,
    /// Whether a conversation keeps its account, for the provider's prompt
    /// cache, until that account is spent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_affinity: Option<bool>,
    /// Plans, as the provider names them in any case, whose accounts the
    /// pool does not choose by itself; `active_account` may still name one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excluded_plans: Option<Vec<String>>,
    /// Whether a new conversation goes first to an account whose 5-hour
    /// window has not started, so that the window starts running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_idle_windows: Option<bool>,
    /// Whether a conversation bound to a lower priority tier moves back to
    /// a higher tier that has room again (the quota strategy only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority_failback: Option<bool>,
    /// Unreachable-host failures in a row after which requests to the
    /// provider's host wait; 0 only records them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_circuit_threshold: Option<u32>,
}

impl PoolConfig {
    fn check(&self) -> Result<(), String> {
        if let Some(strategy) = &self.strategy {
            if crate::pool::Strategy::parse(strategy).is_none() {
                return Err(format!(
                    "\"pool.strategy\" {strategy:?} is not one of quota, round-robin, \
                     fill-first and reset-first"
                ));
            }
        }
        let within = |name: &str, value: Option<u32>, low: u32, high: u32| match value {
            Some(value) if !(low..=high).contains(&value) => {
                Err(format!("\"pool.{name}\" must be from {low} to {high}"))
            }
            _ => Ok(()),
        };
        within(
            "sticky_limit",
            self.sticky_limit,
            1,
            crate::pool::MAX_STICKY_LIMIT,
        )?;
        within("auto_switch_threshold", self.auto_switch_threshold, 0, 100)?;
        within(
            "failover_threshold",
            self.failover_threshold,
            0,
            crate::pool::MAX_FAILOVER_THRESHOLD,
        )?;
        within(
            "host_circuit_threshold",
            self.host_circuit_threshold,
            0,
            crate::pool::MAX_HOST_CIRCUIT_THRESHOLD,
        )?;
        if self
            .excluded_plans
            .iter()
            .flatten()
            .any(|plan| plan.trim().is_empty())
        {
            return Err("\"pool.excluded_plans\" has an empty name".into());
        }
        Ok(())
    }
}

impl Provider {
    pub fn new(kind: Kind) -> Self {
        Self {
            kind,
            base_url: None,
            default_model: None,
            models: None,
            reasoning: ReasoningDefault::default(),
            translation: None,
            disabled: false,
            hidden: false,
            hidden_models: Vec::new(),
            disabled_models: Vec::new(),
            client_version: None,
            active_account: None,
            pool: None,
        }
    }

    pub fn base_url(&self) -> &str {
        self.base_url
            .as_deref()
            .unwrap_or_else(|| self.kind.default_base_url())
    }

    /// Whether its requests may go without a key: a server on this machine
    /// often asks for none (docs/evidence/custom-endpoint.md).
    pub fn key_optional(&self) -> bool {
        self.kind.uses_api_key()
            && reqwest::Url::parse(self.base_url()).is_ok_and(|url| is_this_machine(&url))
    }

    /// The model the settings name for this provider. No model is built in:
    /// one comes from the provider's own model list.
    pub fn default_model(&self) -> Option<&str> {
        self.default_model.as_deref()
    }

    fn check(&self, id: &str) -> Result<(), String> {
        if let Some(url) = &self.base_url {
            check_url(url).map_err(|error| format!("provider {id}: {error}"))?;
        }
        if let Some(model) = &self.default_model {
            if model.trim().is_empty() {
                return Err(format!("provider {id}: \"default_model\" is empty"));
            }
        }
        if let Some(models) = &self.models {
            if models.iter().any(|model| model.trim().is_empty()) {
                return Err(format!("provider {id}: \"models\" has an empty name"));
            }
        }
        check_effort(self.reasoning.effort.as_deref())
            .and_then(|()| check_summary(self.reasoning.summary.as_deref()))
            .map_err(|error| format!("provider {id}: {error}"))?;
        if let Some(account) = &self.active_account {
            if account.trim().is_empty() {
                return Err(format!("provider {id}: \"active_account\" is empty"));
            }
        }
        if let Some(pool) = &self.pool {
            pool.check()
                .map_err(|error| format!("provider {id}: {error}"))?;
        }
        if let Some(language) = self
            .translation
            .as_ref()
            .and_then(|t| t.model_language.as_ref())
        {
            if language.trim().is_empty() {
                return Err(format!(
                    "provider {id}: \"translation.model_language\" is empty"
                ));
            }
        }
        Ok(())
    }
}

/// A provider, model and reasoning choice: the `default` section, and what
/// a conversation chose. An absent field leaves the choice to the next
/// level (the conversation's to `default`, `default`'s to the provider).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

/// The model of one helper role. Without `provider`, the conversation's
/// provider; without `model`, the conversation's model when the provider
/// is the conversation's, else the provider's default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Role {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

/// How the conversation is compacted (docs/evidence/compaction-controls.md).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Compaction {
    /// Whether a turn compacts by itself near the context window; on when
    /// absent. `/compact` works either way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto: Option<bool>,
}

/// Helper roles; an absent one uses the conversation's model.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Roles {
    /// Reviews calls in the `auto` approval mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<Role>,
    /// Writes compaction summaries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact: Option<Role>,
    /// Answers `explore`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explore: Option<Role>,
    /// Checks goals; the colleague, then the conversation's model, when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<Role>,
    /// Advises when the work looks stuck; none when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub colleague: Option<Role>,
    /// Answers a turn the conversation's model refused; none when absent
    /// (docs/evidence/refusal-fallback.md).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused: Option<Refused>,
}

/// The models that answer a turn the conversation's model refused.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Refused {
    /// Tried in this order until one answers.
    #[serde(default)]
    pub models: Vec<Role>,
    /// The turns of a thread refused one after another after which the
    /// thread stays on the model that answered. When absent, it stays once
    /// its model refuses a turn again after an earlier one it refused was
    /// left out of what it is sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stay_after: Option<u32>,
}

impl Roles {
    /// The models of [`Roles::refused`], in order.
    pub fn refused_models(&self) -> &[Role] {
        self.refused
            .as_ref()
            .map_or(&[], |refused| refused.models.as_slice())
    }

    /// Every role that is set, by its name in the settings.
    fn each(&self) -> Vec<(String, &Role)> {
        let mut each: Vec<(String, &Role)> = [
            ("review", self.review.as_ref()),
            ("compact", self.compact.as_ref()),
            ("explore", self.explore.as_ref()),
            ("check", self.check.as_ref()),
            ("colleague", self.colleague.as_ref()),
        ]
        .into_iter()
        .filter_map(|(name, role)| Some((name.to_string(), role?)))
        .collect();
        if let Some(refused) = &self.refused {
            each.extend(
                refused
                    .models
                    .iter()
                    .enumerate()
                    .map(|(index, role)| (format!("refused.models[{index}]"), role)),
            );
        }
        each
    }
}

/// The server process's own settings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Server {
    /// The loopback port; [`crate::home::default_port`] when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// Whether shell commands are confined; on when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<bool>,
    /// Where credentials are kept: `auto` (the default), `keyring`,
    /// `encrypted-file` or `plaintext` (docs/evidence/account-pool.md).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credentials: Option<String>,
    /// Seconds a model's answer may send nothing before the request fails;
    /// [`DEFAULT_STREAM_IDLE_SECONDS`] when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_idle_seconds: Option<u64>,
    /// npm's channel of Claude Code whose version inocode gives as Claude
    /// Code's: `latest` (the default) or `stable`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_cli_channel: Option<String>,
    /// Whether the server also takes WebSocket connections on all addresses
    /// for remote control; off when absent (docs/evidence/remote-access.md).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<bool>,
    /// The port of remote access; [`DEFAULT_REMOTE_PORT`] when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_port: Option<u16>,
    /// The hash of the password remote connections give, written only by
    /// [`set_sections`] from `remote_password`; without it remote
    /// connections are not asked for one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_password_hash: Option<String>,
    /// Whether the chats that changed go to the person's GitHub repository
    /// by themselves; off when absent (docs/evidence/auto-backup.md).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_backup: Option<bool>,
}

/// The loopback port of the installed inocode when the settings and the
/// command line name none; else see [`crate::home::default_port`].
pub const DEFAULT_PORT: u16 = crate::home::INSTALLED_PORT;

/// The port of remote access when the settings name none: the one after
/// the loopback port's default.
pub const DEFAULT_REMOTE_PORT: u16 = DEFAULT_PORT + 1;

/// How long a model's answer may stay silent by default. Providers send
/// pings or progress much more often while they work, so a longer silence
/// is a stalled connection.
pub const DEFAULT_STREAM_IDLE_SECONDS: u64 = 300;

impl Server {
    pub fn stream_idle(&self) -> std::time::Duration {
        std::time::Duration::from_secs(
            self.stream_idle_seconds
                .unwrap_or(DEFAULT_STREAM_IDLE_SECONDS),
        )
    }

    /// The credential store mode the settings choose.
    pub fn credential_store(&self) -> Result<crate::secrets::StoreMode, String> {
        self.credentials.as_deref().map_or(
            Ok(crate::secrets::StoreMode::Auto),
            crate::secrets::StoreMode::parse,
        )
    }

    /// Where remote access listens, when the settings turn it on: every
    /// address of the machine.
    pub fn remote_address(&self) -> Option<std::net::SocketAddr> {
        (self.remote == Some(true)).then(|| {
            std::net::SocketAddr::from((
                [0, 0, 0, 0],
                self.remote_port.unwrap_or(DEFAULT_REMOTE_PORT),
            ))
        })
    }
}

/// The sections of the file this module owns.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Settings {
    /// `None` until the file first gets the section.
    pub providers: Option<BTreeMap<String, Provider>>,
    pub default: Selection,
    pub roles: Roles,
    pub server: Server,
    pub compaction: Compaction,
    /// Several providers' models chosen as one, by name.
    pub combos: BTreeMap<String, Combo>,
}

fn section<T: for<'de> Deserialize<'de> + Default>(
    file: &Map<String, Value>,
    name: &str,
) -> Result<T, String> {
    match file.get(name) {
        None | Some(Value::Null) => Ok(T::default()),
        Some(value) => {
            serde_json::from_value(value.clone()).map_err(|error| format!("\"{name}\": {error}"))
        }
    }
}

impl Settings {
    pub fn from_value(value: &Value) -> Result<Self, String> {
        let file = value
            .as_object()
            .ok_or("the settings file is not an object")?;
        if file
            .get("colleague")
            .is_some_and(|colleague| !colleague.is_null())
        {
            return Err(
                "\"colleague\" is no longer read: name the colleague's provider and \
                        model in \"roles.colleague\", and remove \"colleague\""
                    .into(),
            );
        }
        let providers = match file.get("providers") {
            None | Some(Value::Null) => None,
            Some(value) => Some(
                serde_json::from_value(value.clone())
                    .map_err(|error| format!("\"providers\": {error}"))?,
            ),
        };
        let settings = Self {
            providers,
            default: section(file, "default")?,
            roles: section(file, "roles")?,
            server: section(file, "server")?,
            compaction: section(file, "compaction")?,
            combos: section(file, "combos")?,
        };
        settings.check()?;
        Ok(settings)
    }

    pub async fn load(path: &Path) -> Result<Self, String> {
        Self::from_value(&read(path).await?).map_err(|error| format!("{}: {error}", path.display()))
    }

    pub fn provider(&self, id: &str) -> Option<&Provider> {
        self.providers
            .as_ref()
            .and_then(|providers| providers.get(id))
    }

    /// Every field is valid and every provider named is configured.
    fn check(&self) -> Result<(), String> {
        self.server
            .credential_store()
            .map_err(|error| format!("\"server.credentials\": {error}"))?;
        for (id, provider) in self.providers.iter().flatten() {
            check_id(id)?;
            provider.check(id)?;
        }
        let known = |id: &str, place: &str| match self.provider(id) {
            Some(_) => Ok(()),
            None => Err(format!("{place} names the unknown provider {id}")),
        };
        for (name, combo) in &self.combos {
            check_name(name, "combo name")?;
            combo
                .check()
                .map_err(|error| format!("combo {name}: {error}"))?;
            for target in &combo.targets {
                known(&target.provider, &format!("combo {name}"))?;
            }
        }
        let known = |id: &str, model: Option<&str>, place: &str| {
            if id != crate::combo::PROVIDER {
                return known(id, place);
            }
            match model {
                Some(name) if self.combos.contains_key(name) => Ok(()),
                Some(name) => Err(format!("{place} names the unknown combo {name}")),
                None => Err(format!("{place} names no combo")),
            }
        };
        if let Some(id) = &self.default.provider {
            known(id, self.default.model.as_deref(), "\"default\"")?;
        }
        check_effort(self.default.effort.as_deref())
            .and_then(|()| check_summary(self.default.summary.as_deref()))
            .map_err(|error| format!("\"default\": {error}"))?;
        for (name, role) in self.roles.each() {
            if let Some(id) = &role.provider {
                known(id, role.model.as_deref(), &format!("\"roles.{name}\""))?;
            }
            check_effort(role.effort.as_deref())
                .map_err(|error| format!("\"roles.{name}\": {error}"))?;
        }
        if self.server.port == Some(0) {
            return Err("\"server.port\" must be from 1 to 65535".into());
        }
        if self.server.remote_port == Some(0) {
            return Err("\"server.remote_port\" must be from 1 to 65535".into());
        }
        if let Some(address) = self.server.remote_address() {
            if address.port() == self.server.port.unwrap_or(DEFAULT_PORT) {
                return Err(format!(
                    "\"server.remote_port\" {} is the loopback port; choose another",
                    address.port()
                ));
            }
        }
        if let Some(stored) = &self.server.remote_password_hash {
            crate::remote_password::check(stored)
                .map_err(|error| format!("\"server.remote_password_hash\": {error}"))?;
        }
        if self
            .server
            .stream_idle_seconds
            .is_some_and(|seconds| !(1..=86_400).contains(&seconds))
        {
            return Err("\"server.stream_idle_seconds\" must be from 1 to 86400".into());
        }
        if let Some(channel) = &self.server.claude_cli_channel {
            if !crate::claude_cli::is_channel_name(channel) {
                return Err(format!(
                    "\"server.claude_cli_channel\" must be a channel name of npm, not {channel}"
                ));
            }
        }
        Ok(())
    }

    /// Where the provider `id` is chosen: `default`, the roles and the
    /// combos.
    pub fn uses_of(&self, id: &str) -> Vec<String> {
        let mut uses = self.choosing(|provider, _| provider == Some(id));
        uses.extend(
            self.combos
                .iter()
                .filter(|(_, combo)| combo.targets.iter().any(|target| target.provider == id))
                .map(|(name, _)| format!("combos.{name}")),
        );
        uses
    }

    /// The places of `default` and the roles whose provider and model `is`
    /// accepts.
    fn choosing(&self, is: impl Fn(Option<&str>, Option<&str>) -> bool) -> Vec<String> {
        let mut uses = Vec::new();
        if is(
            self.default.provider.as_deref(),
            self.default.model.as_deref(),
        ) {
            uses.push("default".to_string());
        }
        for (name, role) in self.roles.each() {
            if is(role.provider.as_deref(), role.model.as_deref()) {
                uses.push(format!("roles.{name}"));
            }
        }
        uses
    }

    /// Whether the model `model` of the provider `id` is turned off.
    pub(crate) fn model_disabled(&self, id: &str, model: &str) -> bool {
        self.provider(id)
            .is_some_and(|provider| provider.disabled_models.iter().any(|off| off == model))
    }
}

/// Provider ids are short names that are safe in a credential entry name.
fn check_id(id: &str) -> Result<(), String> {
    if id == crate::combo::PROVIDER {
        return Err(format!("the provider id {id:?} is kept for combos"));
    }
    check_name(id, "provider id")
}

fn check_name(id: &str, what: &str) -> Result<(), String> {
    let usable = !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if usable {
        Ok(())
    } else {
        Err(format!(
            "the {what} {id:?} must be 1 to 64 letters, digits, '-', '_' or '.'"
        ))
    }
}

fn is_this_machine(url: &reqwest::Url) -> bool {
    matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
}

/// Keys and conversations go only over TLS, or to this machine.
fn check_url(url: &str) -> Result<(), String> {
    let parsed =
        reqwest::Url::parse(url).map_err(|error| format!("\"base_url\" {url:?}: {error}"))?;
    match parsed.scheme() {
        "https" => Ok(()),
        "http" if is_this_machine(&parsed) => Ok(()),
        _ => Err(format!(
            "\"base_url\" {url:?} must be https, or http to localhost"
        )),
    }
}

fn check_effort(effort: Option<&str>) -> Result<(), String> {
    match effort {
        Some(text) if Effort::parse(text).is_none() => Err(format!(
            "the effort {text:?} must be none, minimal, low, medium, high, xhigh, max or ultra"
        )),
        _ => Ok(()),
    }
}

fn check_summary(summary: Option<&str>) -> Result<(), String> {
    match summary {
        Some(text) if Summary::parse(text).is_none() => Err(format!(
            "the summary {text:?} must be auto, concise, detailed or none"
        )),
        _ => Ok(()),
    }
}

/// Writes the checked result of `edit` on the typed settings, leaving the
/// sections other modules own as they are.
async fn edit_settings<T>(
    path: &Path,
    edit: impl FnOnce(&mut Map<String, Value>) -> Result<T, String>,
) -> Result<T, String> {
    update(path, |file| {
        let result = edit(file)?;
        Settings::from_value(&Value::Object(file.clone()))?;
        Ok(result)
    })
    .await
}

fn providers_of(file: &mut Map<String, Value>) -> Result<&mut Map<String, Value>, String> {
    let providers = file.entry("providers").or_insert_with(|| json!({}));
    if providers.is_null() {
        *providers = json!({});
    }
    providers
        .as_object_mut()
        .ok_or_else(|| "\"providers\" is not an object".to_string())
}

/// Translating what is sent is not implemented, so it is refused rather
/// than kept as if it worked.
fn refuse_outgoing(id: &str, provider: &Provider) -> Result<(), String> {
    match &provider.translation {
        Some(translation) if translation.outgoing => Err(format!(
            "provider {id}: \"translation.outgoing\" is not implemented"
        )),
        _ => Ok(()),
    }
}

/// Adds the provider `id`; an id already in use is refused.
pub async fn add_provider(path: &Path, id: &str, provider: &Provider) -> Result<(), String> {
    check_id(id)?;
    refuse_outgoing(id, provider)?;
    let value = serde_json::to_value(provider).map_err(|error| error.to_string())?;
    edit_settings(path, |file| {
        let providers = providers_of(file)?;
        if providers.contains_key(id) {
            return Err(format!("a provider with the id {id} already exists"));
        }
        providers.insert(id.to_string(), value);
        Ok(())
    })
    .await
}

/// Changes the fields of the provider `id` that `patch` names; a `null`
/// field returns to the kind's default.
pub async fn update_provider(path: &Path, id: &str, patch: &Value) -> Result<Provider, String> {
    let patch = patch.as_object().ok_or("the change is not an object")?;
    edit_settings(path, |file| {
        let entry = providers_of(file)?
            .get_mut(id)
            .ok_or_else(|| format!("no provider has the id {id}"))?
            .as_object_mut()
            .ok_or_else(|| format!("provider {id} is not an object"))?;
        for (name, field) in patch {
            if field.is_null() {
                entry.remove(name);
            } else {
                entry.insert(name.clone(), field.clone());
            }
        }
        let provider: Provider = serde_json::from_value(Value::Object(entry.clone()))
            .map_err(|error| format!("provider {id}: {error}"))?;
        refuse_outgoing(id, &provider)?;
        Ok(provider)
    })
    .await
}

/// The fields of a provider that list models.
pub(crate) const HIDDEN_MODELS: &str = "hidden_models";
pub(crate) const DISABLED_MODELS: &str = "disabled_models";

/// Puts the model `model` of the provider `id` on the provider's list
/// `field`, or takes it off.
pub(crate) async fn set_model_listed(
    path: &Path,
    field: &str,
    id: &str,
    model: &str,
    listed: bool,
) -> Result<Provider, String> {
    edit_settings(path, |file| {
        let entry = providers_of(file)?
            .get_mut(id)
            .ok_or_else(|| format!("no provider has the id {id}"))?
            .as_object_mut()
            .ok_or_else(|| format!("provider {id} is not an object"))?;
        let mut models: Vec<String> = entry
            .get(field)
            .and_then(Value::as_array)
            .map(|models| {
                models
                    .iter()
                    .filter_map(|model| model.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        models.retain(|kept| kept != model);
        if listed {
            models.push(model.to_string());
        }
        if models.is_empty() {
            entry.remove(field);
        } else {
            entry.insert(field.into(), Value::from(models));
        }
        serde_json::from_value(Value::Object(entry.clone()))
            .map_err(|error| format!("provider {id}: {error}"))
    })
    .await
}

/// Makes the combo `name`, or changes the fields given.
pub(crate) async fn set_combo(
    path: &Path,
    name: &str,
    strategy: Option<&Value>,
    targets: Option<&Value>,
) -> Result<(), String> {
    edit_settings(path, |file| {
        let combos = file.entry("combos").or_insert_with(|| json!({}));
        if combos.is_null() {
            *combos = json!({});
        }
        let combo = combos
            .as_object_mut()
            .ok_or("\"combos\" is not an object")?
            .entry(name)
            .or_insert_with(|| json!({ "targets": [] }))
            .as_object_mut()
            .ok_or_else(|| format!("combo {name} is not an object"))?;
        for (field, value) in [("strategy", strategy), ("targets", targets)] {
            if let Some(value) = value {
                combo.insert(field.into(), value.clone());
            }
        }
        Ok(())
    })
    .await
}

/// Removes the combo `name`, unless `default` or a role chooses it; gives
/// back what it was.
pub(crate) async fn remove_combo(path: &Path, name: &str) -> Result<Combo, RemoveError> {
    let mut used = Vec::new();
    edit_settings(path, |file| {
        let mut settings = Settings::from_value(&Value::Object(file.clone()))?;
        let combo = settings
            .combos
            .remove(name)
            .ok_or_else(|| format!("there is no combo named {name}"))?;
        used = settings.choosing(|provider, model| {
            provider == Some(crate::combo::PROVIDER) && model == Some(name)
        });
        if !used.is_empty() {
            return Err(String::new());
        }
        if let Some(combos) = file.get_mut("combos").and_then(Value::as_object_mut) {
            combos.remove(name);
        }
        Ok(combo)
    })
    .await
    .map_err(|error| {
        if used.is_empty() {
            RemoveError::Invalid(error)
        } else {
            RemoveError::InUse(used)
        }
    })
}

/// Removes the provider `id`, unless `default`, a role or a combo chooses
/// it.
pub async fn remove_provider(path: &Path, id: &str) -> Result<(), RemoveError> {
    let mut used = Vec::new();
    edit_settings(path, |file| {
        let settings = Settings::from_value(&Value::Object(file.clone()))?;
        if settings.provider(id).is_none() {
            return Err(format!("no provider has the id {id}"));
        }
        used = settings.uses_of(id);
        if !used.is_empty() {
            return Err(String::new());
        }
        providers_of(file)?.remove(id);
        Ok(())
    })
    .await
    .map_err(|error| {
        if used.is_empty() {
            RemoveError::Invalid(error)
        } else {
            RemoveError::InUse(used)
        }
    })
}

#[derive(Debug, PartialEq, Eq)]
pub enum RemoveError {
    Invalid(String),
    /// Where the provider is still chosen.
    InUse(Vec<String>),
}

/// The sections `set_sections` may change.
pub const SECTIONS: [&str; 4] = ["default", "roles", "server", "compaction"];

/// Merges `patch` into the sections it names, one level deep: a field set
/// to `null` is removed. Other sections are refused. `server.remote_password`
/// is taken as the plain password, or `null` or `""` to remove it, and only
/// its hash is written, as `server.remote_password_hash`, which cannot be
/// set itself.
pub async fn set_sections(path: &Path, patch: &Value) -> Result<Settings, String> {
    let patch = patch.as_object().ok_or("the change is not an object")?;
    if let Some(name) = patch.keys().find(|name| !SECTIONS.contains(&name.as_str())) {
        return Err(format!(
            "\"{name}\" cannot be set here; the sections are default, roles, server and compaction"
        ));
    }
    let mut patch = patch.clone();
    if let Some(server) = patch.get_mut("server").and_then(Value::as_object_mut) {
        if server.contains_key("remote_password_hash") {
            return Err(
                "\"server.remote_password_hash\" cannot be set; set \"server.remote_password\""
                    .into(),
            );
        }
        if let Some(password) = server.remove("remote_password") {
            let hash = match password {
                Value::Null => Value::Null,
                Value::String(text) if text.is_empty() => Value::Null,
                Value::String(text) if text.len() > crate::remote_password::MAX_LEN => {
                    return Err(format!(
                        "\"server.remote_password\" is longer than {} bytes",
                        crate::remote_password::MAX_LEN
                    ))
                }
                // Slow on purpose: off the runtime's threads.
                Value::String(text) => Value::String(
                    tokio::task::spawn_blocking(move || crate::remote_password::hash(&text))
                        .await
                        .map_err(|error| error.to_string())??,
                ),
                _ => {
                    return Err(
                        "\"server.remote_password\" must be a string, or null to remove it".into(),
                    )
                }
            };
            server.insert("remote_password_hash".into(), hash);
        }
    }
    edit_settings(path, |file| {
        for (name, fields) in &patch {
            let fields = fields
                .as_object()
                .ok_or_else(|| format!("\"{name}\" is not an object"))?;
            let section = file.entry(name.clone()).or_insert_with(|| json!({}));
            if !section.is_object() {
                *section = json!({});
            }
            let section = section.as_object_mut().expect("an object");
            for (field, value) in fields {
                if value.is_null() {
                    section.remove(field);
                } else {
                    section.insert(field.clone(), value.clone());
                }
            }
        }
        Settings::from_value(&Value::Object(file.clone()))
    })
    .await
}

/// The sections the person's machines share (docs/evidence/github-sync.md).
/// `server` is this machine's own.
pub(crate) const SHARED: [&str; 5] = ["providers", "default", "roles", "compaction", "combos"];

/// Leaves out what names something only this machine has.
fn without_accounts(providers: &mut Value) {
    for provider in providers.as_object_mut().into_iter().flatten() {
        if let Some(provider) = provider.1.as_object_mut() {
            provider.remove("active_account");
        }
    }
}

/// The shared sections as this machine wrote them.
pub(crate) async fn shared(path: &Path) -> Result<Value, String> {
    Ok(shared_of(
        read(path).await?.as_object().unwrap_or(&Map::new()),
    ))
}

fn shared_of(file: &Map<String, Value>) -> Value {
    let mut shared = Map::new();
    for name in SHARED {
        if let Some(section) = file.get(name).filter(|section| !section.is_null()) {
            shared.insert(name.into(), section.clone());
        }
    }
    if let Some(providers) = shared.get_mut("providers") {
        without_accounts(providers);
    }
    Value::Object(shared)
}

/// Puts the shared sections of another machine in place of this one's. A
/// provider keeps the account it prefers here. Refused when they are no
/// longer `before`, what [`shared`] read.
pub(crate) async fn set_shared(path: &Path, shared: &Value, before: &Value) -> Result<(), String> {
    edit_settings(path, |file| {
        if shared_of(file) != *before {
            return Err("the settings were changed here in the meantime; try again".into());
        }
        let accounts: Vec<(String, Value)> = file
            .get("providers")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .filter_map(|(id, provider)| {
                Some((id.clone(), provider.get("active_account")?.clone()))
            })
            .collect();
        for name in SHARED {
            match shared.get(name) {
                Some(section) => file.insert(name.into(), section.clone()),
                None => file.remove(name),
            };
        }
        if let Some(providers) = file.get_mut("providers") {
            without_accounts(providers);
            for (id, account) in accounts {
                if let Some(provider) = providers.get_mut(&id).and_then(Value::as_object_mut) {
                    provider.insert("active_account".into(), account);
                }
            }
        }
        Ok(())
    })
    .await
}

/// Gives the file a `providers` section the first time the server starts:
/// the providers that worked before it had one. That is Logfare's
/// OpenAI-compatible endpoint when its key is stored, and each sign-in kind
/// with a stored credential, under the kind's name; `default` gets the first
/// of them. Returns whether the section was written; a file that already
/// has the section, or no credential, is left as it is.
pub async fn create_defaults(
    path: &Path,
    credentials: &crate::oauth::Store,
) -> Result<bool, String> {
    if Settings::load(path).await?.providers.is_some() {
        return Ok(false);
    }
    let mut found: Vec<(String, Provider)> = Vec::new();
    if credentials.credential(&api_key_name(LOGFARE)).is_some() {
        found.push((LOGFARE.to_string(), Provider::new(Kind::OpenAi)));
    }
    for kind in [
        Kind::ClaudeOauth,
        Kind::GptOauth,
        Kind::MuseCode,
        Kind::DeepAi,
    ] {
        if credentials.credential(kind.auth().store_name()).is_some() {
            found.push((kind.name().to_string(), Provider::new(kind)));
        }
    }
    let Some(first) = found.first().map(|(id, _)| id.clone()) else {
        return Ok(false);
    };
    edit_settings(path, |file| {
        if file.get("providers").is_some_and(|value| !value.is_null()) {
            return Ok(false);
        }
        let providers: Map<String, Value> = found
            .iter()
            .map(|(id, provider)| (id.clone(), serde_json::to_value(provider).expect("plain")))
            .collect();
        file.insert("providers".into(), Value::Object(providers));
        let default = file.entry("default").or_insert_with(|| json!({}));
        if let Some(default) = default.as_object_mut() {
            default.entry("provider").or_insert(json!(first));
        }
        Ok(true)
    })
    .await
}

/// Adds the sign-in kind `kind` as a provider under its name, after a
/// login, unless a provider of that kind is already configured; it becomes
/// the default when none is chosen.
pub async fn add_signed_in(path: &Path, kind: Kind) -> Result<bool, String> {
    edit_settings(path, |file| {
        let settings = Settings::from_value(&Value::Object(file.clone()))?;
        if settings
            .providers
            .iter()
            .flatten()
            .any(|(_, provider)| provider.kind == kind)
            || settings.provider(kind.name()).is_some()
        {
            return Ok(false);
        }
        providers_of(file)?.insert(
            kind.name().to_string(),
            serde_json::to_value(Provider::new(kind)).expect("plain"),
        );
        if settings.default.provider.is_none() {
            let default = file.entry("default").or_insert_with(|| json!({}));
            if let Some(default) = default.as_object_mut() {
                default.insert("provider".into(), json!(kind.name()));
            }
        }
        Ok(true)
    })
    .await
}

/// Forgets the account `account` of the credential store's provider
/// `store` ([`account_store`]) wherever a provider made it its active
/// account, after it was removed.
pub async fn forget_account(path: &Path, store: &str, account: &str) -> Result<(), String> {
    edit_settings(path, |file| {
        let settings = Settings::from_value(&Value::Object(file.clone()))?;
        let using: Vec<String> = settings
            .providers
            .iter()
            .flatten()
            .filter(|(id, provider)| {
                account_store(id, provider.kind) == store
                    && provider.active_account.as_deref() == Some(account)
            })
            .map(|(id, _)| id.clone())
            .collect();
        let providers = providers_of(file)?;
        for id in using {
            if let Some(entry) = providers.get_mut(&id).and_then(Value::as_object_mut) {
                entry.remove("active_account");
            }
        }
        Ok(())
    })
    .await
}

/// The id the first start gives Logfare's endpoint.
pub const LOGFARE: &str = "logfare";

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(label: &str) -> std::path::PathBuf {
        let folder = std::env::temp_dir().join(format!("inocode-settings-{label}"));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[tokio::test]
    async fn another_process_writing_is_waited_for_and_its_change_is_noticed() {
        let folder = folder("across");
        let path = folder.join("settings.json");
        std::fs::write(&path, r#"{"language": "Japanese"}"#).unwrap();
        read(&path).await.unwrap();

        // Another program holds the lock while it writes.
        let lock =
            crate::secrets::open_lock_file(&crate::secrets::sibling(&path, ".lock")).unwrap();
        lock.lock().unwrap();
        let writing = tokio::spawn({
            let path = path.clone();
            async move {
                set_sections(&path, &json!({"server": {"port": 9000}}))
                    .await
                    .map(|_| ())
            }
        });
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert!(!writing.is_finished(), "the write waits for the lock");
        let before = written();
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&path, r#"{"language": "English"}"#).unwrap();
        assert_ne!(written(), before, "a change by another process is noticed");
        lock.unlock().unwrap();
        writing.await.unwrap().unwrap();
        let file: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            file["language"], "English",
            "the other program's change is kept"
        );
        assert_eq!(file["server"]["port"], 9000);
    }

    #[tokio::test]
    async fn providers_are_added_changed_and_removed_keeping_other_sections() {
        let folder = folder("crud");
        let path = folder.join("settings.json");
        std::fs::write(
            &path,
            r#"{"language": "Japanese", "translation": {"thinking": true}}"#,
        )
        .unwrap();
        let before = written();
        add_provider(&path, "local", &Provider::new(Kind::OpenAi))
            .await
            .unwrap();
        assert_ne!(written(), before);
        assert!(
            add_provider(&path, "local", &Provider::new(Kind::Anthropic))
                .await
                .unwrap_err()
                .contains("already exists")
        );
        let changed = update_provider(
            &path,
            "local",
            &json!({"base_url": "http://localhost:11434/v1", "default_model": "qwen"}),
        )
        .await
        .unwrap();
        assert_eq!(changed.base_url(), "http://localhost:11434/v1");
        assert!(update_provider(
            &path,
            "local",
            &json!({"base_url": "http://example.com/v1"})
        )
        .await
        .unwrap_err()
        .contains("must be https"));
        assert!(update_provider(&path, "local", &json!({"kind": "ollama"}))
            .await
            .is_err());
        set_sections(&path, &json!({"default": {"provider": "local"}}))
            .await
            .unwrap();
        assert_eq!(
            remove_provider(&path, "local").await,
            Err(RemoveError::InUse(vec!["default".into()]))
        );
        set_sections(&path, &json!({"default": {"provider": null}}))
            .await
            .unwrap();
        remove_provider(&path, "local").await.unwrap();
        let file: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(file["language"], "Japanese");
        assert_eq!(file["translation"]["thinking"], true);
        assert_eq!(file["providers"], json!({}));
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[tokio::test]
    async fn sections_are_checked_before_they_are_written() {
        let folder = folder("check");
        let path = folder.join("settings.json");
        assert!(
            set_sections(&path, &json!({"default": {"provider": "nowhere"}}))
                .await
                .unwrap_err()
                .contains("unknown provider nowhere")
        );
        assert!(
            set_sections(&path, &json!({"roles": {"review": {"effort": "huge"}}}))
                .await
                .is_err()
        );
        assert!(set_sections(
            &path,
            &json!({"roles": {"refused": {"models": [{"model": "a"}, {"provider": "nowhere"}]}}})
        )
        .await
        .unwrap_err()
        .contains("\"roles.refused.models[1]\" names the unknown provider nowhere"));
        assert!(set_sections(&path, &json!({"providers": {}}))
            .await
            .unwrap_err()
            .contains("cannot be set here"));
        assert!(!path.exists(), "nothing was written");
        let settings = set_sections(&path, &json!({"server": {"port": 9000, "sandbox": false}}))
            .await
            .unwrap();
        assert_eq!(settings.server.port, Some(9000));
        assert_eq!(settings.server.sandbox, Some(false));
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[tokio::test]
    async fn remote_access_is_off_until_turned_on_and_its_password_is_kept_as_a_hash() {
        let folder = folder("remote");
        let path = folder.join("settings.json");
        assert_eq!(Server::default().remote_address(), None);
        let settings = set_sections(&path, &json!({"server": {"remote_port": 9100}}))
            .await
            .unwrap();
        assert_eq!(settings.server.remote_address(), None, "a port alone");
        let settings = set_sections(&path, &json!({"server": {"remote": true}}))
            .await
            .unwrap();
        assert_eq!(
            settings.server.remote_address(),
            Some(std::net::SocketAddr::from(([0, 0, 0, 0], 9100)))
        );
        let settings = set_sections(&path, &json!({"server": {"remote_port": null}}))
            .await
            .unwrap();
        assert_eq!(
            settings
                .server
                .remote_address()
                .map(|address| address.port()),
            Some(DEFAULT_REMOTE_PORT)
        );

        for (patch, refused) in [
            (json!({"remote_port": 0}), "must be from 1 to 65535"),
            (json!({"remote_port": DEFAULT_PORT}), "is the loopback port"),
            (
                json!({"port": 9200, "remote_port": 9200}),
                "is the loopback port",
            ),
            (json!({"remote": "yes"}), "\"server\""),
            (json!({"remote_password": 5}), "must be a string"),
            (
                json!({"remote_password": "x".repeat(1025)}),
                "longer than 1024 bytes",
            ),
            (
                json!({"remote_password_hash": "pbkdf2-sha256$1$c2FsdA$AAAA"}),
                "cannot be set",
            ),
        ] {
            let error = set_sections(&path, &json!({ "server": patch }))
                .await
                .unwrap_err();
            assert!(error.contains(refused), "{patch}: {error}");
        }

        let settings = set_sections(
            &path,
            &json!({"server": {"remote_password": "open sesame"}}),
        )
        .await
        .unwrap();
        let stored = settings.server.remote_password_hash.clone().unwrap();
        assert!(crate::remote_password::verify(&stored, "open sesame"));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("open sesame"), "{text}");
        assert!(!text.contains("\"remote_password\""), "{text}");
        assert!(text.contains(&stored));

        for removed in [json!(""), Value::Null] {
            set_sections(&path, &json!({"server": {"remote_password": "again"}}))
                .await
                .unwrap();
            let settings = set_sections(&path, &json!({"server": {"remote_password": removed}}))
                .await
                .unwrap();
            assert_eq!(settings.server.remote_password_hash, None, "{removed}");
        }
        assert!(Settings::from_value(&json!({"server": {"remote_password": "plain"}})).is_err());
        assert!(
            Settings::from_value(&json!({"server": {"remote_password_hash": "plain"}}))
                .unwrap_err()
                .contains("remote_password_hash")
        );
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[tokio::test]
    async fn the_first_start_adds_the_providers_whose_credentials_are_stored() {
        let folder = folder("defaults");
        let path = folder.join("settings.json");
        let mut store = crate::oauth::Store::load(folder.join("auth.json")).unwrap();
        assert!(!create_defaults(&path, &store).await.unwrap());
        store
            .update(&api_key_name(LOGFARE), |credential| {
                credential.api_key = Some("k".into())
            })
            .unwrap();
        store
            .update("claude-oauth", |credential| credential.access = "a".into())
            .unwrap();
        assert!(create_defaults(&path, &store).await.unwrap());
        let settings = Settings::load(&path).await.unwrap();
        let providers = settings.providers.clone().unwrap();
        assert_eq!(
            providers.keys().collect::<Vec<_>>(),
            ["claude-oauth", "logfare"]
        );
        assert_eq!(providers["logfare"].kind, Kind::OpenAi);
        assert_eq!(providers["logfare"].default_model(), None);
        assert_eq!(settings.default.provider.as_deref(), Some(LOGFARE));
        // Once the section exists it is the person's.
        remove_provider(&path, "claude-oauth").await.unwrap();
        assert!(!create_defaults(&path, &store).await.unwrap());
        assert!(Settings::load(&path)
            .await
            .unwrap()
            .provider("claude-oauth")
            .is_none());
        assert!(add_signed_in(&path, Kind::ClaudeOauth).await.unwrap());
        assert!(!add_signed_in(&path, Kind::ClaudeOauth).await.unwrap());
        std::fs::remove_dir_all(folder).unwrap();
    }
}
