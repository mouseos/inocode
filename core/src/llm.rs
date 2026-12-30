//! Streaming clients for OpenAI-compatible and Anthropic-compatible chat APIs.
//!
//! The transport is plain HTTP with server-sent events. The format is chosen by
//! configuration: Chat Completions (`/chat/completions`), Messages
//! (`/messages`), or Responses (`/responses`). Authentication is either a
//! static API key or a stored OAuth/subscription credential
//! ([`crate::oauth`]), refreshed at request time when it has expired.

use std::collections::HashMap;
use std::fmt;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::conversation::{
    self, AssistantPart, Body, Conversation, Message, Origin, Replay, Speaker, StopReason,
    ToolSpec, TurnBuilder,
};
use crate::oauth::{AuthKind, Credential};
use crate::sse::SseParser;
use crate::ErrorInfo;

/// Endpoint base of the static-key kinds when a provider names none.
pub const DEFAULT_BASE_URL: &str = "https://logfare.ai/v1";

/// `max_tokens` for Anthropic-style requests, which require it. Reasoning
/// tokens share this budget, so it must leave room for the visible answer:
/// with the sample-derived 1024 the routed reasoning models of `logfare/auto`
/// exhausted the budget with thinking alone (`stop_reason=max_tokens`, no
/// answer text; see docs/evidence/anthropic-messages.md).
pub const DEFAULT_MAX_TOKENS: u32 = 8192;

const ANTHROPIC_VERSION: &str = "2023-06-01";
/// Whole-request bound for model discovery, body included (reference
/// `QODER_MODEL_DISCOVERY_TIMEOUT_MS`), so a stalled provider cannot keep a
/// `models` request open forever.
const MODELS_TIMEOUT: Duration = Duration::from_secs(30);
/// Bound for the ChatGPT and Anthropic usage reads (reference
/// `WHAM_REQUEST_TIMEOUT_MS`, `REQUEST_TIMEOUT_MS` in `quota-wire.ts`).
const USAGE_TIMEOUT: Duration = Duration::from_secs(8);
/// Bound for the Muse key-mint read that carries the subscription usage
/// (reference `meta-muse-device.ts`).
const MUSE_USAGE_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a DeepAI request keeps waiting while its session answers
/// `session_busy` before the attempt gives up.
const SESSION_BUSY_LIMIT: Duration = Duration::from_secs(300);
/// Largest usage body read (reference `quota-wire.ts`).
const USAGE_BODY_MAX_BYTES: usize = 512 * 1024;
/// Bound for spending a ChatGPT rate-limit reset credit (Codex's
/// `RATE_LIMIT_RESET_REQUEST_TIMEOUT`; docs/evidence/settings-screen.md).
const RESET_CREDIT_TIMEOUT: Duration = Duration::from_secs(10);
/// The Daybreak programs in the order one is chosen, as the request names
/// them.
const DAYBREAK_PROGRAMS: [&str; 2] = ["daybreak_blue", "daybreak_red"];
/// The beta Claude Code sends with `speed: "fast"`.
const FAST_MODE_BETA: &str = "fast-mode-2026-02-01";
const CLAUDE_USAGE_BETA: &str = "claude-code-20250219,oauth-2025-04-20,interleaved-thinking-2025-05-14,context-management-2025-06-27,prompt-caching-scope-2026-01-05";
/// The ChatGPT backend filters `/models` by a required `client_version`
/// parameter; asking as a client newer than any release shows the whole
/// roster (reference `CODEX_ROSTER_DISCOVERY_CLIENT_VERSION`).
const CODEX_DISCOVERY_CLIENT_VERSION: &str = "99.0.0";

/// Which API format a [`Llm`] speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderKind {
    /// Chat Completions format (`POST {base}/chat/completions`).
    #[default]
    OpenAi,
    /// Anthropic Messages format (`POST {base}/messages`).
    Anthropic,
    /// OpenAI Responses format (`POST {base}/responses`).
    Responses,
}

/// Endpoint base, model, credential, and API format for one provider.
///
/// The manual `Debug` implementation keeps the API key out of any derived
/// output, so a mislogged config cannot leak the credential.
#[derive(Clone, PartialEq, Eq)]
pub struct LlmConfig {
    pub provider: ProviderKind,
    /// Request-time authentication. OAuth kinds read and refresh credentials
    /// from the store at [`crate::oauth::Store::default_path`] unless
    /// [`LlmConfig::auth_store_path`] points elsewhere.
    pub auth: AuthKind,
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    /// Overrides the credential store location; `None` uses the default. The
    /// override exists so tests can exercise the OAuth request paths against
    /// their own store instead of the user's.
    pub auth_store_path: Option<std::path::PathBuf>,
    /// Thinking depth and summary sent with every request.
    pub reasoning: crate::reasoning::Reasoning,
}

impl fmt::Debug for LlmConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LlmConfig")
            .field("provider", &self.provider)
            .field("auth", &self.auth)
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("api_key", &"[redacted]")
            .field("auth_store_path", &self.auth_store_path)
            .field("reasoning", &self.reasoning)
            .finish()
    }
}

impl LlmConfig {
    /// The client settings for `model` on `provider`; `api_key` is the
    /// stored key of a static-key kind, empty for the sign-in kinds, whose
    /// credentials are read at request time.
    pub fn for_provider(
        provider: &crate::settings::Provider,
        model: &str,
        api_key: String,
        reasoning: crate::reasoning::Reasoning,
        auth_store_path: Option<std::path::PathBuf>,
    ) -> Self {
        Self {
            provider: provider.kind.format(),
            auth: provider.kind.auth(),
            base_url: provider.base_url().to_string(),
            model: model.to_string(),
            api_key,
            auth_store_path,
            reasoning,
        }
    }
}

/// Chat client for one API format. Holds only the HTTP client and configuration.
pub struct Llm {
    client: reqwest::Client,
    config: LlmConfig,
    /// Whether this client speaks to DeepAI.
    deepai: bool,
    /// The configured model's entry in the ChatGPT model list, looked up once.
    catalog_entry: tokio::sync::OnceCell<Option<ModelInfo>>,
    /// The configured model's context window, looked up once.
    catalog_window: tokio::sync::OnceCell<Option<u64>>,
    /// The configured model's output limit, looked up once.
    catalog_output: tokio::sync::OnceCell<Option<u64>>,
    /// Per thread, bytes per input token of the latest request this model
    /// measured: threads differ in language and content, so one thread's
    /// rate does not stand for another's.
    bytes_per_token: std::sync::Mutex<std::collections::HashMap<i64, f64>>,
    /// Clients for other models on this provider, made once and kept, so a
    /// DeepAI account is not checked in again for each turn.
    siblings: std::sync::Mutex<std::collections::HashMap<String, std::sync::Arc<Llm>>>,
    /// The `client_version` the ChatGPT models endpoint is asked as, when
    /// the provider's settings name a usable one.
    codex_client_version: Option<String>,
    /// See [`Llm::with_stream_idle`].
    stream_idle: Duration,
    /// See [`Llm::with_account`].
    account: Option<String>,
    /// See [`Llm::with_route`].
    route: Option<crate::pool::Route>,
    /// See [`Llm::with_rests`].
    rests: Option<(std::sync::Arc<crate::combo::Rests>, String)>,
    /// See [`Llm::with_token_url`].
    token_url: Option<String>,
    /// See [`Llm::with_modes`].
    modes: Modes,
}

/// How a thread asks its model to run besides the reasoning: the provider's
/// fast speed, and the cyber access program of a ChatGPT model
/// (docs/evidence/model-switches.md).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Modes {
    pub fast: bool,
    pub daybreak: bool,
}

/// Why an attempt to start an answer on one account failed.
enum Attempt {
    /// Nothing was sent: the credential or the request could not be made.
    Unsent(ErrorInfo),
    /// The request was sent and got no answer, or a broken one.
    Broken(ErrorInfo),
    /// The host was never reached ([`unreachable_code`]).
    Unreachable { error: ErrorInfo, code: String },
    /// The provider answered with an error status.
    Refused {
        error: ErrorInfo,
        outcome: Box<crate::pool::Outcome>,
    },
}

/// The HTTP client of a [`Llm`]: a read that waits longer than `idle` for
/// the next bytes fails.
fn http_client(idle: Duration) -> Result<reqwest::Client, ErrorInfo> {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(idle)
        .build()
        .map_err(|error| {
            ErrorInfo::new(
                "provider_config",
                format!("cannot build the HTTP client: {error}"),
            )
        })
}

impl Llm {
    pub fn new(config: LlmConfig) -> Result<Self, ErrorInfo> {
        let stream_idle = Duration::from_secs(crate::settings::DEFAULT_STREAM_IDLE_SECONDS);
        let client = http_client(stream_idle)?;
        let deepai = config.auth == AuthKind::DeepAi;
        Ok(Self {
            stream_idle,
            client,
            config,
            deepai,
            catalog_entry: tokio::sync::OnceCell::new(),
            catalog_window: tokio::sync::OnceCell::new(),
            catalog_output: tokio::sync::OnceCell::new(),
            bytes_per_token: std::sync::Mutex::new(std::collections::HashMap::new()),
            siblings: std::sync::Mutex::new(std::collections::HashMap::new()),
            codex_client_version: None,
            account: None,
            route: None,
            rests: None,
            token_url: None,
            modes: Modes::default(),
        })
    }

    /// Asks for `modes` in every request; a model of another provider kind
    /// ignores the ones it has no field for.
    pub fn with_modes(mut self, modes: Modes) -> Self {
        self.modes = modes;
        self
    }

    /// Chooses the account of a sign-in kind per request from its
    /// provider's pool ([`crate::pool`]) instead of one fixed account.
    pub(crate) fn with_route(mut self, route: Option<crate::pool::Route>) -> Self {
        self.route = route;
        self
    }

    /// Notes in `rests` how the requests on the provider `id` go, for the
    /// combos.
    pub(crate) fn with_rests(
        mut self,
        rests: std::sync::Arc<crate::combo::Rests>,
        id: &str,
    ) -> Self {
        self.rests = Some((rests, id.to_string()));
        self
    }

    /// Notes that this model could not answer.
    pub(crate) fn failed(&self, error: &ErrorInfo) {
        if let (Some((rests, id)), Some(rest)) = (&self.rests, error.elsewhere_ms) {
            rests.failed(id, &self.config.model, rest);
        }
    }

    /// Refreshes sign-ins at `token_url` instead of the provider's token
    /// endpoint.
    pub fn with_token_url(mut self, token_url: Option<String>) -> Self {
        self.token_url = token_url;
        self
    }

    /// Signs in with the stored account `account` of a sign-in kind instead
    /// of the only usable one (`oauth::choose_account`).
    pub fn with_account(mut self, account: Option<String>) -> Self {
        self.account = account;
        self
    }

    /// Asks the ChatGPT models endpoint as `version` instead of the version
    /// that sees the whole roster.
    pub fn with_codex_client_version(mut self, version: Option<String>) -> Self {
        self.codex_client_version = version;
        self
    }

    /// Fails a request whose answer sends nothing for `idle`, waiting for
    /// its start or in the middle of it, instead of waiting forever.
    pub fn with_stream_idle(mut self, idle: Duration) -> Result<Self, ErrorInfo> {
        self.client = http_client(idle)?;
        self.stream_idle = idle;
        Ok(self)
    }

    /// The configured model.
    /// The provider as logged: the account kind for sign-in providers, else
    /// the API format and the endpoint's host.
    pub(crate) fn provider_label(&self) -> String {
        if self.config.auth != AuthKind::ApiKey {
            return self.config.auth.store_name().to_string();
        }
        let format = match self.config.provider {
            ProviderKind::OpenAi => "openai",
            ProviderKind::Anthropic => "anthropic",
            ProviderKind::Responses => "responses",
        };
        match reqwest::Url::parse(&self.config.base_url)
            .ok()
            .and_then(|url| url.host_str().map(str::to_string))
        {
            Some(host) => format!("{format}@{host}"),
            None => format.to_string(),
        }
    }

    /// How requests to this provider are paid for, as the catalog shows it.
    pub(crate) fn billing(&self) -> &'static str {
        match self.config.auth {
            AuthKind::ApiKey => "api",
            AuthKind::DeepAi => "theos",
            AuthKind::ClaudeOauth | AuthKind::GptOauth | AuthKind::MuseSubscription => {
                "plan_included"
            }
        }
    }

    /// The Theos one DeepAI request to `model` costs, from the model list
    /// this process already read; nothing is fetched.
    pub(crate) async fn theos_rate(&self, model: &str) -> Option<String> {
        if !self.deepai {
            return None;
        }
        let (account, _) = self.signed_in().await.ok()?;
        self.deepai_session(&account)
            .kept_catalog()?
            .into_iter()
            .find(|entry| entry.id == model)?
            .theos_per_request
    }

    pub(crate) fn http(&self) -> &reqwest::Client {
        &self.client
    }

    /// The plan of a Claude sign-in (`rate_limit_tier`, else the
    /// organization type, of `/api/oauth/profile`); `None` for other
    /// providers or when it cannot be read.
    pub(crate) async fn claude_plan(&self) -> Option<String> {
        claude_plan_of(&self.claude_get("api/oauth/profile", &[]).await?)
    }

    /// The badges of Claude's model list for this account, by model id, as
    /// Claude Code reads them (`/api/model_selector/cc`); empty for other
    /// providers or when they cannot be read.
    pub(crate) async fn claude_badges(&self) -> HashMap<String, Value> {
        let Some(list) = self.claude_selector().await else {
            return HashMap::new();
        };
        let mut badges = claude_badges_of(&list);
        let refused = CYBER_VERIFICATION
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            .and_then(cvp_badge);
        if let Some(badge) = refused {
            for model in claude_selector_models(&list) {
                if let Some(id) = model.get("id").and_then(Value::as_str) {
                    badges
                        .entry(id.to_string())
                        .or_insert_with(|| badge.clone());
                }
            }
        }
        badges
    }

    /// The models Claude's served model list offers fast mode for.
    async fn claude_fast_models(&self) -> std::collections::HashSet<String> {
        self.claude_selector()
            .await
            .map(|list| claude_fast_of(&list))
            .unwrap_or_default()
    }

    /// The model list Claude serves to Claude Code's terminal client;
    /// `None` without a Claude sign-in or when it cannot be read.
    async fn claude_selector(&self) -> Option<Value> {
        self.claude_get(
            &format!("api/model_selector/{CLAUDE_SURFACE}"),
            &[("anthropic-client-platform", "claude_code_cli")],
        )
        .await
    }

    /// The JSON answer of a Claude OAuth `GET` of `path` with `headers`
    /// besides the sign-in's; `None` without a Claude sign-in or when it
    /// cannot be read.
    async fn claude_get(&self, path: &str, headers: &[(&str, &str)]) -> Option<Value> {
        if self.config.auth != AuthKind::ClaudeOauth {
            return None;
        }
        let credential = self.credential().await.ok()?;
        let mut request = self
            .client
            .get(self.url(path))
            .timeout(MODELS_TIMEOUT)
            .bearer_auth(&credential.access)
            .header("anthropic-beta", "oauth-2025-04-20");
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let response = request.send().await.ok()?;
        if !response.status().is_success() {
            return None;
        }
        serde_json::from_str(&read_bounded_body(response).await.ok()?).ok()
    }

    pub(crate) fn model(&self) -> &str {
        &self.config.model
    }

    /// Bytes per input token this model measured on `thread`'s latest
    /// request; `None` before any request of the thread reported its size.
    pub(crate) fn bytes_per_token(&self, thread: i64) -> Option<f64> {
        self.bytes_per_token
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&thread)
            .copied()
    }

    /// Records that a request of `thread` of `bytes` measured `input` tokens.
    pub(crate) fn measured(&self, thread: i64, bytes: u64, input: u64) {
        if bytes > 0 && input > 0 {
            self.bytes_per_token
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .insert(thread, bytes as f64 / input as f64);
        }
    }

    /// The kept client for `model` on the same provider and credential.
    pub(crate) fn sibling(&self, model: &str) -> Result<std::sync::Arc<Llm>, ErrorInfo> {
        let mut siblings = self
            .siblings
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(sibling) = siblings.get(model) {
            return Ok(sibling.clone());
        }
        let sibling = std::sync::Arc::new(self.with_model(model)?);
        siblings.insert(model.to_string(), sibling.clone());
        Ok(sibling)
    }

    /// A client for `model` on the same provider and credential.
    pub(crate) fn with_model(&self, model: &str) -> Result<Self, ErrorInfo> {
        Self::new(LlmConfig {
            model: model.to_string(),
            ..self.config.clone()
        })?
        .with_codex_client_version(self.codex_client_version.clone())
        .with_stream_idle(self.stream_idle)
        .map(|llm| {
            llm.with_account(self.account.clone())
                .with_route(self.route.clone())
                .with_token_url(self.token_url.clone())
        })
    }

    /// Whether the provider is a DeepAI account, which has its own tool
    /// review service.
    pub(crate) fn is_deepai(&self) -> bool {
        self.deepai
    }

    /// Sends `body` to the DeepAI account's tool review endpoint and returns
    /// its JSON answer.
    pub(crate) async fn deepai_review(&self, body: &Value) -> Result<Value, ErrorInfo> {
        if !self.deepai {
            return Err(ErrorInfo::new(
                "provider_config",
                "the provider is not DeepAI",
            ));
        }
        let (account, credential) = self.signed_in().await?;
        let session = self.deepai_session(&account);
        let api_key = deepai_api_key(&credential)?;
        let request = self
            .client
            .post(self.url("review_tool"))
            .timeout(Duration::from_secs(15))
            .header("content-type", "application/json")
            .json(body);
        let response = session
            .headers(request, &api_key)
            .await
            .send()
            .await
            .map_err(|error| ErrorInfo::new("provider_http", format!("request failed: {error}")))?;
        require_success(response)
            .await?
            .json::<Value>()
            .await
            .map_err(|error| {
                ErrorInfo::new("provider_response", format!("unreadable review: {error}"))
            })
    }

    /// Starts a streaming completion of one user prompt.
    pub async fn chat(&self, prompt: &str) -> Result<ChatStream, ErrorInfo> {
        let conversation = Conversation {
            system: None,
            messages: vec![Message {
                id: "prompt".to_string(),
                body: Body::User {
                    from: Speaker::Person,
                    parts: vec![prompt.to_string()],
                    images: Vec::new(),
                },
            }],
        };
        self.converse(&conversation, &[]).await
    }

    /// Starts a streaming completion of `conversation` offering `tools`. Text
    /// arrives through [`ChatStream::next`]; the whole turn, tool calls
    /// included, through [`ChatStream::assistant`].
    pub async fn converse(
        &self,
        conversation: &Conversation,
        tools: &[ToolSpec],
    ) -> Result<ChatStream, ErrorInfo> {
        self.start_with(conversation, tools, None, None, None).await
    }

    /// Like [`Self::converse`], with the answer cut at `cap` tokens
    /// (Anthropic `max_tokens`, Responses `max_output_tokens`, Chat
    /// Completions `max_tokens`) and, with `choice`, the model told whether
    /// it may, must or must not call one of `tools` (`tool_choice`). A
    /// thinking budget that does not fit below the cap is left out. DeepAI's
    /// service takes no cap.
    pub(crate) async fn converse_capped(
        &self,
        conversation: &Conversation,
        tools: &[ToolSpec],
        choice: Option<ToolChoice>,
        cap: u64,
    ) -> Result<ChatStream, ErrorInfo> {
        self.start_with(conversation, tools, None, Some(cap), choice)
            .await
    }

    /// Like [`Self::converse`] without tools, asking for an answer in the
    /// JSON shape of `output` (Chat Completions `response_format`, Responses
    /// `text.format`; Anthropic has no such field, so its answer follows the
    /// instructions only).
    pub async fn converse_json(
        &self,
        conversation: &Conversation,
        output: &JsonOutput,
    ) -> Result<ChatStream, ErrorInfo> {
        self.start_with(conversation, &[], Some(output), None, None)
            .await
    }

    /// The model this client asks, as an assistant turn's origin.
    /// Whether `other` is reached with the same sign-in, so that a block of
    /// one's account holds for the other too.
    pub(crate) fn same_account(&self, other: &Self) -> bool {
        self.config.auth == other.config.auth && self.config.base_url == other.config.base_url
    }

    pub(crate) fn origin(&self) -> crate::conversation::Origin {
        crate::conversation::Origin {
            format: self.config.provider,
            model: self.config.model.clone(),
        }
    }

    async fn start_with(
        &self,
        conversation: &Conversation,
        tools: &[ToolSpec],
        output: Option<&JsonOutput>,
        cap: Option<u64>,
        choice: Option<ToolChoice>,
    ) -> Result<ChatStream, ErrorInfo> {
        let started = self
            .start_once(conversation, tools, output, cap, choice)
            .await;
        match (&started, &self.rests) {
            (Err(error), _) => self.failed(error),
            (Ok(_), Some((rests, id))) => rests.answered(id, &self.config.model),
            (Ok(_), None) => {}
        }
        started
    }

    async fn start_once(
        &self,
        conversation: &Conversation,
        tools: &[ToolSpec],
        output: Option<&JsonOutput>,
        cap: Option<u64>,
        choice: Option<ToolChoice>,
    ) -> Result<ChatStream, ErrorInfo> {
        let started = Instant::now();
        let format = self.config.provider;
        let mut aliases = Vec::new();
        let body = if self.deepai {
            Value::Null
        } else {
            let effort = self.effort().await;
            if self.config.auth == AuthKind::MuseSubscription {
                aliases = muse_aliases(tools);
            }
            let (aliased_conversation, aliased_tools);
            let (conversation, tools) = if aliases.is_empty() {
                (conversation, tools)
            } else {
                aliased_conversation = alias_conversation(conversation, &aliases);
                aliased_tools = alias_tools(tools, &aliases);
                (&aliased_conversation, aliased_tools.as_slice())
            };
            let mut body = request_body(format, &self.config, effort, conversation, tools, output)?;
            let program = self.cyber_program().await;
            apply_modes(&mut body, format, self.modes.fast, program.as_deref());
            if format == ProviderKind::Anthropic {
                if let Some(limit) = self.output_limit().await {
                    crate::reasoning::raise_anthropic_max(&mut body, limit);
                }
            }
            if let Some(cap) = cap {
                cap_output(&mut body, format, cap);
            }
            if let Some(choice) = choice {
                tool_choice(&mut body, format, choice);
            }
            body
        };
        let attempt = |account: Option<String>| {
            let body = &body;
            async move {
                if self.deepai {
                    self.deepai_chat(account.as_deref(), conversation, tools, output, choice)
                        .await
                } else {
                    let response = self.send(account.as_deref(), body).await?;
                    Ok(ChatStream::new(
                        format,
                        &self.config.model,
                        response,
                        self.stream_idle,
                    ))
                }
            }
        };
        let mut stream = match &self.route {
            None => attempt(self.account.clone())
                .await
                .map_err(Attempt::error)?,
            Some(route) => self.start_routed(route, attempt).await?,
        };
        stream.aliases = aliases;
        stream.started = started;
        stream.provider = self.provider_label();
        Ok(stream)
    }

    /// Starts an answer on the account the pool chooses. A refusal the
    /// pool retries ([`crate::pool::Outcome::retry`]) is sent again once,
    /// on the same account after a short wait or on the account the pool
    /// chooses next when that is another one: nothing of the answer was
    /// streamed.
    async fn start_routed<F, Fut>(
        &self,
        route: &crate::pool::Route,
        attempt: F,
    ) -> Result<ChatStream, ErrorInfo>
    where
        F: Fn(Option<String>) -> Fut,
        Fut: std::future::Future<Output = Result<ChatStream, Attempt>>,
    {
        use crate::pool::Retry;
        let thread = crate::pool::current_thread();
        let model = self.config.model.as_str();
        let threshold = route.rules.host_circuit_threshold;
        let mut refused: Option<(String, ErrorInfo)> = None;
        let mut moved = false;
        let mut same_tried = false;
        let mut again: Option<(String, Vec<crate::pool::Member>)> = None;
        loop {
            let (account, members) = match again.take() {
                Some(same) => same,
                None => self
                    .pick(route, thread)
                    .await
                    .map_err(|error| Attempt::Unsent(error).error())?,
            };
            if let Some((_, error)) = refused.take_if(|(first, _)| *first == account) {
                return Err(error);
            }
            let record = |outcome: crate::pool::Outcome| {
                let ctx = route.ctx(&members, model, crate::pool::now_ms());
                let account = account.clone();
                async move {
                    route.pool.note_host(&route.host, threshold, &outcome);
                    route.pool.record(&ctx, &account, thread, &outcome).await
                }
            };
            match attempt(Some(account.clone())).await {
                Ok(mut stream) => {
                    record(crate::pool::Outcome::answered()).await;
                    stream.ticket = Some(Ticket {
                        route: route.clone(),
                        store: self.store_path().ok(),
                        account,
                        model: model.to_string(),
                        thread,
                    });
                    return Ok(stream);
                }
                Err(unsent @ Attempt::Unsent(_)) => return Err(unsent.error()),
                Err(Attempt::Broken(error)) => {
                    record(crate::pool::Outcome::Broken(error.message.clone())).await;
                    return Err(Attempt::Broken(error).error());
                }
                Err(Attempt::Unreachable { error, code }) => {
                    record(crate::pool::Outcome::Unreachable {
                        message: error.message.clone(),
                        code: code.clone(),
                    })
                    .await;
                    return Err(Attempt::Unreachable { error, code }.error());
                }
                Err(Attempt::Refused { error, outcome }) => {
                    let retry = outcome.retry(&route.kind, crate::pool::now_ms());
                    let error = Attempt::Refused {
                        error,
                        outcome: outcome.clone(),
                    }
                    .error();
                    record(*outcome).await;
                    let usable = members.iter().filter(|member| member.usable()).count();
                    let wait = match retry {
                        Retry::Same(wait) if !same_tried && !moved && usable > 1 => Some(wait),
                        Retry::SameThenOther(wait) if !same_tried && !moved => Some(wait),
                        _ => None,
                    };
                    if let Some(wait) = wait {
                        same_tried = true;
                        tokio::time::sleep(Duration::from_millis(wait)).await;
                        again = Some((account, members));
                        continue;
                    }
                    if moved || !matches!(retry, Retry::Other | Retry::SameThenOther(_)) {
                        return Err(error);
                    }
                    moved = true;
                    refused = Some((account, error));
                }
            }
        }
    }

    /// The accounts of the route's provider kind; of a static-key provider,
    /// those that hold a key.
    fn route_accounts(
        &self,
        route: &crate::pool::Route,
    ) -> Result<Vec<crate::oauth::Account>, ErrorInfo> {
        let accounts = crate::oauth::Store::load(self.store_path()?)
            .map(|store| store.accounts(&route.kind))
            .map_err(|error| ErrorInfo::new("provider_config", error))?;
        if self.config.auth != AuthKind::ApiKey {
            return Ok(accounts);
        }
        let keys: Vec<crate::oauth::Account> = accounts
            .into_iter()
            .filter(|account| account.has_key)
            .collect();
        if keys.is_empty() {
            return Err(ErrorInfo::new(
                "provider_unconfigured",
                format!(
                    "no API key is stored for the provider {}; run `inocode-server key set {}`",
                    route.provider, route.provider
                ),
            ));
        }
        Ok(keys)
    }

    /// The account the pool chooses for a request of `thread`, with the
    /// accounts it chose from; the usage reads the pool asks for are
    /// started. While the provider's host circuit is open nothing is sent.
    async fn pick(
        &self,
        route: &crate::pool::Route,
        thread: Option<crate::store::SessionId>,
    ) -> Result<(String, Vec<crate::pool::Member>), ErrorInfo> {
        if let Err(seconds) = route
            .pool
            .admit_host(&route.host, route.rules.host_circuit_threshold)
        {
            return Err(ErrorInfo::new(
                "provider_unreachable",
                format!(
                    "the host of the provider {} could not be reached several times in a row; \
                     trying again in {seconds} s",
                    route.provider
                ),
            ));
        }
        let accounts = self.route_accounts(route)?;
        let unavailable = |accounts: &[crate::oauth::Account]| {
            crate::oauth::choose_account(&route.kind, accounts, route.pinned.as_deref())
                .err()
                .unwrap_or_else(|| {
                    ErrorInfo::new(
                        "account_unavailable",
                        format!(
                            "no {} account can be used; see /accounts status",
                            route.kind
                        ),
                    )
                })
        };
        if let Some(pinned) = &route.pinned {
            if !accounts.iter().any(|account| &account.id == pinned) {
                return Err(unavailable(&accounts));
            }
        }
        let members: Vec<crate::pool::Member> =
            accounts.iter().map(crate::pool::Member::of).collect();
        let ctx = route.ctx(&members, &self.config.model, crate::pool::now_ms());
        let (chosen, due) = route.pool.choose(&ctx, thread).await;
        self.read_usage_of(route, due);
        match chosen {
            Some(account) => Ok((account, members)),
            None => Err(unavailable(&accounts)),
        }
    }

    /// The account requests outside the answer (models, usage, review)
    /// use: the fixed one, else the current thread's, else the one a new
    /// thread would get; `None` without a pool.
    async fn current_account(&self) -> Result<Option<String>, ErrorInfo> {
        if self.account.is_some() {
            return Ok(self.account.clone());
        }
        let Some(route) = &self.route else {
            return Ok(None);
        };
        let accounts = self.route_accounts(route)?;
        let members: Vec<crate::pool::Member> =
            accounts.iter().map(crate::pool::Member::of).collect();
        if let Some(thread) = crate::pool::current_thread() {
            if let Some(bound) = route.pool.bound(&route.provider, thread).await {
                if members.iter().any(|member| member.id == bound) {
                    return Ok(Some(bound));
                }
            }
        }
        let ctx = route.ctx(&members, &self.config.model, crate::pool::now_ms());
        match route.pool.peek(&ctx).await {
            Some(account) => Ok(Some(account)),
            None => crate::oauth::choose_account(&route.kind, &accounts, route.pinned.as_deref())
                .map(Some),
        }
    }

    /// The static key of `account` of the route's provider, else the key
    /// the client was made with.
    fn api_key_of(&self, account: Option<&str>) -> Result<String, ErrorInfo> {
        let (Some(account), Some(route)) = (account, &self.route) else {
            return Ok(self.config.api_key.clone());
        };
        crate::oauth::Store::load(self.store_path()?)
            .map_err(|error| ErrorInfo::new("provider_config", error))?
            .account_credential(&route.kind, account)
            .and_then(|credential| credential.api_key.clone())
            .filter(|key| !key.trim().is_empty())
            .ok_or_else(|| {
                ErrorInfo::new(
                    "provider_unconfigured",
                    format!(
                        "the key {account} of the provider {} is no longer stored",
                        route.provider
                    ),
                )
            })
    }

    /// Reads the usage of `accounts` in the background for the pool.
    fn read_usage_of(&self, route: &crate::pool::Route, accounts: Vec<String>) {
        let readable = matches!(
            self.config.auth,
            AuthKind::ClaudeOauth | AuthKind::GptOauth | AuthKind::MuseSubscription
        );
        let Ok(path) = self.store_path() else {
            return;
        };
        for account in accounts {
            let pool = std::sync::Arc::clone(&route.pool);
            let kind = route.kind.clone();
            let provider = route.provider.clone();
            if !readable {
                tokio::spawn(async move { pool.read_done(&kind, &account, None).await });
                continue;
            }
            let client = self.client.clone();
            let config = self.config.clone();
            let path = path.clone();
            let token_url = self.token_url.clone();
            tokio::spawn(async move {
                let usage = match crate::oauth::fresh(
                    path,
                    config.auth,
                    Some(&account),
                    token_url.as_deref(),
                )
                .await
                {
                    Ok((_, credential)) => read_usage(&client, &config, &credential).await.ok(),
                    Err(_) => None,
                };
                let quota = usage
                    .as_ref()
                    .and_then(|usage| crate::pool::usage_quota(usage, crate::pool::now_ms()));
                if let Some(quota) = &quota {
                    pool.keep_for_stats(&provider, &account, quota);
                }
                pool.read_done(&kind, &account, quota).await;
            });
        }
    }

    /// Sends `body` on `account` (the fixed or only account when `None`)
    /// and returns the answer once its status is a success.
    async fn send(
        &self,
        account: Option<&str>,
        body: &Value,
    ) -> Result<reqwest::Response, Attempt> {
        let key = match self.config.auth {
            AuthKind::ApiKey => self.api_key_of(account).map_err(Attempt::Unsent)?,
            _ => String::new(),
        };
        let (request, signed_in) = match self.config.provider {
            ProviderKind::OpenAi => (self.openai_request(&key, body), None),
            ProviderKind::Anthropic => self
                .anthropic_request(account, &key, body)
                .await
                .map_err(Attempt::Unsent)?,
            ProviderKind::Responses => self
                .responses_request(account, &key, body)
                .await
                .map_err(Attempt::Unsent)?,
        };
        let response = request.send().await.map_err(|error| {
            let failed = ErrorInfo::new("provider_http", format!("request failed: {error}"));
            match unreachable_code(&error) {
                Some(code) => Attempt::Unreachable {
                    error: failed,
                    code,
                },
                None => Attempt::Broken(failed),
            }
        })?;
        self.answered(account, signed_in.as_ref(), response).await
    }

    /// The answer of a request on `account` signed in with `signed_in`:
    /// its usage headers go to the pool; an error status becomes a refusal,
    /// after a refused credential was refreshed or marked.
    async fn answered(
        &self,
        account: Option<&str>,
        signed_in: Option<&Credential>,
        mut response: reqwest::Response,
    ) -> Result<reqwest::Response, Attempt> {
        if let (Some(route), Some(account)) = (&self.route, account) {
            route.observe(account, response.headers());
        }
        let status = response.status().as_u16();
        if response.status().is_success() {
            return Ok(response);
        }
        let headers = response.headers().clone();
        let header = |name: &str| {
            headers
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::to_string)
        };
        let retry_after = header("retry-after");
        let body = error_body(&mut response).await;
        let kind = match &self.route {
            Some(route) => route.kind.clone(),
            None => self.config.auth.store_name().to_string(),
        };
        let refusal = crate::pool::refusal(&kind, status, &header, &body, crate::pool::now_ms());
        let resets = match refusal {
            crate::pool::Refusal::Family => crate::pool::family_resets(&header),
            _ => crate::pool::refusal_resets(&header),
        };
        let denial = status == 403 && crate::pool::names_denial(&body);
        if let Some(credential) = signed_in {
            match status {
                401 => self.refused(account, credential).await,
                // Reference `isAccountRefusal`: an Anthropic 403 is no
                // verdict on the sign-in. DeepAI answers a missing sign-in
                // with 401 and an empty Theos balance with 403.
                403 if !denial
                    && !matches!(self.config.auth, AuthKind::ClaudeOauth | AuthKind::DeepAi) =>
                {
                    self.mark_refused(account).await
                }
                _ => {}
            }
        }
        let message = format!("provider returned HTTP {status}: {}", snippet(&body));
        let code = match serde_json::from_str::<Value>(&body) {
            Ok(body) if safety_block(&body) => REFUSED,
            _ => "provider_http",
        };
        Err(Attempt::Refused {
            error: ErrorInfo::new(code, message.clone()),
            outcome: Box::new(crate::pool::Outcome::Status {
                status,
                retry_after,
                resets,
                denial,
                refusal,
                message,
            }),
        })
    }

    /// The effort to send: the configured one, else the model's catalog
    /// default, else [`crate::reasoning::FALLBACK_EFFORT`]. Only the ChatGPT
    /// roster publishes defaults, so only it is consulted; a failed lookup
    /// counts as no catalog.
    pub(crate) async fn effort(&self) -> crate::reasoning::Effort {
        if let Some(effort) = self.config.reasoning.effort {
            return effort;
        }
        self.chatgpt_entry()
            .await
            .and_then(|model| crate::reasoning::Effort::parse(model.default_reasoning.as_deref()?))
            .unwrap_or(crate::reasoning::FALLBACK_EFFORT)
    }

    /// The configured model's entry in the ChatGPT model list; `None` for
    /// other kinds and when the list cannot be read or lacks the model.
    async fn chatgpt_entry(&self) -> Option<&ModelInfo> {
        if self.config.auth != AuthKind::GptOauth {
            return None;
        }
        self.catalog_entry
            .get_or_init(|| async {
                let models = self.models().await.ok()?;
                models
                    .into_iter()
                    .find(|model| model.id == self.config.model)
            })
            .await
            .as_ref()
    }

    /// The cyber access program to ask for, as the ChatGPT model list offers
    /// them for the model: with Daybreak on, the first of `daybreak_blue` and
    /// `daybreak_red`; with it off, `standard`; a model offered only Daybreak
    /// programs gets its Daybreak program either way. `None` when the list
    /// names no programs for the model.
    async fn cyber_program(&self) -> Option<String> {
        let offered = self.chatgpt_entry().await?.access_programs.as_ref()?;
        // The model list may write a program as `daybreakBlue` or `daybreak_blue`.
        let has = |name: &str| {
            let name = name.replace('_', "");
            offered
                .iter()
                .any(|offer| offer.replace('_', "").eq_ignore_ascii_case(&name))
        };
        let daybreak = DAYBREAK_PROGRAMS.into_iter().find(|program| has(program));
        match (self.modes.daybreak, has("standard")) {
            (false, true) => Some("standard"),
            _ => daybreak,
        }
        .map(str::to_string)
    }

    /// Input tokens the configured model accepts, as its provider's model
    /// list states; `None` when the list does not say or cannot be read.
    pub async fn context_window(&self) -> Option<u64> {
        *self
            .catalog_window
            .get_or_init(|| async {
                let models = self.models().await.ok()?;
                models
                    .into_iter()
                    .find(|model| model.id == self.config.model)?
                    .context_window
            })
            .await
    }

    /// Output tokens the configured model may produce in one answer: the
    /// provider's model list (Anthropic `max_tokens`), else, for
    /// api.anthropic.com only, models.dev's `anthropic` entry; `None` when
    /// neither says (docs/evidence/output-limit.md).
    async fn output_limit(&self) -> Option<u64> {
        *self
            .catalog_output
            .get_or_init(|| async {
                let listed = match self.models().await {
                    Ok(models) => models
                        .into_iter()
                        .find(|model| model.id == self.config.model)
                        .and_then(|model| model.max_output),
                    Err(_) => None,
                };
                if listed.is_some()
                    || !destination(self.config.provider, &self.config).first_party_anthropic
                {
                    return listed;
                }
                let response = self.client.get(MODELS_DEV_URL).send().await.ok()?;
                if !response.status().is_success() {
                    return None;
                }
                let catalog: Value =
                    serde_json::from_str(&read_bounded_body(response).await.ok()?).ok()?;
                models_dev_output(&catalog, "anthropic", &self.config.model)
            })
            .await
    }

    /// Loads the credential for an OAuth kind, refreshing it first when it is
    /// expired. Static-key kinds never touch the store.
    async fn credential(&self) -> Result<Credential, ErrorInfo> {
        self.signed_in().await.map(|(_, credential)| credential)
    }

    /// [`Self::credential`] of [`Self::current_account`], with its account.
    async fn signed_in(&self) -> Result<(String, Credential), ErrorInfo> {
        let account = self.current_account().await?;
        self.credential_of(account.as_deref()).await
    }

    /// The credential of `account`, or of the only usable account when
    /// `None`, refreshed first when it has expired.
    async fn credential_of(
        &self,
        account: Option<&str>,
    ) -> Result<(String, Credential), ErrorInfo> {
        crate::oauth::fresh(
            self.store_path()?,
            self.config.auth,
            account,
            self.token_url.as_deref(),
        )
        .await
    }

    /// The DeepAI state of `account`, shared with every other client of
    /// this process that uses the same account.
    fn deepai_session(&self, account: &str) -> std::sync::Arc<crate::deepai::Session> {
        crate::deepai::Session::shared(
            self.config.auth_store_path.as_deref(),
            &self.config.base_url,
            account,
        )
    }

    fn store_path(&self) -> Result<std::path::PathBuf, ErrorInfo> {
        match &self.config.auth_store_path {
            Some(path) => Ok(path.clone()),
            None => crate::oauth::Store::default_path()
                .map_err(|error| ErrorInfo::new("provider_config", error)),
        }
    }

    /// After the model API refused the credential `rejected` of `account`
    /// (HTTP 401): a sign-in that refreshes is refreshed, which marks the
    /// account as needing a new sign-in when the refresh is refused too; a
    /// static key is marked at once. The request itself still fails.
    async fn refused(&self, account: Option<&str>, rejected: &Credential) {
        match self.config.auth {
            AuthKind::ApiKey => {}
            AuthKind::ClaudeOauth | AuthKind::GptOauth => {
                let Ok(path) = self.store_path() else {
                    return;
                };
                let _ = crate::oauth::renew(
                    path,
                    self.config.auth,
                    account,
                    &rejected.access,
                    self.token_url.as_deref(),
                )
                .await;
            }
            AuthKind::MuseSubscription | AuthKind::DeepAi => self.mark_refused(account).await,
        }
    }

    /// Marks `account` (the only usable one when `None`) as needing a new
    /// sign-in.
    async fn mark_refused(&self, account: Option<&str>) {
        let Ok(path) = self.store_path() else {
            return;
        };
        let name = self.config.auth.store_name();
        let chosen = match account {
            Some(account) => Some(account.to_string()),
            None => crate::oauth::Store::load(path.clone())
                .ok()
                .and_then(|store| store.choose(name, None).ok()),
        };
        if let Some(account) = chosen {
            let _ = crate::oauth::mark_needs_reauth(&path, name, &account);
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}/{}", self.config.base_url.trim_end_matches('/'), path)
    }

    /// Anthropic clients conventionally receive the base URL without `/v1`
    /// (the official SDK and `ANTHROPIC_BASE_URL` users set the host root, and
    /// the API path is `/v1/messages`). A base that ends in `/v1` — such as the
    /// OpenAI-style default `https://logfare.ai/v1` — is trimmed first so both
    /// forms reach the same endpoint.
    fn anthropic_url(&self) -> String {
        let base = self.config.base_url.trim_end_matches('/');
        let base = base.strip_suffix("/v1").unwrap_or(base);
        format!("{base}/v1/messages")
    }

    fn openai_request(&self, key: &str, body: &Value) -> reqwest::RequestBuilder {
        with_bearer(self.client.post(self.url("chat/completions")), key)
            .header("accept", "text/event-stream")
            .json(body)
    }

    async fn anthropic_request(
        &self,
        account: Option<&str>,
        key: &str,
        body: &Value,
    ) -> Result<(reqwest::RequestBuilder, Option<Credential>), ErrorInfo> {
        let destination = destination(ProviderKind::Anthropic, &self.config);
        let summary = self.config.reasoning.summary;
        let mut request = self.client.post(self.anthropic_url());
        let mut signed_in = None;
        let mut identified = None;
        if self.config.auth == AuthKind::ClaudeOauth {
            // OAuth bearers are only accepted with the beta opt-in and the
            // Claude Code identity block ahead of the conversation.
            let (_, credential) = self.credential_of(account).await?;
            let mut system = vec![json!({
                "type": "text",
                "text": crate::oauth::CLAUDE_CODE_SYSTEM_INSTRUCTION,
            })];
            if let Some(Value::Array(blocks)) = body.get("system") {
                system.extend(blocks.iter().cloned());
            }
            let mut copy = body.clone();
            copy["system"] = Value::Array(system);
            identified = Some(copy);
            let beta = std::iter::once(crate::oauth::CLAUDE_CODE_BETA.to_string())
                .chain(anthropic_betas(&destination, summary, body))
                .collect::<Vec<_>>()
                .join(",");
            request = request
                .bearer_auth(&credential.access)
                .header("anthropic-beta", beta);
            signed_in = Some(credential);
        } else {
            request = request.header("x-api-key", key);
            let betas = anthropic_betas(&destination, summary, body);
            if !betas.is_empty() {
                request = request.header("anthropic-beta", betas.join(","));
            }
        }
        let request = request
            .header("anthropic-version", ANTHROPIC_VERSION)
            .header("accept", "text/event-stream")
            .json(identified.as_ref().unwrap_or(body));
        Ok((request, signed_in))
    }

    /// The account's usage: rate-limit windows for the OAuth kinds, the
    /// Theos allowance for DeepAI. Static-key kinds have none.
    pub async fn usage(&self) -> Result<crate::Usage, ErrorInfo> {
        if self.deepai {
            let (account, credential) = self.signed_in().await?;
            let api_key = deepai_api_key(&credential)?;
            let theos = self
                .deepai_session(&account)
                .theos(&self.client, &self.config.base_url, &api_key)
                .await?;
            return Ok(crate::Usage {
                plan: None,
                windows: Vec::new(),
                theos: Some(theos),
                credits: None,
                reset_credits: None,
            });
        }
        if matches!(self.config.auth, AuthKind::ApiKey | AuthKind::DeepAi) {
            return Err(ErrorInfo::new(
                "provider_unsupported",
                "usage is only available for claude-oauth, gpt-oauth, muse-code, and deepai",
            ));
        }
        let credential = self.credential().await?;
        read_usage(&self.client, &self.config, &credential).await
    }

    /// Asks the ChatGPT backend about the rate-limit reset credits of
    /// `account`: with `spend`, spends one under that request id
    /// (`POST /wham/rate-limit-reset-credits/consume`, answered with a
    /// `code`), else lists them (`GET /wham/rate-limit-reset-credits`).
    /// The answer as the backend gives it. Only `gpt-oauth` has them.
    pub(crate) async fn reset_credits(
        &self,
        account: &str,
        spend: Option<&str>,
    ) -> Result<Value, WhamError> {
        if self.config.auth != AuthKind::GptOauth {
            return Err(WhamError::Unsent(ErrorInfo::new(
                "provider_unsupported",
                "rate-limit reset credits are only kept by gpt-oauth accounts",
            )));
        }
        let (_, credential) = self
            .credential_of(Some(account))
            .await
            .map_err(WhamError::Unsent)?;
        let account_id = chatgpt_account_id(&credential).map_err(WhamError::Unsent)?;
        let base = self.config.base_url.trim_end_matches('/');
        let backend = base.strip_suffix("/codex").unwrap_or(base);
        let url = format!("{backend}/wham/rate-limit-reset-credits");
        let request = match spend {
            Some(id) => self
                .client
                .post(format!("{url}/consume"))
                .json(&serde_json::json!({ "redeem_request_id": id })),
            None => self.client.get(url),
        };
        let mut response = request
            .timeout(RESET_CREDIT_TIMEOUT)
            .bearer_auth(&credential.access)
            .header("ChatGPT-Account-Id", account_id)
            .send()
            .await
            .map_err(|error| WhamError::Unknown(format!("request failed: {error}")))?;
        let status = response.status();
        if !status.is_success() {
            return Err(WhamError::Status(status.as_u16()));
        }
        let bytes = read_capped(&mut response, USAGE_BODY_MAX_BYTES)
            .await
            .map_err(|error| WhamError::Unknown(format!("stream failed: {error}")))?
            .ok_or_else(|| WhamError::Unknown("the answer is too large".to_string()))?;
        serde_json::from_slice(&bytes)
            .map_err(|_| WhamError::Unknown("the answer is not JSON".to_string()))
    }

    /// A DeepAI chat on `account` (the only usable one when `None`): the
    /// catalog picks the format, a metered model waits for the single
    /// metered slot, and every attempt renews the check-in first and waits
    /// out `session_busy` (reference `localTransport`).
    async fn deepai_chat(
        &self,
        account: Option<&str>,
        conversation: &Conversation,
        tools: &[ToolSpec],
        output: Option<&JsonOutput>,
        choice: Option<ToolChoice>,
    ) -> Result<ChatStream, Attempt> {
        let (account, credential) = self.credential_of(account).await.map_err(Attempt::Unsent)?;
        let session = self.deepai_session(&account);
        let api_key = deepai_api_key(&credential).map_err(Attempt::Unsent)?;
        let base = &self.config.base_url;
        let route = session
            .route(&self.client, base, &api_key, &self.config.model)
            .await
            .map_err(Attempt::Unsent)?;
        let slot = if route.metered {
            Some(session.metered_slot().await)
        } else {
            None
        };
        let (format, url) = if route.responses {
            (ProviderKind::Responses, self.responses_url())
        } else {
            (ProviderKind::OpenAi, self.url("chat/completions"))
        };
        let mut body = request_body(
            format,
            &self.config,
            self.effort().await,
            conversation,
            tools,
            output,
        )
        .map_err(Attempt::Unsent)?;
        if let Some(choice) = choice {
            tool_choice(&mut body, format, choice);
        }
        if let (Some(thread), Ok(store)) = (crate::pool::current_thread(), self.store_path()) {
            body["prompt_cache_key"] = json!(crate::deepai::thread_key(&store, thread.0));
        }
        let busy_until = Instant::now() + SESSION_BUSY_LIMIT;
        loop {
            session
                .ensure_checked_in(&self.client, base, &api_key)
                .await
                .map_err(Attempt::Unsent)?;
            let request = self
                .client
                .post(&url)
                .header("content-type", "application/json")
                .header("accept", "text/event-stream")
                .json(&body);
            let response = session
                .headers(request, &api_key)
                .await
                .send()
                .await
                .map_err(|error| {
                    Attempt::Broken(ErrorInfo::new(
                        "provider_http",
                        format!("request failed: {error}"),
                    ))
                })?;
            match crate::deepai::admission(response).await {
                crate::deepai::Admission::Answered(response) => {
                    let response = if response.status().as_u16() == 426 {
                        crate::deepai::require_lane(response)
                            .await
                            .map_err(Attempt::Unsent)?
                    } else {
                        self.answered(Some(&account), Some(&credential), response)
                            .await?
                    };
                    let mut stream =
                        ChatStream::new(format, &self.config.model, response, self.stream_idle);
                    stream.slot = slot;
                    return Ok(stream);
                }
                crate::deepai::Admission::Busy(_) if Instant::now() >= busy_until => {
                    return Err(Attempt::Unsent(ErrorInfo::new(
                        "provider_busy",
                        format!(
                            "the DeepAI session stayed busy for {} seconds",
                            SESSION_BUSY_LIMIT.as_secs()
                        ),
                    )))
                }
                crate::deepai::Admission::Busy(delay) => tokio::time::sleep(delay).await,
                crate::deepai::Admission::Refused(error) => return Err(Attempt::Unsent(error)),
            }
        }
    }

    /// The Responses backend of the ChatGPT/Codex and Meta Muse providers.
    /// The path is appended to the base as-is; the Muse registry base already
    /// carries `/v1`.
    fn responses_url(&self) -> String {
        self.url("responses")
    }

    async fn responses_request(
        &self,
        account: Option<&str>,
        key: &str,
        body: &Value,
    ) -> Result<(reqwest::RequestBuilder, Option<Credential>), ErrorInfo> {
        let request = self
            .client
            .post(self.responses_url())
            .header("accept", "text/event-stream");
        let mut signed_in = None;
        let request = match self.config.auth {
            AuthKind::ApiKey => with_bearer(request, key),
            // The Muse account token must never be sent to the model API
            // (measured 401); its minted key is the bearer.
            AuthKind::MuseSubscription => {
                let (_, credential) = self.credential_of(account).await?;
                let request = request
                    .bearer_auth(muse_api_key(&credential)?)
                    .header("user-agent", crate::oauth::MUSE_USER_AGENT)
                    .header("x-api-version", crate::oauth::MUSE_API_VERSION);
                signed_in = Some(credential);
                request
            }
            // The ChatGPT account access token is the bearer.
            _ => {
                let (_, credential) = self.credential_of(account).await?;
                let request = request.bearer_auth(&credential.access);
                let request = if self.config.auth == AuthKind::GptOauth {
                    request.header("chatgpt-account-id", chatgpt_account_id(&credential)?)
                } else {
                    request
                };
                signed_in = Some(credential);
                request
            }
        };
        Ok((request.json(body), signed_in))
    }

    /// The discovery endpoint for the configured kind, following the
    /// reference `buildModelsRequest`: OpenAI-style `{base}/models` for
    /// everything except Anthropic, whose endpoint is `{base}/v1/models`
    /// with the maximum page size. The ChatGPT backend additionally requires
    /// `client_version` on `/models`.
    fn models_url(&self) -> String {
        let base = self.config.base_url.trim_end_matches('/');
        match self.config.provider {
            ProviderKind::Anthropic => {
                let base = base.strip_suffix("/v1").unwrap_or(base);
                format!("{base}/v1/models?limit=1000")
            }
            ProviderKind::Responses if self.config.auth == AuthKind::GptOauth => {
                let base = base.strip_suffix("/models").unwrap_or(base);
                format!(
                    "{base}/models?client_version={}",
                    codex_client_version(self.codex_client_version.as_deref())
                )
            }
            _ => {
                // The reference `providerModelsUrl` also tolerates a base that
                // already ends in `/models`.
                let base = base.strip_suffix("/models").unwrap_or(base);
                format!("{base}/models")
            }
        }
    }

    /// Lists the models the configured endpoint advertises.
    pub async fn models(&self) -> Result<Vec<ModelInfo>, ErrorInfo> {
        if self.deepai {
            let (account, credential) = self.signed_in().await?;
            let api_key = deepai_api_key(&credential)?;
            let catalog = self
                .deepai_session(&account)
                .catalog(&self.client, &self.config.base_url, &api_key, true)
                .await?;
            return Ok(catalog
                .into_iter()
                .map(|model| ModelInfo {
                    id: model.id,
                    display_name: model.name,
                    owned_by: None,
                    reasoning_levels: None,
                    default_reasoning: None,
                    context_window: model.context_window,
                    max_output: None,
                    speed_tiers: None,
                    access_programs: None,
                    theos_per_request: model.theos_per_request,
                })
                .collect());
        }
        let mut request = self
            .client
            .get(self.models_url())
            .timeout(MODELS_TIMEOUT)
            .header("accept", "application/json");
        request = match (self.config.provider, self.config.auth) {
            (ProviderKind::Anthropic, AuthKind::ClaudeOauth) => {
                let credential = self.credential().await?;
                request
                    .bearer_auth(&credential.access)
                    .header("anthropic-beta", crate::oauth::CLAUDE_CODE_BETA)
            }
            (ProviderKind::Anthropic, _) => request.header("x-api-key", &self.config.api_key),
            (_, AuthKind::MuseSubscription) => {
                // The Meta account token is rejected by `/v1/models`; the
                // subscription key is the bearer, as for inference.
                let credential = self.credential().await?;
                request
                    .bearer_auth(muse_api_key(&credential)?)
                    .header("user-agent", crate::oauth::MUSE_USER_AGENT)
                    .header("x-api-version", crate::oauth::MUSE_API_VERSION)
            }
            (_, AuthKind::GptOauth) => {
                let credential = self.credential().await?;
                request
                    .bearer_auth(&credential.access)
                    .header("chatgpt-account-id", chatgpt_account_id(&credential)?)
            }
            _ => with_bearer(request, &self.config.api_key),
        };
        // Every Anthropic request carries the version header, including OAuth
        // (the API rejects discovery without it).
        if self.config.provider == ProviderKind::Anthropic {
            request = request.header("anthropic-version", ANTHROPIC_VERSION);
        }
        let response = request
            .send()
            .await
            .map_err(|error| ErrorInfo::new("provider_http", format!("request failed: {error}")))?;
        let response = require_success(response).await?;
        let body = read_bounded_body(response).await?;
        let value: Value = serde_json::from_str(&body).map_err(|error| {
            ErrorInfo::new(
                "provider_protocol",
                format!("invalid discovery payload: {error}"),
            )
        })?;
        let mut models = models_from_json(&value)?;
        if self.config.auth == AuthKind::ClaudeOauth {
            let fast = self.claude_fast_models().await;
            for model in &mut models {
                if fast.contains(&model.id) {
                    model.speed_tiers = Some(vec!["fast".into()]);
                }
            }
        }
        Ok(models)
    }
}

/// Tool names Meta refuses from a Muse Code subscription key when a request
/// declares them as functions: Muse Code's own builtins (HTTP 403
/// `client_attestation_denied`). List and renaming as in the opencodex fork
/// (ifokeev/opencodex `src/responses/muse-subscription-tool-alias.ts`,
/// measured against api.meta.ai on 2026-10-31).
const MUSE_BUILTIN_TOOLS: &[&str] = &[
    "add_memory",
    "apply_patch",
    "bash",
    "bash_input",
    "create_goal",
    "cron_create",
    "cron_delete",
    "cron_list",
    "edit_file",
    "edit_memory",
    "get_goal",
    "list_peer_sessions",
    "monitor",
    "powershell",
    "powershell_input",
    "read_file",
    "read_memory",
    "read_skill",
    "report_progress",
    "request_user_input",
    "search",
    "send_session_message",
    "shell",
    "snooze_reminder",
    "subagent_cancel",
    "subagent_read_result",
    "subagent_send_message",
    "subagent_spawn",
    "subagent_status",
    "subagent_wait",
    "update_goal",
    "update_plan",
    "web_fetch",
    "web_search",
    "work_list",
    "work_status",
    "work_stop",
    "workflow",
    "write_file",
    "write_todos",
];

/// (declared name, name to send) for each tool whose name is a Muse Code
/// builtin: `client_<name>`, made unique among the declared names.
fn muse_aliases(tools: &[ToolSpec]) -> Vec<(String, String)> {
    let mut taken: std::collections::HashSet<String> =
        tools.iter().map(|tool| tool.name.clone()).collect();
    let mut aliases = Vec::new();
    for tool in tools {
        if !MUSE_BUILTIN_TOOLS.contains(&tool.name.as_str()) {
            continue;
        }
        let base = format!("client_{}", tool.name);
        let mut sent = base.clone();
        let mut salt = 2;
        while taken.contains(&sent) {
            sent = format!("{base}_{salt}");
            salt += 1;
        }
        taken.insert(sent.clone());
        aliases.push((tool.name.clone(), sent));
    }
    aliases
}

fn sent_name<'a>(aliases: &'a [(String, String)], name: &'a str) -> &'a str {
    aliases
        .iter()
        .find(|(declared, _)| declared == name)
        .map_or(name, |(_, sent)| sent.as_str())
}

fn alias_tools(tools: &[ToolSpec], aliases: &[(String, String)]) -> Vec<ToolSpec> {
    tools
        .iter()
        .map(|tool| ToolSpec {
            name: sent_name(aliases, &tool.name).to_string(),
            ..tool.clone()
        })
        .collect()
}

/// The conversation with earlier calls and results under the names sent, so
/// replayed history matches the declared tools.
fn alias_conversation(conversation: &Conversation, aliases: &[(String, String)]) -> Conversation {
    let mut conversation = conversation.clone();
    for message in &mut conversation.messages {
        match &mut message.body {
            Body::Assistant { parts, .. } => {
                for part in parts {
                    if let AssistantPart::ToolCall { name, .. } = part {
                        *name = sent_name(aliases, name).to_string();
                    }
                }
            }
            Body::ToolResult { name, .. } => *name = sent_name(aliases, name).to_string(),
            _ => {}
        }
    }
    conversation
}

/// Why a request about reset credits gave no answer.
#[derive(Debug)]
pub(crate) enum WhamError {
    /// Nothing was sent: the account cannot ask, or has no usable sign-in.
    Unsent(ErrorInfo),
    /// The backend answered with this HTTP status.
    Status(u16),
    /// Sent, without a readable answer: what the backend did is not known.
    Unknown(String),
}

/// Reads one provider's usage payload.
type UsageParser = fn(&Value) -> Result<crate::Usage, ErrorInfo>;

/// The rate-limit windows of the account signed in with `credential` from
/// the usage endpoint of `config`'s sign-in kind (ChatGPT, Claude, Muse).
async fn read_usage(
    client: &reqwest::Client,
    config: &LlmConfig,
    credential: &Credential,
) -> Result<crate::Usage, ErrorInfo> {
    let base = config.base_url.trim_end_matches('/');
    let (request, parse): (reqwest::RequestBuilder, UsageParser) = match config.auth {
        AuthKind::GptOauth => {
            let backend = base.strip_suffix("/codex").unwrap_or(base);
            (
                client
                    .get(format!("{backend}/wham/usage"))
                    .timeout(USAGE_TIMEOUT)
                    .bearer_auth(&credential.access)
                    .header("ChatGPT-Account-Id", chatgpt_account_id(credential)?),
                crate::usage::from_wham,
            )
        }
        AuthKind::ClaudeOauth => {
            let host = base.strip_suffix("/v1").unwrap_or(base);
            let store = match &config.auth_store_path {
                Some(path) => path.clone(),
                None => crate::oauth::Store::default_path()
                    .map_err(|error| ErrorInfo::new("provider_config", error))?,
            };
            (
                client
                    .get(format!("{host}/api/oauth/usage"))
                    .timeout(USAGE_TIMEOUT)
                    .header("accept", "application/json, text/plain, */*")
                    .header("content-type", "application/json")
                    .header("user-agent", crate::claude_cli::user_agent(&store).await)
                    .header("anthropic-beta", CLAUDE_USAGE_BETA)
                    .bearer_auth(&credential.access),
                crate::usage::from_anthropic,
            )
        }
        AuthKind::MuseSubscription => {
            let token = credential.oauth_access_token.clone().ok_or_else(|| {
                ErrorInfo::new(
                    "provider_config",
                    "the stored Muse credential has no Meta account token; run the login again",
                )
            })?;
            let host = base.strip_suffix("/v1").unwrap_or(base);
            // No `onboard`: this is a read, and onboarding on a read would
            // change the user's account (reference `muse-key-quota.ts`).
            (
                client
                    .post(format!("{host}/muse-code/key"))
                    .timeout(MUSE_USAGE_TIMEOUT)
                    .header("accept", "application/json")
                    .header("content-type", "application/json")
                    .header("x-api-version", crate::oauth::MUSE_API_VERSION)
                    .bearer_auth(token)
                    .body("{}"),
                crate::usage::from_muse,
            )
        }
        AuthKind::ApiKey | AuthKind::DeepAi => {
            return Err(ErrorInfo::new(
                "provider_unsupported",
                "usage is only available for claude-oauth, gpt-oauth, muse-code, and deepai",
            ))
        }
    };
    let response = request
        .send()
        .await
        .map_err(|error| ErrorInfo::new("provider_http", format!("request failed: {error}")))?;
    let status = response.status();
    if !status.is_success() {
        // The body is not echoed: the Muse answer can carry its key.
        return Err(ErrorInfo::new(
            "provider_http",
            format!("the usage request returned HTTP {}", status.as_u16()),
        ));
    }
    let mut response = response;
    let bytes = read_capped(&mut response, USAGE_BODY_MAX_BYTES)
        .await
        .map_err(|error| ErrorInfo::new("provider_stream", format!("stream failed: {error}")))?
        .ok_or_else(|| ErrorInfo::new("provider_protocol", "the usage response is too large"))?;
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|_| ErrorInfo::new("provider_protocol", "the usage response is not JSON"))?;
    parse(&value)
}

impl Attempt {
    /// The failure, with whether another provider may answer the request.
    fn error(self) -> ErrorInfo {
        match self {
            // The credential is at fault, unless the request asks for what
            // the model does not do.
            Self::Unsent(error) => {
                let rest = (error.code != "provider_unsupported")
                    .then_some(crate::combo::CREDENTIAL_REST_MS);
                error.elsewhere(rest)
            }
            Self::Broken(error) | Self::Unreachable { error, .. } => {
                error.elsewhere(Some(crate::combo::REST_MS))
            }
            Self::Refused { error, .. } if error.code == REFUSED => error,
            Self::Refused { error, outcome } => {
                let rest = crate::combo::rest_after(&outcome, crate::pool::now_ms());
                error.elsewhere(rest)
            }
        }
    }
}

/// Why a request never reached its host, when the error proves it: the
/// name did not resolve, or the connection was refused or had no route
/// (reference `PRE_CONNECT_REACHABILITY_CODES`). A reset, a timeout or a
/// TLS failure may come after the host saw the request, so they are not.
fn unreachable_code(error: &reqwest::Error) -> Option<String> {
    if !error.is_connect() {
        return None;
    }
    let mut source: Option<&(dyn std::error::Error + 'static)> = std::error::Error::source(error);
    while let Some(current) = source {
        if let Some(io) = current.downcast_ref::<std::io::Error>() {
            let code = match io.kind() {
                std::io::ErrorKind::ConnectionRefused => Some("connection_refused"),
                std::io::ErrorKind::HostUnreachable => Some("host_unreachable"),
                std::io::ErrorKind::NetworkUnreachable => Some("network_unreachable"),
                std::io::ErrorKind::NetworkDown => Some("network_down"),
                _ => None,
            };
            if let Some(code) = code {
                return Some(code.to_string());
            }
        }
        // hyper-util names a failed name lookup this way; its error type
        // is not exported to match on.
        if current.to_string().starts_with("dns error") {
            return Some("dns".to_string());
        }
        source = current.source();
    }
    None
}

/// The pool's account of a started answer, so a failure of its stream
/// counts against that account.
struct Ticket {
    route: crate::pool::Route,
    store: Option<std::path::PathBuf>,
    account: String,
    model: String,
    thread: Option<crate::store::SessionId>,
}

/// The streaming request body of `conversation` in `format`. Responses
/// requests are stateless (`store: false`, reference `warmup.ts`), so the
/// reasoning comes back encrypted to be replayed on the next turn.
fn request_body(
    format: ProviderKind,
    config: &LlmConfig,
    effort: crate::reasoning::Effort,
    conversation: &Conversation,
    tools: &[ToolSpec],
    output: Option<&JsonOutput>,
) -> Result<Value, ErrorInfo> {
    let model = config.model.as_str();
    let mut body = match format {
        ProviderKind::OpenAi => conversation::to_chat_completions(conversation, model)?,
        ProviderKind::Anthropic => conversation::to_anthropic(conversation, model)?,
        ProviderKind::Responses => conversation::to_responses(conversation, model)?,
    };
    body.insert("model".into(), json!(model));
    body.insert("stream".into(), json!(true));
    if format == ProviderKind::OpenAi {
        // Without this, Chat Completions streams report no token usage.
        body.insert("stream_options".into(), json!({ "include_usage": true }));
    }
    if format == ProviderKind::Responses {
        body.insert("store".into(), json!(false));
        body.insert("include".into(), json!(["reasoning.encrypted_content"]));
    }
    crate::reasoning::apply(
        &mut body,
        &destination(format, config),
        effort,
        config.reasoning.summary,
    );
    if !tools.is_empty() {
        body.insert(
            "tools".into(),
            conversation::tool_definitions(format, tools)?,
        );
    }
    if let Some(output) = output {
        match format {
            ProviderKind::OpenAi => {
                body.insert(
                    "response_format".into(),
                    json!({
                        "type": "json_schema",
                        "json_schema": {
                            "name": output.name,
                            "strict": true,
                            "schema": output.schema,
                        },
                    }),
                );
            }
            ProviderKind::Responses => {
                body.insert(
                    "text".into(),
                    json!({
                        "format": {
                            "type": "json_schema",
                            "name": output.name,
                            "strict": true,
                            "schema": output.schema,
                        },
                    }),
                );
            }
            ProviderKind::Anthropic => {}
        }
    }
    Ok(Value::Object(body))
}

/// The betas a Messages request needs besides the sign-in's: the reasoning
/// display's, and fast mode's when the body asks for the fast speed.
fn anthropic_betas(
    destination: &crate::reasoning::Destination,
    summary: crate::reasoning::Summary,
    body: &Value,
) -> Vec<String> {
    crate::reasoning::anthropic_beta(destination, summary)
        .map(str::to_string)
        .into_iter()
        .chain((body.get("speed").is_some()).then(|| FAST_MODE_BETA.to_string()))
        .collect()
}

/// Puts `modes` in a request body: Claude's `speed`, the Responses
/// `service_tier` and the ChatGPT cyber access program.
fn apply_modes(body: &mut Value, format: ProviderKind, fast: bool, program: Option<&str>) {
    match format {
        ProviderKind::Anthropic if fast => body["speed"] = json!("fast"),
        ProviderKind::Responses => {
            if fast {
                body["service_tier"] = json!("priority");
            }
            if let Some(program) = program {
                body["access_programs"] = json!({ "cyber": program });
            }
        }
        _ => {}
    }
}

/// One request to a model as it is logged: when, for what, to whom, what it
/// cost in tokens and how long it took (docs/evidence/usage-log.md).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestRecord {
    /// Milliseconds since the Unix epoch at which the request was sent.
    pub at_ms: u64,
    /// What the request was for: `turn`, `explore`, `colleague`.
    pub purpose: &'static str,
    pub provider: String,
    pub model: String,
    pub usage: Option<TokenUsage>,
    /// From sending to the first text of the answer; `None` when the answer
    /// had no text (only tool calls).
    pub first_output_ms: Option<u64>,
    pub duration_ms: u64,
    /// `completed`, `failed`, or `stopped` when it was not read to the end.
    pub outcome: &'static str,
}

/// Tokens a provider reported for one request. `input` includes the
/// `cached` part.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TokenUsage {
    pub input: u64,
    pub output: u64,
    pub cached: u64,
}

/// A JSON Schema the answer must follow, in the strict subset (every
/// property required, no additional properties).
#[derive(Debug, Clone, PartialEq)]
pub struct JsonOutput {
    pub name: String,
    pub schema: Value,
}

/// What the reasoning rules need to know about a request's target.
fn destination(format: ProviderKind, config: &LlmConfig) -> crate::reasoning::Destination<'_> {
    crate::reasoning::Destination {
        format,
        auth: config.auth,
        model: &config.model,
        first_party_anthropic: config.base_url.contains("://api.anthropic.com"),
    }
}

/// `request` with the key as its bearer; without the header when the
/// provider is used without a key.
fn with_bearer(request: reqwest::RequestBuilder, key: &str) -> reqwest::RequestBuilder {
    if key.is_empty() {
        request
    } else {
        request.bearer_auth(key)
    }
}

/// The DeepAI account key, sent as `api-key`.
fn deepai_api_key(credential: &Credential) -> Result<String, ErrorInfo> {
    stored_api_key(credential, "DeepAI")
}

/// The Muse subscription key, the bearer of every Muse model request.
fn muse_api_key(credential: &Credential) -> Result<String, ErrorInfo> {
    stored_api_key(credential, "Muse")
}

fn stored_api_key(credential: &Credential, provider: &str) -> Result<String, ErrorInfo> {
    credential.api_key.clone().ok_or_else(|| {
        ErrorInfo::new(
            "provider_config",
            format!("the stored {provider} credential has no api_key; run the login again"),
        )
    })
}

/// The ChatGPT account the Codex backend routes a request to.
fn chatgpt_account_id(credential: &Credential) -> Result<String, ErrorInfo> {
    credential.account_id.clone().ok_or_else(|| {
        ErrorInfo::new(
            "provider_config",
            "the stored ChatGPT credential has no account id; run the login again",
        )
    })
}

/// One model advertised by the provider's discovery endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelInfo {
    pub id: String,
    pub display_name: Option<String>,
    pub owned_by: Option<String>,
    /// Reasoning efforts the provider lists for the model, as it writes
    /// them; `None` when it publishes no list.
    pub reasoning_levels: Option<Vec<String>>,
    /// The provider's default effort for the model.
    pub default_reasoning: Option<String>,
    /// Input tokens the model accepts, when the provider says.
    pub context_window: Option<u64>,
    /// Output tokens the model may produce in one answer, when the provider
    /// says.
    pub max_output: Option<u64>,
    /// Speed tiers besides the standard one (`fast`, `flex`), as the ChatGPT
    /// roster lists them.
    pub speed_tiers: Option<Vec<String>>,
    /// Access programs the model is offered under (the ChatGPT roster's
    /// cyber programs, such as Daybreak).
    pub access_programs: Option<Vec<String>>,
    /// DeepAI's Theos per request.
    pub theos_per_request: Option<String>,
}

/// The names in a roster field that lists names or objects with a name.
fn names_in(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| match item {
                    Value::String(name) => Some(name.clone()),
                    other => ["name", "id", "slug"]
                        .iter()
                        .find_map(|key| other.get(*key)?.as_str())
                        .map(str::to_string),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The speed tiers of a ChatGPT roster row: `priority` in `service_tiers`
/// or `fast` in `additional_speed_tiers` is the Fast tier; `flex` is Flex.
fn speed_tiers_of(item: &Value) -> Option<Vec<String>> {
    let mut tiers: Vec<String> = Vec::new();
    for name in names_in(item.get("service_tiers"))
        .into_iter()
        .chain(names_in(item.get("additional_speed_tiers")))
    {
        let tier = match name.as_str() {
            "priority" | "fast" => "fast",
            "flex" => "flex",
            _ => continue,
        };
        if !tiers.iter().any(|known| known == tier) {
            tiers.push(tier.to_string());
        }
    }
    (item.get("service_tiers").is_some() || item.get("additional_speed_tiers").is_some())
        .then_some(tiers)
}

/// The plan in a Claude OAuth profile.
/// The model list Claude serves to Claude Code's terminal client.
const CLAUDE_SURFACE: &str = "cc";

/// The models of the terminal client's surface in a served model list.
fn claude_selector_models(list: &Value) -> &[Value] {
    list.get("model_selector_config")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|config| config.get("id").and_then(Value::as_str) == Some(CLAUDE_SURFACE))
        .and_then(|config| config.get("models"))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

/// The models of a served model list that offer fast mode: a `fast_mode`
/// that is not `false` or `null`, or `fast_mode` among the `capabilities`.
fn claude_fast_of(list: &Value) -> std::collections::HashSet<String> {
    claude_selector_models(list)
        .iter()
        .filter(|model| {
            let field = model
                .get("fast_mode")
                .is_some_and(|value| !matches!(value, Value::Null | Value::Bool(false)));
            let capability = model
                .get("capabilities")
                .and_then(Value::as_array)
                .is_some_and(|names| names.iter().any(|name| name == "fast_mode"));
            field || capability
        })
        .filter_map(|model| Some(model.get("id")?.as_str()?.to_string()))
        .collect()
}

/// The Cyber Verification Program state the latest Claude refusal of this
/// process reported (`stop_details.cyber_verification`).
static CYBER_VERIFICATION: std::sync::Mutex<Option<Value>> = std::sync::Mutex::new(None);

/// The badge a refusal's `cyber_verification` state stands for, in the
/// words of Claude's apps: tier `c` Defense, `b` Red Team, `a` Specialized
/// (docs/evidence/model-catalog.md); `None` for a state it does not know.
fn cvp_badge(state: &Value) -> Option<Value> {
    let message = match state.get("type").and_then(Value::as_str)? {
        "active" => match state.get("tier").and_then(Value::as_str)? {
            "c" => "CVP: Defense Access",
            "b" => "CVP: Red Team Access",
            "a" => "CVP: Specialized Access",
            _ => return None,
        },
        "inactive" => match state.get("reason").and_then(Value::as_str) {
            Some("not_assigned_but_organization_approved") => "CVP: 組織は承認済み・役割なし",
            Some("retention_off") => "CVP: 無効（保持がオフ）",
            _ => "CVP: 未登録",
        },
        _ => return None,
    };
    Some(json!({ "message": message, "source": "refusal" }))
}

/// The `badge` of each model of a served model list, by model id.
fn claude_badges_of(list: &Value) -> HashMap<String, Value> {
    claude_selector_models(list)
        .iter()
        .filter_map(|model| {
            let id = model.get("id")?.as_str()?;
            let badge = model.get("badge").filter(|badge| badge.is_object())?;
            Some((id.to_string(), badge.clone()))
        })
        .collect()
}

fn claude_plan_of(profile: &Value) -> Option<String> {
    let organization = profile.get("organization")?;
    organization
        .get("rate_limit_tier")
        .or_else(|| organization.get("organization_type"))
        .and_then(Value::as_str)
        .filter(|plan| !plan.is_empty())
        .map(str::to_ascii_lowercase)
}

/// The community model catalog used when a provider's own list gives no
/// output limit.
const MODELS_DEV_URL: &str = "https://models.dev/api.json";

/// `limit.output` of `model` under `provider` in a models.dev catalog.
fn models_dev_output(catalog: &Value, provider: &str, model: &str) -> Option<u64> {
    catalog
        .get(provider)?
        .get("models")?
        .get(model)?
        .get("limit")?
        .get("output")?
        .as_u64()
        .filter(|&output| output > 0)
}

/// Extracts the model list from a discovery payload. OpenAI-style responses
/// carry `owned_by`, Anthropic's carry `display_name`, and the ChatGPT/Codex
/// roster uses `models` with `slug` rows gated by `supported_in_api` and
/// `visibility` (reference `parseAccountModels`). Entries without a usable id
/// are skipped, and a payload without a list is invalid.
fn models_from_json(value: &Value) -> Result<Vec<ModelInfo>, ErrorInfo> {
    let data = value
        .get("data")
        .and_then(Value::as_array)
        .or_else(|| value.get("models").and_then(Value::as_array))
        .ok_or_else(|| {
            ErrorInfo::new("provider_protocol", "discovery response has no model list")
        })?;
    Ok(data
        .iter()
        .filter_map(|item| {
            let id = item
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.trim().is_empty())
                .or_else(|| {
                    // Codex roster rows: only `slug`s the account may use.
                    let usable = item.get("supported_in_api").and_then(Value::as_bool)
                        == Some(true)
                        && item.get("visibility").and_then(Value::as_str) != Some("hide");
                    usable
                        .then(|| item.get("slug"))
                        .flatten()
                        .and_then(Value::as_str)
                        .filter(|slug| !slug.trim().is_empty())
                })?
                .trim();
            Some(ModelInfo {
                id: id.to_string(),
                display_name: item
                    .get("display_name")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                owned_by: item
                    .get("owned_by")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                // ChatGPT roster rows: `[{effort, description}]` (reference
                // `validateDiscoveredNativeRows`).
                reasoning_levels: item
                    .get("supported_reasoning_levels")
                    .and_then(Value::as_array)
                    .map(|levels| {
                        levels
                            .iter()
                            .filter_map(|level| level.get("effort")?.as_str())
                            .map(str::to_string)
                            .collect()
                    }),
                default_reasoning: item
                    .get("default_reasoning_level")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                // Anthropic `max_input_tokens`, the ChatGPT roster's
                // `context_window`, OpenRouter-style `context_length`.
                context_window: ["max_input_tokens", "context_window", "context_length"]
                    .iter()
                    .find_map(|field| item.get(*field).and_then(Value::as_u64)),
                // Anthropic `max_tokens`; OpenRouter-style
                // `top_provider.max_completion_tokens` or a top-level
                // `max_completion_tokens`.
                max_output: item
                    .get("max_tokens")
                    .or_else(|| item.get("max_completion_tokens"))
                    .or_else(|| item.get("top_provider")?.get("max_completion_tokens"))
                    .and_then(Value::as_u64)
                    .filter(|&output| output > 0),
                speed_tiers: speed_tiers_of(item),
                access_programs: item
                    .get("available_access_programs")
                    .map(|programs| names_in(programs.get("cyber"))),
                theos_per_request: None,
            })
        })
        .collect())
}

/// The `client_version` reported to the ChatGPT models endpoint: `chosen`
/// when it is a usable version string, else the discovery version that sees
/// the whole roster (the reference rejects `0.0.0`-style placeholders
/// because upstream answers them with an empty list).
fn codex_client_version(chosen: Option<&str>) -> String {
    let trimmed = chosen.unwrap_or_default().trim();
    let usable = !trimmed.is_empty()
        && trimmed.len() <= 64
        && trimmed != "0.0.0"
        && trimmed
            .split(['-', '+'])
            .next()
            .map(|core| {
                core.split('.').any(|segment| {
                    segment
                        .parse::<u64>()
                        .map(|value| value != 0)
                        .unwrap_or(false)
                })
            })
            .unwrap_or(false)
        && trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '+');
    if usable {
        trimmed.to_string()
    } else {
        CODEX_DISCOVERY_CLIENT_VERSION.to_string()
    }
}

/// Whether the model may, must or must not call a tool: MCP sampling's
/// `toolChoice` modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToolChoice {
    Auto,
    Required,
    None,
}

/// Sets `tool_choice` in a request body of `format`: Chat Completions and
/// Responses take `auto`, `required` and `none`; Anthropic `auto`, `any`
/// and `none`, and refuses `any` beside extended thinking, which is then
/// left out.
fn tool_choice(body: &mut Value, format: ProviderKind, choice: ToolChoice) {
    let value = match (format, choice) {
        (ProviderKind::Anthropic, ToolChoice::Auto) => json!({"type": "auto"}),
        (ProviderKind::Anthropic, ToolChoice::Required) => json!({"type": "any"}),
        (ProviderKind::Anthropic, ToolChoice::None) => json!({"type": "none"}),
        (_, ToolChoice::Auto) => json!("auto"),
        (_, ToolChoice::Required) => json!("required"),
        (_, ToolChoice::None) => json!("none"),
    };
    let Some(fields) = body.as_object_mut() else {
        return;
    };
    if format == ProviderKind::Anthropic && choice == ToolChoice::Required {
        fields.remove("thinking");
    }
    fields.insert("tool_choice".into(), value);
}

/// Caps a request body's answer at `cap` tokens in the field of `format`.
/// An Anthropic thinking budget must stay below `max_tokens`, so one that
/// does not is left out.
fn cap_output(body: &mut Value, format: ProviderKind, cap: u64) {
    match format {
        ProviderKind::Anthropic => {
            let max = body["max_tokens"].as_u64().map_or(cap, |max| max.min(cap));
            body["max_tokens"] = json!(max);
            let budget = body
                .pointer("/thinking/budget_tokens")
                .and_then(Value::as_u64);
            if budget.is_some_and(|budget| budget >= max) {
                if let Some(fields) = body.as_object_mut() {
                    fields.remove("thinking");
                }
            }
        }
        ProviderKind::Responses => body["max_output_tokens"] = json!(cap),
        ProviderKind::OpenAi => body["max_tokens"] = json!(cap),
    }
}

/// Reads the response body with the same 16 MiB cap as the SSE streams, so a
/// discovery endpoint cannot make the client allocate without bound.
pub(crate) async fn read_bounded_body(
    mut response: reqwest::Response,
) -> Result<String, ErrorInfo> {
    const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;
    let body = read_capped(&mut response, MAX_BODY_BYTES)
        .await
        .map_err(|error| ErrorInfo::new("provider_stream", format!("stream failed: {error}")))?
        .ok_or_else(|| ErrorInfo::new("provider_protocol", "discovery response exceeds 16 MiB"))?;
    String::from_utf8(body)
        .map_err(|_| ErrorInfo::new("provider_protocol", "discovery response is not valid UTF-8"))
}

/// Largest error body read for the failure message (reference
/// `CHATGPT_ERROR_BODY_MAX_BYTES`); only a short snippet is shown anyway.
pub(crate) const ERROR_BODY_MAX_BYTES: usize = 16 * 1024;

/// Reads at most `max` body bytes. `None` means the body is longer: reading
/// stops there, so an oversized body never costs more than `max` bytes.
pub(crate) async fn read_capped(
    response: &mut reqwest::Response,
    max: usize,
) -> Result<Option<Vec<u8>>, reqwest::Error> {
    let mut body: Vec<u8> = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if body.len() + chunk.len() > max {
            return Ok(None);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(Some(body))
}

/// The error body of `response` for the failure message: empty when it is
/// longer than [`ERROR_BODY_MAX_BYTES`] or cannot be read.
async fn error_body(response: &mut reqwest::Response) -> String {
    match read_capped(response, ERROR_BODY_MAX_BYTES).await {
        Ok(Some(bytes)) => String::from_utf8_lossy(&bytes).into_owned(),
        Ok(None) | Err(_) => String::new(),
    }
}

pub(crate) async fn require_success(
    mut response: reqwest::Response,
) -> Result<reqwest::Response, ErrorInfo> {
    let status = response.status();
    if !status.is_success() {
        let body = error_body(&mut response).await;
        return Err(ErrorInfo::new(
            "provider_http",
            format!(
                "provider returned HTTP {}: {}",
                status.as_u16(),
                snippet(&body)
            ),
        ));
    }
    Ok(response)
}

/// The code of the error a provider's safety checks refused a request
/// with (docs/evidence/refusal-fallback.md).
pub(crate) const REFUSED: &str = "refused";

/// Whether an error payload (`{"error": {"code": ...}}`, or a failed
/// response holding one) is a block of OpenAI's safety checks, as its
/// Codex client tells them apart.
fn safety_block(payload: &Value) -> bool {
    let error = payload.get("error").unwrap_or(payload);
    matches!(
        error.get("code").and_then(Value::as_str),
        Some("cyber_policy" | "bio_policy" | "misalignment_policy_violation")
    )
}

fn snippet(body: &str) -> String {
    const LIMIT: usize = 300;
    let trimmed = body.trim();
    match trimmed.char_indices().nth(LIMIT) {
        None => trimmed.to_string(),
        Some((end, _)) => format!("{}…", &trimmed[..end]),
    }
}

/// What one SSE `data` payload means for the answer.
enum StreamItem {
    Text(String),
    /// The model's thinking, as the provider shows it.
    Thinking(String),
    /// Carries no answer text; keep reading.
    Skip,
    /// The provider ended the answer.
    Finish,
}

/// A piece of a streamed answer: its text, or the model's thinking as the
/// provider shows it (docs/evidence/reasoning-controls.md).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Piece {
    Text(String),
    Thinking(String),
}

/// Text deltas of one completion, in generation order, plus the turn they
/// belong to.
pub struct ChatStream {
    format: ProviderKind,
    response: reqwest::Response,
    parser: SseParser,
    body_ended: bool,
    done: bool,
    /// The provider sent its completion signal (`[DONE]`, a finish reason,
    /// or a terminal Responses event).
    signalled: bool,
    /// Keeps a metered DeepAI request's slot until the stream is dropped.
    slot: Option<tokio::sync::OwnedSemaphorePermit>,
    turn: TurnBuilder,
    model: String,
    failed: bool,
    /// (declared name, name sent) of tools renamed for the request.
    aliases: Vec<(String, String)>,
    /// When the request was sent, and when the first text of the answer
    /// arrived.
    started: Instant,
    first_output: Option<Instant>,
    provider: String,
    /// How long the provider may send no event: the client's read timeout,
    /// and also the limit while only SSE comments come, as the keep-alive
    /// lines some providers send while the answer is stalled.
    idle: Duration,
    /// When the last event of the answer arrived, or the stream started.
    heard: Instant,
    ticket: Option<Ticket>,
}

impl ChatStream {
    fn new(format: ProviderKind, model: &str, response: reqwest::Response, idle: Duration) -> Self {
        Self {
            idle,
            heard: Instant::now(),
            format,
            response,
            parser: SseParser::new(),
            body_ended: false,
            done: false,
            signalled: false,
            slot: None,
            turn: TurnBuilder::default(),
            model: model.to_string(),
            failed: false,
            aliases: Vec::new(),
            started: Instant::now(),
            first_output: None,
            provider: String::new(),
            ticket: None,
        }
    }

    /// Fails the stream with `error`, a transport failure that counts
    /// against the pool's account of the answer.
    async fn broken(&mut self, error: ErrorInfo) -> Result<Option<Piece>, ErrorInfo> {
        self.done = true;
        if let Some(ticket) = self.ticket.take() {
            if let Some(store) = &ticket.store {
                let outcome = crate::pool::Outcome::Broken(error.message.clone());
                ticket
                    .route
                    .record(
                        store,
                        &ticket.account,
                        &ticket.model,
                        ticket.thread,
                        &outcome,
                    )
                    .await;
            }
        }
        Err(error)
    }

    /// The request as it is logged, for `purpose`, as read so far.
    pub fn record(&self, purpose: &'static str) -> RequestRecord {
        let elapsed = self.started.elapsed();
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |now| now.as_millis() as u64);
        RequestRecord {
            at_ms: now_ms.saturating_sub(elapsed.as_millis() as u64),
            purpose,
            provider: self.provider.clone(),
            model: self.model.clone(),
            usage: self.usage(),
            first_output_ms: self
                .first_output
                .map(|first| first.duration_since(self.started).as_millis() as u64),
            duration_ms: elapsed.as_millis() as u64,
            outcome: match (self.failed, self.done) {
                (true, _) => "failed",
                (false, true) => "completed",
                (false, false) => "stopped",
            },
        }
    }

    /// Returns the next text delta, or `None` once the provider finished.
    ///
    /// A body that ends before the provider signalled completion is an error,
    /// so a truncated answer is never reported as complete.
    pub async fn next(&mut self) -> Result<Option<String>, ErrorInfo> {
        loop {
            match self.next_piece().await? {
                Some(Piece::Text(text)) => return Ok(Some(text)),
                Some(Piece::Thinking(_)) => {}
                None => return Ok(None),
            }
        }
    }

    /// Like [`Self::next`], with the thinking the provider shows as it
    /// streams besides the answer text.
    pub async fn next_piece(&mut self) -> Result<Option<Piece>, ErrorInfo> {
        let next = self.advance().await;
        self.failed |= next.is_err();
        next
    }

    /// Tokens the provider reported for this request, once it has.
    pub fn usage(&self) -> Option<TokenUsage> {
        self.turn.usage()
    }

    /// The turn received so far: complete once [`Self::next`] returned
    /// `None`, `Error` after it failed, `Aborted` when read no further.
    pub fn assistant(&mut self) -> Body {
        let origin = Origin {
            format: self.format,
            model: self.model.clone(),
        };
        let completed = self.done && !self.failed;
        let mut body = self.turn.finish(origin, self.failed, completed);
        if let Body::Assistant { parts, .. } = &mut body {
            for part in parts {
                if let AssistantPart::ToolCall { name, .. } = part {
                    if let Some((declared, _)) = self.aliases.iter().find(|(_, sent)| sent == name)
                    {
                        *name = declared.clone();
                    }
                }
            }
        }
        body
    }

    async fn advance(&mut self) -> Result<Option<Piece>, ErrorInfo> {
        if self.done {
            return Ok(None);
        }
        loop {
            let item = self.parser.next_item();
            if let Some(Ok(_)) = item {
                self.heard = Instant::now();
            }
            match item {
                Some(Ok(data)) => match interpret(
                    self.format,
                    &data,
                    &mut self.done,
                    &mut self.signalled,
                    &mut self.turn,
                )? {
                    StreamItem::Text(text) => {
                        self.first_output.get_or_insert_with(Instant::now);
                        return Ok(Some(Piece::Text(text)));
                    }
                    StreamItem::Thinking(text) => return Ok(Some(Piece::Thinking(text))),
                    // `[DONE]` and `response.completed` are the last events:
                    // whatever the connection does afterwards cannot spoil
                    // the answer.
                    StreamItem::Skip if self.done => return Ok(None),
                    StreamItem::Skip => continue,
                    StreamItem::Finish => {
                        self.done = true;
                        return Ok(None);
                    }
                },
                Some(Err(error)) => {
                    self.done = true;
                    return Err(error);
                }
                None => {}
            }
            if self.body_ended {
                self.done = true;
                return self.end_of_body();
            }
            let quiet = self.idle.saturating_sub(self.heard.elapsed());
            let chunk = match tokio::time::timeout(quiet, self.response.chunk()).await {
                Ok(chunk) => chunk,
                Err(_) => {
                    return self
                        .broken(ErrorInfo::new(
                            "provider_idle",
                            format!(
                                "the provider sent no part of the answer for {} seconds                                  (server.stream_idle_seconds), so the answer was given up",
                                self.idle.as_secs()
                            ),
                        ))
                        .await;
                }
            };
            match chunk {
                Ok(Some(chunk)) => self.parser.push(&chunk),
                Ok(None) => {
                    self.parser.end();
                    self.body_ended = true;
                }
                Err(error) if error.is_timeout() => {
                    return self
                        .broken(ErrorInfo::new(
                            "provider_idle",
                            format!(
                                "the provider sent nothing for {} seconds \
                                 (server.stream_idle_seconds), so the answer was given up",
                                self.idle.as_secs()
                            ),
                        ))
                        .await;
                }
                Err(error) => {
                    return self
                        .broken(ErrorInfo::new(
                            "provider_stream",
                            format!("stream failed: {error}"),
                        ))
                        .await;
                }
            }
        }
    }

    /// The outcome once the body is over and the parser has nothing left.
    fn end_of_body(&self) -> Result<Option<Piece>, ErrorInfo> {
        match self.format {
            // Only a provider that signalled completion finished successfully.
            ProviderKind::OpenAi if self.signalled => Ok(None),
            ProviderKind::OpenAi => Err(ErrorInfo::new(
                "provider_stream",
                "the provider stream ended before it signalled completion",
            )),
            // `message_stop` is the only completion signal; a body that ends
            // without it is a truncated answer, never a success.
            ProviderKind::Anthropic => Err(ErrorInfo::new(
                "provider_stream",
                "the provider stream ended before message_stop",
            )),
            // The reference passthrough adapter ends the turn at end of body:
            // buffered deltas are the answer, and only a
            // `response.failed`/`error` event fails it mid-stream.
            ProviderKind::Responses => Ok(None),
        }
    }
}

/// What one SSE `data` payload means, recording it in `turn`.
fn interpret(
    format: ProviderKind,
    data: &str,
    done: &mut bool,
    signalled: &mut bool,
    turn: &mut TurnBuilder,
) -> Result<StreamItem, ErrorInfo> {
    let piece = match format {
        ProviderKind::OpenAi => openai_delta(data, done, signalled, turn)?,
        ProviderKind::Anthropic => match anthropic_event(data, turn)? {
            AnthropicEvent::Text(text) => Some(Piece::Text(text)),
            AnthropicEvent::Thinking(text) => Some(Piece::Thinking(text)),
            AnthropicEvent::Stop => return Ok(StreamItem::Finish),
            AnthropicEvent::Ignored => None,
        },
        ProviderKind::Responses => responses_delta(data, done, signalled, turn)?,
    };
    Ok(match piece {
        Some(Piece::Text(text)) => {
            turn.text(&text);
            StreamItem::Text(text)
        }
        Some(Piece::Thinking(text)) => StreamItem::Thinking(text),
        None => StreamItem::Skip,
    })
}

/// A string field, or empty when absent.
fn string_at(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// Interprets one Chat Completions `data` payload, updating the completion
/// signals on the stream.
fn openai_delta(
    data: &str,
    done: &mut bool,
    signalled: &mut bool,
    turn: &mut TurnBuilder,
) -> Result<Option<Piece>, ErrorInfo> {
    if data.trim() == "[DONE]" {
        *done = true;
        *signalled = true;
        return Ok(None);
    }
    let value: Value = serde_json::from_str(data).map_err(|error| {
        ErrorInfo::new("provider_protocol", format!("invalid SSE payload: {error}"))
    })?;
    if let Some(error) = value.get("error").filter(|error| !error.is_null()) {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("provider reported an error in the stream");
        return Err(ErrorInfo::new("provider_stream", message.to_string()));
    }
    if let Some(usage) = value.get("usage").filter(|usage| usage.is_object()) {
        turn.report_usage(
            usage.get("prompt_tokens").and_then(Value::as_u64),
            usage.get("completion_tokens").and_then(Value::as_u64),
            usage
                .get("prompt_tokens_details")
                .and_then(|details| details.get("cached_tokens"))
                .and_then(Value::as_u64),
        );
    }
    let choice = value.get("choices").and_then(|choices| choices.get(0));
    if let Some(reason) = choice
        .and_then(|choice| choice.get("finish_reason"))
        .filter(|reason| !reason.is_null())
    {
        *signalled = true;
        turn.stop(match reason.as_str() {
            Some("length") => StopReason::Length,
            Some("tool_calls" | "function_call") => StopReason::ToolUse,
            Some("content_filter") => StopReason::Refused,
            _ => StopReason::Completed,
        });
    }
    let delta = choice.and_then(|choice| choice.get("delta"));
    if delta
        .and_then(|delta| delta.get("refusal"))
        .and_then(Value::as_str)
        .is_some_and(|refusal| !refusal.is_empty())
    {
        turn.refuse();
    }
    let mut thinking = None;
    if let Some(delta) = delta {
        // DeepSeek-style `reasoning_content`, or OpenRouter-style `reasoning`.
        if let Some((field, text)) = ["reasoning_content", "reasoning"]
            .into_iter()
            .find_map(|field| Some((field, delta.get(field)?.as_str()?)))
            .filter(|(_, text)| !text.is_empty())
        {
            turn.chat_reasoning(field, text);
            thinking = Some(text.to_string());
        }
        for (position, call) in delta
            .get("tool_calls")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .enumerate()
        {
            let key = match call.get("index").and_then(Value::as_u64) {
                Some(index) => index,
                // Without an index, a call with an id of its own is a new
                // call even when an earlier chunk used the same position.
                None => {
                    let id = call
                        .get("id")
                        .and_then(Value::as_str)
                        .filter(|id| !id.is_empty());
                    let mut key = position as u64;
                    while let Some(id) = id {
                        match turn.call_id(key) {
                            Some(started) if started != id => key += 1,
                            _ => break,
                        }
                    }
                    key
                }
            };
            let function = call.get("function");
            let arguments = function
                .and_then(|function| function.get("arguments"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            if turn.started(key) {
                turn.append(key, arguments);
            } else {
                turn.start(
                    key,
                    AssistantPart::ToolCall {
                        call_id: string_at(call.get("id")),
                        name: string_at(function.and_then(|function| function.get("name"))),
                        arguments: arguments.to_string(),
                        replay: None,
                    },
                );
            }
        }
    }
    let content = delta
        .and_then(|delta| delta.get("content"))
        .and_then(Value::as_str)
        .unwrap_or("");
    Ok(if content.is_empty() {
        thinking.map(Piece::Thinking)
    } else {
        Some(Piece::Text(content.to_string()))
    })
}

/// One Anthropic Messages SSE event reduced to what this protocol needs.
#[derive(Debug)]
enum AnthropicEvent {
    Text(String),
    Thinking(String),
    Stop,
    Ignored,
}

fn anthropic_event(data: &str, turn: &mut TurnBuilder) -> Result<AnthropicEvent, ErrorInfo> {
    let value: Value = serde_json::from_str(data).map_err(|error| {
        ErrorInfo::new("provider_protocol", format!("invalid SSE payload: {error}"))
    })?;
    let key = value.get("index").and_then(Value::as_u64).unwrap_or(0);
    match value.get("type").and_then(Value::as_str) {
        Some("content_block_start") => {
            let block = value.get("content_block");
            match block
                .and_then(|block| block.get("type"))
                .and_then(Value::as_str)
            {
                Some("thinking") => turn.start(
                    key,
                    AssistantPart::Reasoning {
                        text: string_at(block.and_then(|block| block.get("thinking"))),
                        replay: None,
                    },
                ),
                Some("redacted_thinking") => turn.start(
                    key,
                    AssistantPart::Reasoning {
                        text: String::new(),
                        replay: block.cloned().map(Replay),
                    },
                ),
                Some("tool_use") => turn.start(
                    key,
                    AssistantPart::ToolCall {
                        call_id: string_at(block.and_then(|block| block.get("id"))),
                        name: string_at(block.and_then(|block| block.get("name"))),
                        arguments: String::new(),
                        replay: None,
                    },
                ),
                _ => {}
            }
            Ok(AnthropicEvent::Ignored)
        }
        Some("content_block_delta") => {
            let delta = value.get("delta");
            let field = |name: &str| {
                delta
                    .and_then(|delta| delta.get(name))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
            };
            // Only `text_delta` carries answer text.
            match delta
                .and_then(|delta| delta.get("type"))
                .and_then(Value::as_str)
            {
                Some("text_delta") if !field("text").is_empty() => {
                    return Ok(AnthropicEvent::Text(field("text").to_string()))
                }
                Some("thinking_delta") if !field("thinking").is_empty() => {
                    turn.append(key, field("thinking"));
                    return Ok(AnthropicEvent::Thinking(field("thinking").to_string()));
                }
                Some("signature_delta") => turn.sign(key, field("signature")),
                Some("input_json_delta") => turn.append(key, field("partial_json")),
                _ => {}
            }
            Ok(AnthropicEvent::Ignored)
        }
        Some("message_start") => {
            if let Some(usage) = value
                .get("message")
                .and_then(|message| message.get("usage"))
            {
                let field = |name: &str| usage.get(name).and_then(Value::as_u64);
                let cached = field("cache_read_input_tokens");
                let input = field("input_tokens").map(|input| {
                    input + cached.unwrap_or(0) + field("cache_creation_input_tokens").unwrap_or(0)
                });
                turn.report_usage(input, field("output_tokens"), cached);
            }
            Ok(AnthropicEvent::Ignored)
        }
        Some("message_delta") => {
            if let Some(output) = value
                .get("usage")
                .and_then(|usage| usage.get("output_tokens"))
                .and_then(Value::as_u64)
            {
                turn.report_usage(None, Some(output), None);
            }
            if let Some(state) = value.pointer("/delta/stop_details/cyber_verification") {
                *CYBER_VERIFICATION
                    .lock()
                    .unwrap_or_else(|error| error.into_inner()) = Some(state.clone());
            }
            if let Some(reason) = value
                .get("delta")
                .and_then(|delta| delta.get("stop_reason"))
                .and_then(Value::as_str)
            {
                turn.stop(match reason {
                    "max_tokens" => StopReason::Length,
                    "tool_use" => StopReason::ToolUse,
                    "refusal" => StopReason::Refused,
                    _ => StopReason::Completed,
                });
            }
            Ok(AnthropicEvent::Ignored)
        }
        Some("message_stop") => Ok(AnthropicEvent::Stop),
        Some("error") => {
            let message = value
                .get("error")
                .and_then(|error| error.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("provider reported an error in the stream");
            Err(ErrorInfo::new("provider_stream", message.to_string()))
        }
        // `message_start`, `content_block_start`/`_stop`, `message_delta`,
        // `ping`, and unknown event types carry no answer text. The streaming
        // spec requires handling unknown event types gracefully.
        Some(_) => Ok(AnthropicEvent::Ignored),
        None => Err(ErrorInfo::new(
            "provider_protocol",
            "SSE payload has no \"type\" field",
        )),
    }
}

/// Interprets one Responses `data` payload, updating the completion signals on
/// the stream. Terminal and error rules follow the reference passthrough
/// adapter (`parseStream` in `src/adapters/openai-responses/passthrough.ts`):
/// a data payload that is not a JSON object is skipped, never an error, which
/// is how the reference absorbs the terminal `data: [DONE]` line.
fn responses_delta(
    data: &str,
    done: &mut bool,
    signalled: &mut bool,
    turn: &mut TurnBuilder,
) -> Result<Option<Piece>, ErrorInfo> {
    let value: Value = match serde_json::from_str(data) {
        Ok(value) => value,
        Err(_) => return Ok(None),
    };
    if !value.is_object() {
        return Ok(None);
    }
    match value.get("type").and_then(Value::as_str) {
        // The only event carrying answer text.
        Some("response.refusal.delta" | "response.refusal.done") => {
            turn.refuse();
            Ok(None)
        }
        Some("response.output_text.delta") => {
            let text = value.get("delta").and_then(Value::as_str).unwrap_or("");
            Ok(if text.is_empty() {
                None
            } else {
                Some(Piece::Text(text.to_string()))
            })
        }
        // Thinking shown as it streams; the finished reasoning item is what
        // is kept.
        Some("response.reasoning_summary_text.delta" | "response.reasoning_text.delta") => {
            let text = value.get("delta").and_then(Value::as_str).unwrap_or("");
            Ok((!text.is_empty()).then(|| Piece::Thinking(text.to_string())))
        }
        // Finished items carry the complete reasoning and call arguments, so
        // the argument deltas need not be joined.
        Some("response.output_item.done") => {
            let item = value.get("item");
            match item
                .and_then(|item| item.get("type"))
                .and_then(Value::as_str)
            {
                Some("reasoning") => turn.push(AssistantPart::Reasoning {
                    text: item
                        .and_then(|item| item.get("summary"))
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(|part| part.get("text").and_then(Value::as_str))
                        .collect::<Vec<_>>()
                        .join("\n\n"),
                    replay: item.cloned().map(|mut item| {
                        if let Some(fields) = item.as_object_mut() {
                            fields.remove("status");
                        }
                        Replay(item)
                    }),
                }),
                Some("function_call") => turn.push(AssistantPart::ToolCall {
                    call_id: string_at(item.and_then(|item| item.get("call_id"))),
                    name: string_at(item.and_then(|item| item.get("name"))),
                    arguments: string_at(item.and_then(|item| item.get("arguments"))),
                    replay: None,
                }),
                _ => {}
            }
            Ok(None)
        }
        // Both end the answer; `incomplete` means the provider stopped early
        // (length or content filter), which still produces the text it sent.
        Some("response.completed") | Some("response.incomplete") => {
            if let Some(usage) = value
                .get("response")
                .and_then(|response| response.get("usage"))
            {
                turn.report_usage(
                    usage.get("input_tokens").and_then(Value::as_u64),
                    usage.get("output_tokens").and_then(Value::as_u64),
                    usage
                        .get("input_tokens_details")
                        .and_then(|details| details.get("cached_tokens"))
                        .and_then(Value::as_u64),
                );
            }
            match value
                .get("response")
                .and_then(|response| response.get("incomplete_details"))
                .and_then(|details| details.get("reason"))
                .and_then(Value::as_str)
            {
                Some("max_output_tokens") => turn.stop(StopReason::Length),
                Some("content_filter") => turn.refuse(),
                _ => {}
            }
            *done = true;
            *signalled = true;
            Ok(None)
        }
        Some("response.failed") | Some("error") => {
            let inner = if value.get("type").and_then(Value::as_str) == Some("response.failed") {
                value.get("response").unwrap_or(&value)
            } else {
                &value
            };
            *done = true;
            let code = match safety_block(inner) {
                true => REFUSED,
                false => "provider_stream",
            };
            Err(ErrorInfo::new(code, responses_error_message(inner)))
        }
        // `response.created`, `response.output_item.*`,
        // `response.content_part.*`, `response.output_text.done`,
        // `response.subscription_usage`, `response.heartbeat`, reasoning
        // summary deltas, and unknown types carry no answer text.
        _ => Ok(None),
    }
}

/// The failure text of a `response.failed`/`error` payload, following the
/// reference `responsesErrorMessage`: a string `error`, then `error.message`,
/// then `incomplete_details.reason`, then a fallback.
fn responses_error_message(payload: &Value) -> String {
    match payload.get("error") {
        Some(Value::String(message)) => return message.clone(),
        Some(error) if error.is_object() => {
            if let Some(message) = error.get("message").and_then(Value::as_str) {
                return message.to_string();
            }
        }
        _ => {}
    }
    if let Some(reason) = payload
        .get("incomplete_details")
        .and_then(|details| details.get("reason"))
        .and_then(Value::as_str)
    {
        return reason.to_string();
    }
    "provider reported an error in the stream".to_string()
}

/// The client the live tests of this crate run on, from the test-only
/// variables the server's live tests read too (README, "Live tests"):
/// `INOCODE_TEST_PROVIDER` (a provider kind, `openai` when unset),
/// `INOCODE_TEST_BASE_URL`, `INOCODE_TEST_MODEL`, `INOCODE_TEST_REASONING`
/// and `INOCODE_TEST_API_KEY` (the key of a static-key kind).
#[cfg(test)]
pub(crate) fn live_test_llm() -> Llm {
    use crate::settings::{Kind, Provider};
    let variable = |name: &str| {
        std::env::var(name)
            .ok()
            .filter(|value| !value.trim().is_empty())
    };
    let kind = variable("INOCODE_TEST_PROVIDER")
        .map(|name| Kind::parse(&name).expect("INOCODE_TEST_PROVIDER names a provider kind"))
        .unwrap_or(Kind::OpenAi);
    let mut provider = Provider::new(kind);
    provider.base_url = variable("INOCODE_TEST_BASE_URL");
    let model = variable("INOCODE_TEST_MODEL").expect("INOCODE_TEST_MODEL names the model");
    let reasoning = crate::reasoning::Reasoning {
        effort: variable("INOCODE_TEST_REASONING").map(|effort| {
            crate::reasoning::Effort::parse(&effort).expect("INOCODE_TEST_REASONING")
        }),
        ..Default::default()
    };
    let api_key = variable("INOCODE_TEST_API_KEY").unwrap_or_default();
    Llm::new(LlmConfig::for_provider(
        &provider, &model, api_key, reasoning, None,
    ))
    .expect("client")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_is_capped_in_each_format() {
        let mut anthropic = json!({"max_tokens": 32_000,
            "thinking": {"type": "enabled", "budget_tokens": 16_000}});
        cap_output(&mut anthropic, ProviderKind::Anthropic, 100);
        assert_eq!(anthropic, json!({"max_tokens": 100}));
        let mut adaptive = json!({"max_tokens": 32_000, "thinking": {"type": "adaptive"}});
        cap_output(&mut adaptive, ProviderKind::Anthropic, 50_000);
        assert_eq!(
            adaptive,
            json!({"max_tokens": 32_000, "thinking": {"type": "adaptive"}})
        );
        let mut responses = json!({});
        cap_output(&mut responses, ProviderKind::Responses, 10);
        assert_eq!(responses, json!({"max_output_tokens": 10}));
        let mut chat = json!({});
        cap_output(&mut chat, ProviderKind::OpenAi, 10);
        assert_eq!(chat, json!({"max_tokens": 10}));
    }

    #[test]
    fn tool_choice_is_written_in_each_format() {
        let mut chat = json!({});
        tool_choice(&mut chat, ProviderKind::OpenAi, ToolChoice::Required);
        assert_eq!(chat, json!({"tool_choice": "required"}));
        let mut responses = json!({});
        tool_choice(&mut responses, ProviderKind::Responses, ToolChoice::None);
        assert_eq!(responses, json!({"tool_choice": "none"}));
        let thinking = json!({"thinking": {"type": "enabled", "budget_tokens": 1024}});
        let mut anthropic = thinking.clone();
        tool_choice(&mut anthropic, ProviderKind::Anthropic, ToolChoice::Auto);
        assert_eq!(anthropic["tool_choice"], json!({"type": "auto"}));
        assert_eq!(anthropic["thinking"], thinking["thinking"]);
        let mut anthropic = thinking.clone();
        tool_choice(&mut anthropic, ProviderKind::Anthropic, ToolChoice::None);
        assert_eq!(anthropic["tool_choice"], json!({"type": "none"}));
        // Anthropic refuses a forced tool beside extended thinking.
        let mut anthropic = thinking;
        tool_choice(
            &mut anthropic,
            ProviderKind::Anthropic,
            ToolChoice::Required,
        );
        assert_eq!(anthropic, json!({"tool_choice": {"type": "any"}}));
    }

    /// A provider that keeps the path and body of each request and answers
    /// with an empty event stream; its base URL.
    async fn recording_provider(
        seen: std::sync::Arc<std::sync::Mutex<Vec<(String, Value)>>>,
    ) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let address = listener.local_addr().expect("address");
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let seen = seen.clone();
                tokio::spawn(async move {
                    let mut buffer = Vec::new();
                    let mut chunk = [0u8; 4096];
                    let end = loop {
                        if let Some(at) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                            break at + 4;
                        }
                        match stream.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(read) => buffer.extend_from_slice(&chunk[..read]),
                        }
                    };
                    let head = String::from_utf8_lossy(&buffer[..end]).to_lowercase();
                    let length: usize = head
                        .lines()
                        .find_map(|line| line.strip_prefix("content-length:"))
                        .and_then(|value| value.trim().parse().ok())
                        .unwrap_or(0);
                    while buffer.len() < end + length {
                        match stream.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(read) => buffer.extend_from_slice(&chunk[..read]),
                        }
                    }
                    let path = head.split(' ').nth(1).unwrap_or("").to_string();
                    let body =
                        serde_json::from_slice(&buffer[end..end + length]).unwrap_or(Value::Null);
                    seen.lock().expect("seen").push((path, body));
                    let _ = stream
                        .write_all(
                            b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
                              content-length: 0\r\nconnection: close\r\n\r\n",
                        )
                        .await;
                });
            }
        });
        format!("http://{address}/v1")
    }

    #[tokio::test]
    async fn a_capped_request_carries_its_tools_and_tool_choice_to_each_format() {
        let conversation = Conversation {
            system: None,
            messages: vec![Message {
                id: "m".into(),
                body: Body::User {
                    from: Speaker::Person,
                    parts: vec!["Weather in Paris?".into()],
                    images: Vec::new(),
                },
            }],
        };
        let tools = [ToolSpec {
            name: "get_weather".into(),
            description: "The weather of a city".into(),
            parameters: json!({"type": "object", "properties": {"city": {"type": "string"}}}),
        }];
        let cases = [
            (
                ProviderKind::OpenAi,
                "/v1/chat/completions",
                json!("required"),
            ),
            (
                ProviderKind::Anthropic,
                "/v1/messages",
                json!({"type": "any"}),
            ),
            (ProviderKind::Responses, "/v1/responses", json!("required")),
        ];
        for (format, path, expected) in cases {
            let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let llm = Llm::new(LlmConfig {
                provider: format,
                auth: AuthKind::ApiKey,
                base_url: recording_provider(seen.clone()).await,
                model: "test-model".to_string(),
                api_key: "test-key".to_string(),
                auth_store_path: None,
                reasoning: Default::default(),
            })
            .expect("client");
            let started = llm
                .converse_capped(&conversation, &tools, Some(ToolChoice::Required), 50)
                .await;
            assert!(started.is_ok(), "{format:?}");
            // Anthropic's model list is read too, for the output limit.
            let seen = seen.lock().expect("seen").clone();
            let (_, body) = seen
                .iter()
                .find(|(got, _)| got == path)
                .unwrap_or_else(|| panic!("{format:?}: {seen:?}"));
            assert_eq!(body["tool_choice"], expected, "{format:?}");
            assert_eq!(
                body["tools"].as_array().map(Vec::len),
                Some(1),
                "{format:?}"
            );
        }
    }

    #[test]
    fn responses_delta_reads_deltas_and_ignores_non_json_data_lines() {
        let mut done = false;
        let mut signalled = false;
        assert_eq!(
            responses_delta(
                r#"{"type":"response.output_text.delta","delta":"hello"}"#,
                &mut done,
                &mut signalled,
                &mut TurnBuilder::default(),
            )
            .expect("delta"),
            Some(Piece::Text("hello".to_string()))
        );
        assert!(!done && !signalled);
        // Non-JSON data payloads (the terminal `data: [DONE]`, keepalives) are
        // skipped, never errors: the reference `JSON.parse` failure continues.
        assert_eq!(
            responses_delta(
                "[DONE]",
                &mut done,
                &mut signalled,
                &mut TurnBuilder::default()
            )
            .expect("skipped"),
            None
        );
        assert_eq!(
            responses_delta("", &mut done, &mut signalled, &mut TurnBuilder::default())
                .expect("skipped"),
            None
        );
        assert_eq!(
            responses_delta(
                r#"{"type":"response.output_item.added","item":{}}"#,
                &mut done,
                &mut signalled,
                &mut TurnBuilder::default(),
            )
            .expect("ignored"),
            None
        );
        // `completed` is the success terminal.
        responses_delta(
            r#"{"type":"response.completed"}"#,
            &mut done,
            &mut signalled,
            &mut TurnBuilder::default(),
        )
        .expect("terminal");
        assert!(done && signalled);
    }

    #[test]
    fn responses_failed_and_error_events_fail_the_stream() {
        let mut done = false;
        let mut signalled = false;
        let error = responses_delta(
            r#"{"type":"response.failed","response":{"error":{"message":"quota"}}}"#,
            &mut done,
            &mut signalled,
            &mut TurnBuilder::default(),
        )
        .expect_err("failed event");
        assert_eq!(error.code, "provider_stream");
        assert_eq!(error.message, "quota");
        assert!(done);
        // The reference message lookup also accepts a string `error` and
        // `incomplete_details.reason`.
        assert_eq!(
            responses_error_message(&serde_json::json!({"error": "boom"})),
            "boom"
        );
        assert_eq!(
            responses_error_message(&serde_json::json!({
                "incomplete_details": {"reason": "max_output_tokens"}
            })),
            "max_output_tokens"
        );
        let error = responses_delta(
            r#"{"type":"error","error":"quota exceeded"}"#,
            &mut done,
            &mut signalled,
            &mut TurnBuilder::default(),
        )
        .expect_err("error event");
        assert_eq!(error.code, "provider_stream");
        assert_eq!(error.message, "quota exceeded");
    }

    #[test]
    fn rates_are_kept_per_thread_and_other_models_are_made_once() {
        let llm = Llm::new(LlmConfig {
            provider: ProviderKind::OpenAi,
            auth: AuthKind::ApiKey,
            base_url: "http://127.0.0.1:1".to_string(),
            model: "test-model".to_string(),
            api_key: "key".to_string(),
            auth_store_path: None,
            reasoning: Default::default(),
        })
        .expect("build the client");
        llm.measured(1, 4_000, 1_000);
        llm.measured(2, 3_000, 1_000);
        llm.measured(3, 0, 1_000);
        assert_eq!(llm.bytes_per_token(1), Some(4.0));
        assert_eq!(llm.bytes_per_token(2), Some(3.0));
        assert_eq!(llm.bytes_per_token(3), None);

        let first = llm.sibling("small").expect("sibling");
        let again = llm.sibling("small").expect("sibling");
        assert!(std::sync::Arc::ptr_eq(&first, &again));
        assert_eq!(first.model(), "small");
    }

    #[test]
    fn models_url_follows_the_reference_discovery_shapes() {
        let build_gpt = |base: &str| {
            Llm::new(LlmConfig {
                provider: ProviderKind::Responses,
                auth: AuthKind::GptOauth,
                base_url: base.to_string(),
                model: "test-model".to_string(),
                api_key: String::new(),
                auth_store_path: Some(std::env::temp_dir().join("inocode-gpt-models-url-test")),
                reasoning: Default::default(),
            })
            .expect("build the client")
        };
        let build = |provider: ProviderKind, base: &str| {
            Llm::new(LlmConfig {
                provider,
                auth: AuthKind::ApiKey,
                base_url: base.to_string(),
                model: "test-model".to_string(),
                api_key: "test-key".to_string(),
                auth_store_path: None,
                reasoning: Default::default(),
            })
            .expect("build the client")
        };
        // OpenAI-style: `{base}/models`, tolerating a base that already ends
        // in `/models`.
        assert_eq!(
            build(ProviderKind::OpenAi, "https://api.example.test/v1").models_url(),
            "https://api.example.test/v1/models"
        );
        assert_eq!(
            build(ProviderKind::Responses, "https://api.meta.ai/v1").models_url(),
            "https://api.meta.ai/v1/models"
        );
        // The ChatGPT backend filters `/models` by a required `client_version`;
        // without it the request fails (see the Codex roster notes).
        assert_eq!(
            build_gpt("https://chatgpt.com/backend-api/codex/").models_url(),
            "https://chatgpt.com/backend-api/codex/models?client_version=99.0.0"
        );
        assert_eq!(
            build(
                ProviderKind::Responses,
                "https://chatgpt.com/backend-api/codex/"
            )
            .models_url(),
            "https://chatgpt.com/backend-api/codex/models"
        );
        // Anthropic: the base loses `/v1`, then `/v1/models` with the maximum
        // page size.
        assert_eq!(
            build(ProviderKind::Anthropic, "https://api.anthropic.com").models_url(),
            "https://api.anthropic.com/v1/models?limit=1000"
        );
        assert_eq!(
            build(ProviderKind::Anthropic, "https://logfare.ai/v1").models_url(),
            "https://logfare.ai/v1/models?limit=1000"
        );
    }

    #[test]
    fn codex_client_version_prefers_a_usable_override() {
        assert_eq!(codex_client_version(Some("0.146.0")), "0.146.0");
        assert_eq!(codex_client_version(Some("0.0.0")), "99.0.0");
        assert_eq!(codex_client_version(Some(" ")), "99.0.0");
        assert_eq!(codex_client_version(None), "99.0.0");
    }

    #[test]
    fn models_from_json_reads_both_shapes_and_skips_unusable_entries() {
        // OpenAI shape: id + owned_by.
        let openai = serde_json::json!({"data": [
            {"id": "muse-spark-1.3", "owned_by": "meta"},
            {"id": ""},
            {"no-id": true},
        ]});
        let models = models_from_json(&openai).expect("openai shape");
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "muse-spark-1.3");
        assert_eq!(models[0].owned_by.as_deref(), Some("meta"));
        assert_eq!(models[0].display_name, None);
        // Anthropic shape: id + display_name.
        let anthropic = serde_json::json!({"data": [
            {"type": "model", "id": "claude-sonnet-5", "display_name": "Claude Sonnet 5"},
        ]});
        let models = models_from_json(&anthropic).expect("anthropic shape");
        assert_eq!(models[0].display_name.as_deref(), Some("Claude Sonnet 5"));
        // Codex roster shape: `models` with gated `slug` rows (the account may
        // only use API-enabled, visible models).
        let codex = serde_json::json!({"models": [
            {"slug": "gpt-5.2-codex", "supported_in_api": true, "visibility": "show", "display_name": "GPT-5.2 Codex",
             "supported_reasoning_levels": [{"effort": "low", "description": "Fast"}, {"effort": "xhigh", "description": "Deep"}, {"no-effort": 1}],
             "default_reasoning_level": "xhigh"},
            {"slug": "hidden-model", "supported_in_api": true, "visibility": "hide"},
            {"slug": "api-only", "supported_in_api": false, "visibility": "show"},
            {"slug": "no-flag"},
        ]});
        let models = models_from_json(&codex).expect("codex shape");
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "gpt-5.2-codex");
        assert_eq!(models[0].display_name.as_deref(), Some("GPT-5.2 Codex"));
        assert_eq!(
            models[0].reasoning_levels.as_deref(),
            Some(["low".to_string(), "xhigh".to_string()].as_slice())
        );
        assert_eq!(models[0].default_reasoning.as_deref(), Some("xhigh"));
        // A payload without a model list is invalid.
        let error = models_from_json(&serde_json::json!({"other": []})).expect_err("no list");
        assert_eq!(error.code, "provider_protocol");
    }

    #[test]
    fn roster_rows_tell_the_speed_tiers_and_access_programs() {
        let roster = serde_json::json!({"models": [
            {"slug": "gpt-a", "supported_in_api": true, "visibility": "show",
             "service_tiers": ["priority", "flex", "default"],
             "available_access_programs": {"cyber": ["daybreakBlue", {"name": "daybreakRed"}]}},
            {"slug": "gpt-b", "supported_in_api": true, "visibility": "show",
             "additional_speed_tiers": ["fast"]},
            {"slug": "gpt-c", "supported_in_api": true, "visibility": "show"}
        ]});
        let models = models_from_json(&roster).expect("models");
        assert_eq!(
            models[0].speed_tiers,
            Some(vec!["fast".into(), "flex".into()])
        );
        assert_eq!(
            models[0].access_programs,
            Some(vec!["daybreakBlue".into(), "daybreakRed".into()])
        );
        assert_eq!(models[1].speed_tiers, Some(vec!["fast".into()]));
        assert_eq!(
            (
                models[2].speed_tiers.clone(),
                models[2].access_programs.clone()
            ),
            (None, None)
        );
    }

    #[test]
    fn the_badges_of_claudes_model_list_are_kept_by_model() {
        let list = serde_json::json!({"model_selector_config": [
            {"id": "ccd", "models": [{"id": "claude-opus-5-5", "badge": {"message": "other"}}]},
            {"id": "cc", "models": [
                {"id": "claude-opus-5-5", "name": "Opus 5.5",
                 "badge": {"message": "CVP: Defense Access", "variant": "program"}},
                {"id": "claude-haiku-5-5", "name": "Haiku 5.5"}
            ]}
        ]});
        let badges = claude_badges_of(&list);
        assert_eq!(badges.len(), 1);
        assert_eq!(badges["claude-opus-5-5"]["message"], "CVP: Defense Access");
        assert!(claude_badges_of(&serde_json::json!({})).is_empty());
    }

    #[test]
    fn a_refusals_cyber_verification_names_the_cvp_badge() {
        let badge = |state: Value| cvp_badge(&state).map(|badge| badge["message"].clone());
        assert_eq!(
            badge(serde_json::json!({"type": "active", "tier": "c"})).unwrap(),
            "CVP: Defense Access"
        );
        assert_eq!(
            badge(serde_json::json!({"type": "inactive", "reason": "organization_not_approved"}))
                .unwrap(),
            "CVP: 未登録"
        );
        assert_eq!(
            badge(serde_json::json!({"type": "inactive",
                "reason": "not_assigned_but_organization_approved"}))
            .unwrap(),
            "CVP: 組織は承認済み・役割なし"
        );
        assert!(badge(serde_json::json!({"type": "active", "tier": "z"})).is_none());
        assert!(badge(serde_json::json!({})).is_none());
    }

    #[test]
    fn claudes_model_list_tells_the_models_with_fast_mode() {
        let list = serde_json::json!({"model_selector_config": [
            {"id": "ccd", "models": [{"id": "claude-haiku-5-5", "fast_mode": true}]},
            {"id": "cc", "models": [
                {"id": "claude-opus-5-5", "fast_mode": {"enabled": true}},
                {"id": "claude-fable-5-2", "capabilities": ["effort", "fast_mode"]},
                {"id": "claude-sonnet-5-5", "fast_mode": false},
                {"id": "claude-haiku-5-5", "fast_mode": null}
            ]}
        ]});
        let mut fast: Vec<String> = claude_fast_of(&list).into_iter().collect();
        fast.sort();
        assert_eq!(fast, ["claude-fable-5-2", "claude-opus-5-5"]);
    }

    #[test]
    fn the_modes_go_into_the_request_of_each_format() {
        let mut claude = serde_json::json!({});
        apply_modes(
            &mut claude,
            ProviderKind::Anthropic,
            true,
            Some("daybreakBlue"),
        );
        assert_eq!(claude, serde_json::json!({"speed": "fast"}));
        let mut gpt = serde_json::json!({});
        apply_modes(
            &mut gpt,
            ProviderKind::Responses,
            true,
            Some("daybreakBlue"),
        );
        assert_eq!(gpt["service_tier"], "priority");
        assert_eq!(
            gpt["access_programs"],
            serde_json::json!({"cyber": "daybreakBlue"})
        );
        let mut off = serde_json::json!({});
        apply_modes(&mut off, ProviderKind::Responses, false, None);
        apply_modes(&mut off, ProviderKind::OpenAi, true, Some("daybreakBlue"));
        assert_eq!(off, serde_json::json!({}));
    }

    #[test]
    fn the_claude_plan_is_the_rate_limit_tier() {
        let profile = serde_json::json!({"organization": {
            "rate_limit_tier": "default_claude_max_5x", "organization_type": "claude_max"}});
        assert_eq!(
            claude_plan_of(&profile).as_deref(),
            Some("default_claude_max_5x")
        );
        let typed = serde_json::json!({"organization": {"organization_type": "Claude_Pro"}});
        assert_eq!(claude_plan_of(&typed).as_deref(), Some("claude_pro"));
        assert_eq!(claude_plan_of(&serde_json::json!({})), None);
    }

    #[test]
    fn the_output_limit_comes_from_the_list_or_from_models_dev() {
        let listed = serde_json::json!({"data": [
            {"id": "claude-haiku-5-5", "max_input_tokens": 1_000_000, "max_tokens": 128_000},
            {"id": "router", "top_provider": {"max_completion_tokens": 16_384}},
            {"id": "plain", "max_completion_tokens": 8192},
            {"id": "unknown", "max_tokens": null},
        ]});
        let outputs: Vec<_> = models_from_json(&listed)
            .expect("list")
            .into_iter()
            .map(|model| model.max_output)
            .collect();
        assert_eq!(outputs, [Some(128_000), Some(16_384), Some(8192), None]);

        let catalog = serde_json::json!({"anthropic": {"models": {
            "claude-haiku-5-5": {"limit": {"context": 1_000_000, "output": 128_000}},
            "no-limit": {},
        }}});
        assert_eq!(
            models_dev_output(&catalog, "anthropic", "claude-haiku-5-5"),
            Some(128_000)
        );
        assert_eq!(models_dev_output(&catalog, "anthropic", "no-limit"), None);
        assert_eq!(
            models_dev_output(&catalog, "openai", "claude-haiku-5-5"),
            None
        );
    }

    #[test]
    fn anthropic_url_matches_the_official_client_convention() {
        let build = |base: &str| {
            Llm::new(LlmConfig {
                provider: ProviderKind::Anthropic,
                auth: AuthKind::ApiKey,
                base_url: base.to_string(),
                model: "test-model".to_string(),
                api_key: "test-key".to_string(),
                auth_store_path: None,
                reasoning: Default::default(),
            })
            .expect("build the client")
        };
        // The official convention: the base carries no `/v1`; the client appends
        // `/v1/messages`.
        assert_eq!(
            build("https://api.anthropic.com").anthropic_url(),
            "https://api.anthropic.com/v1/messages"
        );
        // An OpenAI-style base that ends in `/v1` reaches the same endpoint.
        assert_eq!(
            build("https://logfare.ai/v1").anthropic_url(),
            "https://logfare.ai/v1/messages"
        );
        assert_eq!(
            build("https://logfare.ai/v1/").anthropic_url(),
            "https://logfare.ai/v1/messages"
        );
    }

    #[test]
    fn debug_output_does_not_contain_the_api_key() {
        let config = LlmConfig {
            provider: ProviderKind::Anthropic,
            auth: AuthKind::ApiKey,
            base_url: "https://example.test/v1".to_string(),
            model: "test-model".to_string(),
            api_key: "super-secret-key-material".to_string(),
            auth_store_path: None,
            reasoning: Default::default(),
        };
        let rendered = format!("{config:?}");
        assert!(!rendered.contains("super-secret-key-material"));
        assert!(rendered.contains("[redacted]"));
        assert!(rendered.contains("Anthropic"));

        // Cloning keeps the redaction: the clone must not leak either.
        let rendered = format!("{:?}", config.clone());
        assert!(!rendered.contains("super-secret-key-material"));
    }

    #[test]
    fn a_provider_gives_its_kind_defaults_unless_it_names_its_own() {
        use crate::settings::{Kind, Provider};
        let claude = LlmConfig::for_provider(
            &Provider::new(Kind::ClaudeOauth),
            "claude-haiku-5-5",
            String::new(),
            Default::default(),
            None,
        );
        assert_eq!(claude.provider, ProviderKind::Anthropic);
        assert_eq!(claude.auth, AuthKind::ClaudeOauth);
        assert_eq!(claude.base_url, "https://api.anthropic.com");
        let mut local = Provider::new(Kind::Responses);
        local.base_url = Some("http://localhost:8080/v1".into());
        let local = LlmConfig::for_provider(&local, "m", "k".into(), Default::default(), None);
        assert_eq!(local.provider, ProviderKind::Responses);
        assert_eq!(local.auth, AuthKind::ApiKey);
        assert_eq!(local.base_url, "http://localhost:8080/v1");
        let openai = Provider::new(Kind::OpenAi);
        let openai = LlmConfig::for_provider(&openai, "m", "k".into(), Default::default(), None);
        assert_eq!(openai.base_url, DEFAULT_BASE_URL);
    }

    #[test]
    fn anthropic_events_reduce_to_text_stop_and_ignored() {
        let text = anthropic_event(r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"こん"}}"#, &mut TurnBuilder::default())
        .expect("text delta");
        assert!(matches!(text, AnthropicEvent::Text(ref t) if t == "こん"));

        // Non-text deltas must not become answer text.
        let thinking = anthropic_event(r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"hmm"}}"#, &mut TurnBuilder::default())
        .expect("thinking delta");
        assert!(matches!(thinking, AnthropicEvent::Thinking(ref t) if t == "hmm"));

        let input_json = anthropic_event(r#"{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"a\":1}"}}"#, &mut TurnBuilder::default())
        .expect("ignored delta");
        assert!(matches!(input_json, AnthropicEvent::Ignored));

        let empty_text = anthropic_event(
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":""}}"#,
            &mut TurnBuilder::default(),
        )
        .expect("empty text delta");
        assert!(matches!(empty_text, AnthropicEvent::Ignored));

        for event in [
            r#"{"type":"message_start","message":{}}"#,
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
            r#"{"type":"content_block_stop","index":0}"#,
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":{"output_tokens":15}}"#,
            r#"{"type":"ping"}"#,
            r#"{"type":"message_created_someday"}"#,
        ] {
            assert!(
                matches!(
                    anthropic_event(event, &mut TurnBuilder::default()).expect("ignored event"),
                    AnthropicEvent::Ignored
                ),
                "{event}"
            );
        }

        assert!(matches!(
            anthropic_event(r#"{"type":"message_stop"}"#, &mut TurnBuilder::default())
                .expect("stop"),
            AnthropicEvent::Stop
        ));

        let error = anthropic_event(
            r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#,
            &mut TurnBuilder::default(),
        )
        .expect_err("must fail");
        assert_eq!(error.code, "provider_stream");
        assert_eq!(error.message, "Overloaded");

        let no_type = anthropic_event(r#"{"nonsense":true}"#, &mut TurnBuilder::default())
            .expect_err("must fail");
        assert_eq!(no_type.code, "provider_protocol");
    }

    #[test]
    fn openai_deltas_extract_content_and_completion_signals() {
        let mut done = false;
        let mut signalled = false;
        let text = openai_delta(
            r#"{"choices":[{"delta":{"role":"assistant"}}]}"#,
            &mut done,
            &mut signalled,
            &mut TurnBuilder::default(),
        )
        .expect("no error");
        assert!(text.is_none());
        assert!(!done);

        let text = openai_delta(
            r#"{"choices":[{"delta":{"content":"こん"}}]}"#,
            &mut done,
            &mut signalled,
            &mut TurnBuilder::default(),
        )
        .expect("no error");
        assert_eq!(text, Some(Piece::Text("こん".to_string())));

        openai_delta(
            r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
            &mut done,
            &mut signalled,
            &mut TurnBuilder::default(),
        )
        .expect("no error");
        assert!(signalled);
        assert!(!done);

        openai_delta(
            "[DONE]",
            &mut done,
            &mut signalled,
            &mut TurnBuilder::default(),
        )
        .expect("no error");
        assert!(done);

        let error = openai_delta(
            r#"{"error":{"message":"rate limited"}}"#,
            &mut done,
            &mut signalled,
            &mut TurnBuilder::default(),
        )
        .expect_err("must fail");
        assert_eq!(error.code, "provider_stream");
        assert_eq!(error.message, "rate limited");
    }

    /// Feeds `events` through the stream interpreter and returns the turn.
    fn assemble(format: ProviderKind, events: &[&str]) -> (String, Body) {
        let (text, _, body) = assemble_thinking(format, events);
        (text, body)
    }

    /// The streamed text, the streamed thinking, and the assembled turn.
    fn assemble_thinking(format: ProviderKind, events: &[&str]) -> (String, String, Body) {
        let (mut done, mut signalled) = (false, false);
        let mut turn = TurnBuilder::default();
        let (mut text, mut thinking) = (String::new(), String::new());
        for data in events {
            match interpret(format, data, &mut done, &mut signalled, &mut turn).expect("valid") {
                StreamItem::Text(delta) => text.push_str(&delta),
                StreamItem::Thinking(delta) => thinking.push_str(&delta),
                _ => {}
            }
        }
        let origin = Origin {
            format,
            model: "m".to_string(),
        };
        (text, thinking, turn.finish(origin, false, true))
    }

    #[test]
    fn refusals_are_told_apart_in_every_format() {
        let stop = |format, events: &[&str]| match assemble(format, events).1 {
            Body::Assistant { stop, .. } => stop,
            other => panic!("not an answer: {other:?}"),
        };
        assert_eq!(
            stop(
                ProviderKind::Anthropic,
                &[
                    r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"I"}}"#,
                    r#"{"type":"message_delta","delta":{"stop_reason":"refusal","stop_details":{"type":"refusal","category":"cyber"}}}"#,
                ]
            ),
            StopReason::Refused
        );
        assert_eq!(
            stop(
                ProviderKind::OpenAi,
                &[r#"{"choices":[{"delta":{},"finish_reason":"content_filter"}]}"#]
            ),
            StopReason::Refused
        );
        // A refusal in the message stays though the answer ends as usual.
        assert_eq!(
            stop(
                ProviderKind::OpenAi,
                &[
                    r#"{"choices":[{"delta":{"refusal":"I can't help with that."}}]}"#,
                    r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
                ]
            ),
            StopReason::Refused
        );
        assert_eq!(
            stop(
                ProviderKind::Responses,
                &[
                    r#"{"type":"response.refusal.delta","delta":"I can't"}"#,
                    r#"{"type":"response.completed","response":{}}"#,
                ]
            ),
            StopReason::Refused
        );
        assert_eq!(
            stop(
                ProviderKind::Responses,
                &[
                    r#"{"type":"response.incomplete","response":{"incomplete_details":{"reason":"content_filter"}}}"#
                ]
            ),
            StopReason::Refused
        );
        assert_eq!(
            stop(
                ProviderKind::OpenAi,
                &[r#"{"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}]}"#]
            ),
            StopReason::Completed
        );

        let (mut done, mut signalled) = (false, false);
        let failed = interpret(
            ProviderKind::Responses,
            r#"{"type":"response.failed","response":{"error":{"code":"cyber_policy","message":"blocked"}}}"#,
            &mut done,
            &mut signalled,
            &mut TurnBuilder::default(),
        )
        .err()
        .expect("a block");
        assert_eq!(failed.code, REFUSED);
        let failed = interpret(
            ProviderKind::Responses,
            r#"{"type":"response.failed","response":{"error":{"code":"server_error","message":"x"}}}"#,
            &mut done,
            &mut signalled,
            &mut TurnBuilder::default(),
        )
        .err()
        .expect("a failure");
        assert_eq!(failed.code, "provider_stream");
        assert!(safety_block(
            &json!({"error": {"code": "bio_policy", "message": "no"}})
        ));
        assert!(!safety_block(&json!({"error": {"code": "rate_limit"}})));
    }

    #[test]
    fn thinking_is_streamed_in_every_format() {
        let (text, thinking, _) = assemble_thinking(
            ProviderKind::OpenAi,
            &[
                r#"{"choices":[{"delta":{"reasoning_content":"one"}}]}"#,
                r#"{"choices":[{"delta":{"reasoning":" two"}}]}"#,
                r#"{"choices":[{"delta":{"content":"answer"}}]}"#,
            ],
        );
        assert_eq!((text.as_str(), thinking.as_str()), ("answer", "one two"));
        let (text, thinking, _) = assemble_thinking(
            ProviderKind::Anthropic,
            &[
                r#"{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}"#,
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"hm"}}"#,
                r#"{"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"ok"}}"#,
            ],
        );
        assert_eq!((text.as_str(), thinking.as_str()), ("ok", "hm"));
        let (text, thinking, _) = assemble_thinking(
            ProviderKind::Responses,
            &[
                r#"{"type":"response.reasoning_summary_text.delta","delta":"plan"}"#,
                r#"{"type":"response.reasoning_text.delta","delta":" more"}"#,
                r#"{"type":"response.output_text.delta","delta":"done"}"#,
            ],
        );
        assert_eq!((text.as_str(), thinking.as_str()), ("done", "plan more"));
    }

    fn parts_and_stop(body: Body) -> (Vec<AssistantPart>, StopReason) {
        match body {
            Body::Assistant { parts, stop, .. } => (parts, stop),
            other => panic!("not an assistant turn: {other:?}"),
        }
    }

    fn tool_call(call_id: &str, name: &str, arguments: &str) -> AssistantPart {
        AssistantPart::ToolCall {
            call_id: call_id.to_string(),
            name: name.to_string(),
            arguments: arguments.to_string(),
            replay: None,
        }
    }

    #[test]
    fn chat_completions_stream_assembles_reasoning_text_and_calls() {
        let (text, body) = assemble(
            ProviderKind::OpenAi,
            &[
                r#"{"choices":[{"delta":{"reasoning_content":"th"}}]}"#,
                r#"{"choices":[{"delta":{"reasoning_content":"ink"}}]}"#,
                r#"{"choices":[{"delta":{"content":"ok"}}]}"#,
                r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","type":"function","function":{"name":"read","arguments":""}}]}}]}"#,
                r#"{"choices":[{"delta":{"tool_calls":[{"index":1,"id":"c2","function":{"name":"list","arguments":"{}"}}]}}]}"#,
                r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"p\":"}}]}}]}"#,
                r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"1}"}}]}}]}"#,
                r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
                "[DONE]",
            ],
        );
        assert_eq!(text, "ok");
        let (parts, stop) = parts_and_stop(body);
        assert_eq!(stop, StopReason::ToolUse);
        assert_eq!(
            parts,
            [
                AssistantPart::Reasoning {
                    text: "think".to_string(),
                    replay: Some(Replay(json!({"reasoning_content": "think"}))),
                },
                AssistantPart::Text {
                    text: "ok".to_string()
                },
                tool_call("c1", "read", r#"{"p":1}"#),
                tool_call("c2", "list", "{}"),
            ]
        );
    }

    #[test]
    fn anthropic_stream_assembles_signed_thinking_and_tool_input() {
        let (text, body) = assemble(
            ProviderKind::Anthropic,
            &[
                r#"{"type":"message_start","message":{}}"#,
                r#"{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}"#,
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"hm"}}"#,
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig"}}"#,
                r#"{"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}"#,
                r#"{"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"ok"}}"#,
                r#"{"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"t1","name":"read","input":{}}}"#,
                r#"{"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"{\"p\""}}"#,
                r#"{"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":":1}"}}"#,
                r#"{"type":"content_block_start","index":3,"content_block":{"type":"redacted_thinking","data":"x"}}"#,
                r#"{"type":"message_delta","delta":{"stop_reason":"tool_use"}}"#,
                r#"{"type":"message_stop"}"#,
            ],
        );
        assert_eq!(text, "ok");
        let (parts, stop) = parts_and_stop(body);
        assert_eq!(stop, StopReason::ToolUse);
        assert_eq!(
            parts,
            [
                AssistantPart::Reasoning {
                    text: "hm".to_string(),
                    replay: Some(Replay(
                        json!({"type": "thinking", "thinking": "hm", "signature": "sig"})
                    )),
                },
                AssistantPart::Text {
                    text: "ok".to_string()
                },
                tool_call("t1", "read", r#"{"p":1}"#),
                AssistantPart::Reasoning {
                    text: String::new(),
                    replay: Some(Replay(json!({"type": "redacted_thinking", "data": "x"}))),
                },
            ]
        );
    }

    #[test]
    fn responses_stream_takes_finished_items() {
        let reasoning = json!({"type": "reasoning", "id": "rs_1", "summary": [{"type": "summary_text", "text": "plan"}], "encrypted_content": "e"});
        let reasoning_done =
            json!({"type": "response.output_item.done", "item": reasoning}).to_string();
        let (text, body) = assemble(
            ProviderKind::Responses,
            &[
                &reasoning_done,
                r#"{"type":"response.output_text.delta","delta":"ok"}"#,
                r#"{"type":"response.function_call_arguments.delta","delta":"{\"p\""}"#,
                r#"{"type":"response.output_item.done","item":{"type":"function_call","id":"fc_1","call_id":"c1","name":"read","arguments":"{\"p\":1}"}}"#,
                r#"{"type":"response.completed","response":{}}"#,
            ],
        );
        assert_eq!(text, "ok");
        let (parts, stop) = parts_and_stop(body);
        assert_eq!(stop, StopReason::ToolUse);
        assert_eq!(
            parts,
            [
                AssistantPart::Reasoning {
                    text: "plan".to_string(),
                    replay: Some(Replay(reasoning)),
                },
                AssistantPart::Text {
                    text: "ok".to_string()
                },
                tool_call("c1", "read", r#"{"p":1}"#),
            ]
        );
        let (_, body) = assemble(
            ProviderKind::Responses,
            &[
                r#"{"type":"response.incomplete","response":{"incomplete_details":{"reason":"max_output_tokens"}}}"#,
            ],
        );
        assert_eq!(parts_and_stop(body).1, StopReason::Length);
    }

    #[test]
    fn token_usage_is_read_from_each_format() {
        let usage = |format, events: &[&str]| {
            let (mut done, mut signalled) = (false, false);
            let mut turn = TurnBuilder::default();
            for data in events {
                interpret(format, data, &mut done, &mut signalled, &mut turn).expect("valid");
            }
            turn.usage()
        };
        assert_eq!(
            usage(
                ProviderKind::OpenAi,
                &[
                    r#"{"choices":[{"delta":{"content":"ok"}}],"usage":null}"#,
                    r#"{"choices":[],"usage":{"prompt_tokens":120,"completion_tokens":7,"prompt_tokens_details":{"cached_tokens":100}}}"#,
                ]
            ),
            Some(TokenUsage {
                input: 120,
                output: 7,
                cached: 100
            })
        );
        assert_eq!(
            usage(
                ProviderKind::Anthropic,
                &[
                    r#"{"type":"message_start","message":{"usage":{"input_tokens":20,"cache_read_input_tokens":100,"cache_creation_input_tokens":5,"output_tokens":1}}}"#,
                    r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":42}}"#,
                ]
            ),
            Some(TokenUsage {
                input: 125,
                output: 42,
                cached: 100
            })
        );
        assert_eq!(
            usage(
                ProviderKind::Responses,
                &[
                    r#"{"type":"response.completed","response":{"usage":{"input_tokens":300,"output_tokens":9,"input_tokens_details":{"cached_tokens":256}}}}"#
                ]
            ),
            Some(TokenUsage {
                input: 300,
                output: 9,
                cached: 256
            })
        );
        assert_eq!(
            usage(
                ProviderKind::OpenAi,
                &[r#"{"choices":[{"delta":{"content":"x"}}]}"#]
            ),
            None
        );
    }

    #[test]
    fn unfinished_and_failed_turns_say_so() {
        let mut turn = TurnBuilder::default();
        turn.text("half");
        let origin = Origin {
            format: ProviderKind::OpenAi,
            model: "m".to_string(),
        };
        let (_, stop) = parts_and_stop(turn.finish(origin.clone(), false, false));
        assert_eq!(stop, StopReason::Aborted);
        let (_, stop) = parts_and_stop(turn.finish(origin, true, true));
        assert_eq!(stop, StopReason::Error);
    }

    #[test]
    fn request_bodies_carry_tools_and_stateless_reasoning() {
        let conversation = Conversation {
            system: Some("sys".to_string()),
            messages: vec![Message {
                id: "1".to_string(),
                body: Body::User {
                    from: Speaker::Person,
                    parts: vec!["hi".to_string()],
                    images: Vec::new(),
                },
            }],
        };
        let config = LlmConfig {
            provider: ProviderKind::OpenAi,
            auth: AuthKind::ApiKey,
            base_url: DEFAULT_BASE_URL.to_string(),
            model: "m".to_string(),
            api_key: "k".to_string(),
            auth_store_path: None,
            reasoning: Default::default(),
        };
        let tools = [ToolSpec {
            name: "read".to_string(),
            description: "Reads a file".to_string(),
            parameters: json!({"type": "object", "properties": {}}),
        }];
        let chat = request_body(
            ProviderKind::OpenAi,
            &config,
            crate::reasoning::FALLBACK_EFFORT,
            &conversation,
            &tools,
            None,
        )
        .expect("body");
        assert_eq!(chat["tools"][0]["function"]["name"], "read");
        assert_eq!(chat["stream_options"], json!({"include_usage": true}));
        assert_eq!(chat["messages"][0]["role"], "system");
        let anthropic = request_body(
            ProviderKind::Anthropic,
            &config,
            crate::reasoning::FALLBACK_EFFORT,
            &conversation,
            &tools,
            None,
        )
        .expect("body");
        assert_eq!(anthropic["tools"][0]["input_schema"]["type"], "object");
        assert_eq!(
            anthropic["thinking"],
            json!({"type": "enabled", "budget_tokens": 8192})
        );
        assert_eq!(anthropic["max_tokens"], 16_384);
        assert_eq!(chat["reasoning_effort"], "medium");
        let responses = request_body(
            ProviderKind::Responses,
            &config,
            crate::reasoning::FALLBACK_EFFORT,
            &conversation,
            &tools,
            None,
        )
        .expect("body");
        assert_eq!(
            responses["reasoning"],
            json!({"effort": "medium", "summary": "auto"})
        );
        assert_eq!(responses["tools"][0]["strict"], false);
        assert_eq!(responses["instructions"], "sys");
        assert_eq!(responses["store"], false);
        assert_eq!(responses["include"], json!(["reasoning.encrypted_content"]));
        let bare = request_body(
            ProviderKind::OpenAi,
            &config,
            crate::reasoning::FALLBACK_EFFORT,
            &conversation,
            &[],
            None,
        )
        .expect("body");
        assert!(bare.get("tools").is_none());
        let output = JsonOutput {
            name: "shape".to_string(),
            schema: json!({"type": "object"}),
        };
        let shaped = request_body(
            ProviderKind::OpenAi,
            &config,
            crate::reasoning::FALLBACK_EFFORT,
            &conversation,
            &[],
            Some(&output),
        )
        .expect("body");
        assert_eq!(shaped["response_format"]["json_schema"]["name"], "shape");
        assert_eq!(shaped["response_format"]["json_schema"]["strict"], true);
        let shaped = request_body(
            ProviderKind::Responses,
            &config,
            crate::reasoning::FALLBACK_EFFORT,
            &conversation,
            &[],
            Some(&output),
        )
        .expect("body");
        assert_eq!(shaped["text"]["format"]["type"], "json_schema");
        let shaped = request_body(
            ProviderKind::Anthropic,
            &config,
            crate::reasoning::FALLBACK_EFFORT,
            &conversation,
            &[],
            Some(&output),
        )
        .expect("body");
        assert!(shaped.get("response_format").is_none() && shaped.get("text").is_none());
        let twice = [tools[0].clone(), tools[0].clone()];
        assert!(request_body(
            ProviderKind::OpenAi,
            &config,
            crate::reasoning::FALLBACK_EFFORT,
            &conversation,
            &twice,
            None
        )
        .is_err());
    }

    /// Release-mode parsing measurements for the streaming path. They print
    /// numbers instead of asserting; run them with
    /// `cargo test --release -p inocode-core measure_ -- --ignored --nocapture --test-threads=1`.
    mod measure {
        use super::super::*;
        use std::time::Instant;

        const ROUNDS: usize = 7;

        /// Runs `body` ROUNDS times and returns the median and minimum seconds.
        fn timed(mut body: impl FnMut()) -> (f64, f64) {
            let mut samples: Vec<f64> = (0..ROUNDS)
                .map(|_| {
                    let started = Instant::now();
                    body();
                    started.elapsed().as_secs_f64()
                })
                .collect();
            samples.sort_by(|a, b| a.partial_cmp(b).unwrap());
            (samples[ROUNDS / 2], samples[0])
        }

        fn report(name: &str, bytes: usize, events: usize, (median, min): (f64, f64)) {
            println!(
                "{name:<44} median {:>9.3} ms  min {:>9.3} ms  {:>8.1} MiB/s  {:>6.0} ns/event",
                median * 1e3,
                min * 1e3,
                bytes as f64 / median / (1024.0 * 1024.0),
                median * 1e9 / events.max(1) as f64,
            );
        }

        /// Feeds `body` in `chunk`-byte pushes, draining after each push the
        /// way the stream does, and returns the number of data payloads.
        fn parse(body: &[u8], chunk: usize, mut each: impl FnMut(&str)) -> usize {
            let mut parser = SseParser::new();
            let mut count = 0;
            for piece in body.chunks(chunk) {
                parser.push(piece);
                while let Some(item) = parser.next_item() {
                    each(&item.expect("valid SSE"));
                    count += 1;
                }
            }
            parser.end();
            while let Some(item) = parser.next_item() {
                each(&item.expect("valid SSE"));
                count += 1;
            }
            count
        }

        fn openai_body(events: usize) -> Vec<u8> {
            let mut body = Vec::new();
            for index in 0..events {
                let payload = json!({
                    "id": "chatcmpl-measure",
                    "object": "chat.completion.chunk",
                    "model": "measure-model",
                    "choices": [{ "index": 0, "delta": { "content": format!("word{index} ") }, "finish_reason": null }],
                });
                body.extend_from_slice(format!("data: {payload}\n\n").as_bytes());
            }
            body.extend_from_slice(b"data: [DONE]\n\n");
            body
        }

        fn responses_body(events: usize) -> Vec<u8> {
            let mut body = Vec::new();
            for index in 0..events {
                let payload = json!({
                    "type": "response.output_text.delta",
                    "item_id": "msg_measure",
                    "output_index": 0,
                    "content_index": 0,
                    "delta": format!("word{index} "),
                    "sequence_number": index,
                });
                body.extend_from_slice(
                    format!("event: response.output_text.delta\ndata: {payload}\n\n").as_bytes(),
                );
            }
            body
        }

        fn anthropic_body(events: usize) -> Vec<u8> {
            let mut body = Vec::new();
            for index in 0..events {
                let payload = json!({
                    "type": "content_block_delta",
                    "index": 0,
                    "delta": { "type": "text_delta", "text": format!("word{index} ") },
                });
                body.extend_from_slice(
                    format!("event: content_block_delta\ndata: {payload}\n\n").as_bytes(),
                );
            }
            body.extend_from_slice(b"event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n");
            body
        }

        #[test]
        #[ignore = "measurement: run with --release --ignored --nocapture --test-threads=1"]
        fn measure_stream_parsing() {
            const EVENTS: usize = 50_000;
            println!();
            for (name, body) in [
                ("openai 50k deltas, 16 KiB pushes", openai_body(EVENTS)),
                (
                    "responses 50k deltas, 16 KiB pushes",
                    responses_body(EVENTS),
                ),
                (
                    "anthropic 50k deltas, 16 KiB pushes",
                    anthropic_body(EVENTS),
                ),
            ] {
                let mut count = 0;
                let times = timed(|| count = parse(&body, 16 * 1024, |_| {}));
                report(&format!("sse only: {name}"), body.len(), count, times);
            }

            let body = openai_body(EVENTS);
            let mut count = 0;
            let times = timed(|| {
                let (mut done, mut signalled) = (false, false);
                count = parse(&body, 16 * 1024, |data| {
                    let _ =
                        openai_delta(data, &mut done, &mut signalled, &mut TurnBuilder::default())
                            .expect("valid");
                });
            });
            report("sse + interpret: openai", body.len(), count, times);
            let body = responses_body(EVENTS);
            let times = timed(|| {
                let (mut done, mut signalled) = (false, false);
                count = parse(&body, 16 * 1024, |data| {
                    let _ = responses_delta(
                        data,
                        &mut done,
                        &mut signalled,
                        &mut TurnBuilder::default(),
                    )
                    .expect("valid");
                });
            });
            report("sse + interpret: responses", body.len(), count, times);
            let body = anthropic_body(EVENTS);
            let times = timed(|| {
                count = parse(&body, 16 * 1024, |data| {
                    let _ = anthropic_event(data, &mut TurnBuilder::default()).expect("valid");
                });
            });
            report("sse + interpret: anthropic", body.len(), count, times);
        }

        #[test]
        #[ignore = "measurement: run with --release --ignored --nocapture --test-threads=1"]
        fn measure_credential_store_read() {
            const LOADS: usize = 1000;
            let path = crate::test_output::folder()
                .join(format!("inocode-measure-store-{}", std::process::id()));
            let mut store = crate::oauth::Store::load(path.clone()).expect("load");
            for name in ["claude-oauth", "gpt-oauth", "muse-code"] {
                store
                    .update(name, |credential| {
                        credential.access = "a".repeat(1500);
                        credential.refresh = "r".repeat(100);
                        credential.expires_at_ms = Some(u64::MAX);
                    })
                    .expect("save");
            }
            let bytes = std::fs::metadata(&path).expect("stat").len() as usize;
            let times = timed(|| {
                for _ in 0..LOADS {
                    let store = crate::oauth::Store::load(path.clone()).expect("load");
                    assert!(store.credential("gpt-oauth").is_some());
                }
            });
            println!();
            report(
                &format!("Store::load of a {bytes}-byte auth.json x{LOADS}"),
                bytes * LOADS,
                LOADS,
                times,
            );
            std::fs::remove_file(&path).expect("remove");
        }

        #[test]
        #[ignore = "measurement: run with --release --ignored --nocapture --test-threads=1"]
        fn measure_sse_worst_cases() {
            println!();
            // One long data line arriving in small pieces: every push rescans
            // the whole pending line.
            let mut long = b"data: ".to_vec();
            long.extend(std::iter::repeat_n(b'a', 4 * 1024 * 1024));
            long.extend_from_slice(b"\n\n");
            let times = timed(|| {
                parse(&long, 4 * 1024, |_| {});
            });
            report("one 4 MiB line, 4 KiB pushes", long.len(), 1, times);

            // Many short events in one large push: every line shifts the rest
            // of the buffer.
            let mut many = Vec::new();
            for index in 0..20_000 {
                many.extend_from_slice(format!("data: {index}\n\n").as_bytes());
            }
            let mut count = 0;
            let times = timed(|| count = parse(&many, many.len(), |_| {}));
            report("20k short events in one push", many.len(), count, times);
        }
    }
}
