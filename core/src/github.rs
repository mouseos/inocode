//! GitHub for the shared settings and the backup of the chats
//! (docs/evidence/github-sync.md): the sign-in of a GitHub App by device
//! code, and the files of one private repository.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::{json, Value};

use crate::oauth::{self, now_ms, urlencode, Credential, RefreshError};

/// The name of the sign-in in the credential store.
pub const STORE: &str = "github";
/// The repository the person makes for InoCode.
pub const REPOSITORY: &str = "inocode-sync";
/// The client id of the GitHub App. It is no secret.
pub const CLIENT_ID: &str = "Iv23liRSaGTFxJNOq3wQ";

const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
const API_VERSION: &str = "2022-11-28";
/// A token this close to its end is renewed before it is used.
const RENEW_BEFORE_MS: u64 = 5 * 60 * 1000;
const LIST_MAX_BYTES: usize = 16 * 1024 * 1024;
/// GitHub refuses files over 100 MiB; base64 makes a blob a third larger.
const BLOB_MAX_BYTES: usize = 140 * 1024 * 1024;

#[derive(Clone)]
pub struct Endpoints {
    pub web: String,
    pub api: String,
    pub client_id: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            web: "https://github.com".into(),
            api: "https://api.github.com".into(),
            client_id: CLIENT_ID.into(),
        }
    }
}

/// What the person is shown to approve the sign-in.
pub struct Device {
    pub user_code: String,
    pub verification_uri: String,
    device_code: String,
    interval: Duration,
    expires_at_ms: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    /// Nobody is signed in, or GitHub no longer takes the sign-in.
    SignIn(String),
    /// The app may not use a repository of the expected name.
    NoRepository,
    /// The repository can be read by anyone.
    Public,
    /// The branch moved since it was read.
    Moved,
    Other(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SignIn(why) => write!(f, "sign in to GitHub again: {why}"),
            Self::NoRepository => write!(
                f,
                "the GitHub App is not installed on a repository named {REPOSITORY}"
            ),
            Self::Public => write!(
                f,
                "the repository {REPOSITORY} is public; make it private first"
            ),
            Self::Moved => write!(f, "another machine changed the repository meanwhile"),
            Self::Other(why) => f.write_str(why),
        }
    }
}

fn other(error: impl std::fmt::Display) -> Error {
    Error::Other(error.to_string())
}

const ANSWER_TIME: Duration = Duration::from_secs(60);
/// The slowest upload that is waited for.
const UPLOAD_BYTES_PER_SECOND: u64 = 32 * 1024;

fn builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(20))
        .user_agent("inocode")
}

pub fn client() -> Result<reqwest::Client, String> {
    builder()
        .read_timeout(ANSWER_TIME)
        .build()
        .map_err(|error| error.to_string())
}

async fn post_form(client: &reqwest::Client, url: &str, body: String) -> Result<Value, String> {
    let response = client
        .post(url)
        .header("accept", "application/json")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(body)
        .send()
        .await
        .map_err(|error| format!("GitHub could not be reached: {}", error.without_url()))?;
    let status = response.status();
    let bytes = oauth::read_success_body(response, "answer of GitHub").await?;
    serde_json::from_slice(&bytes)
        .map_err(|_| format!("GitHub answered HTTP {} without JSON", status.as_u16()))
}

/// GitHub reports a refusal in the body of a successful answer.
fn refusal(answer: &Value) -> Option<(&str, String)> {
    let code = answer.get("error").and_then(Value::as_str)?;
    let text = answer
        .get("error_description")
        .and_then(Value::as_str)
        .unwrap_or(code);
    Some((code, text.to_string()))
}

fn text(answer: &Value, field: &str) -> Result<String, String> {
    answer
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .ok_or_else(|| format!("the answer of GitHub has no {field}"))
}

pub async fn start(client: &reqwest::Client, endpoints: &Endpoints) -> Result<Device, String> {
    let answer = post_form(
        client,
        &format!("{}/login/device/code", endpoints.web),
        format!("client_id={}", urlencode(&endpoints.client_id)),
    )
    .await?;
    if let Some((_, why)) = refusal(&answer) {
        return Err(why);
    }
    let seconds =
        |field: &str, default: u64| answer.get(field).and_then(Value::as_u64).unwrap_or(default);
    Ok(Device {
        user_code: text(&answer, "user_code")?,
        verification_uri: text(&answer, "verification_uri")?,
        device_code: text(&answer, "device_code")?,
        interval: Duration::from_secs(seconds("interval", 5).clamp(1, 60)),
        expires_at_ms: now_ms().saturating_add(seconds("expires_in", 900).saturating_mul(1000)),
    })
}

fn credential(answer: &Value) -> Result<Credential, String> {
    Ok(Credential {
        access: text(answer, "access_token")?,
        refresh: answer
            .get("refresh_token")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        expires_at_ms: answer
            .get("expires_in")
            .and_then(Value::as_u64)
            .map(|seconds| {
                now_ms()
                    .saturating_add(seconds.saturating_mul(1000))
                    .saturating_sub(RENEW_BEFORE_MS)
            }),
        account_id: None,
        email: None,
        api_key: None,
        oauth_access_token: None,
    })
}

/// Waits until the person has approved the code; the login name of the
/// account is kept with the token.
pub async fn finish(
    client: &reqwest::Client,
    endpoints: &Endpoints,
    device: &Device,
) -> Result<Credential, String> {
    let mut interval = device.interval;
    loop {
        tokio::time::sleep(interval).await;
        let answer = post_form(
            client,
            &format!("{}/login/oauth/access_token", endpoints.web),
            format!(
                "client_id={}&device_code={}&grant_type={}",
                urlencode(&endpoints.client_id),
                urlencode(&device.device_code),
                urlencode(DEVICE_GRANT)
            ),
        )
        .await?;
        match refusal(&answer) {
            None => {
                let mut credential = credential(&answer)?;
                let api = Api {
                    client: client.clone(),
                    uploads: client.clone(),
                    base: endpoints.api.clone(),
                    token: credential.access.clone(),
                };
                let user = api
                    .call(reqwest::Method::GET, "/user", None, LIST_MAX_BYTES)
                    .await
                    .map_err(|error| error.to_string())?;
                credential.account_id = Some(text(&user, "login")?);
                return Ok(credential);
            }
            Some(("authorization_pending", _)) => {}
            Some(("slow_down", _)) => interval += Duration::from_secs(5),
            Some((_, why)) => return Err(why),
        }
        if now_ms() >= device.expires_at_ms {
            return Err("the code expired before it was approved".into());
        }
    }
}

/// The requests to the API with one token.
#[derive(Clone)]
pub struct Api {
    client: reqwest::Client,
    /// The time to read an answer counts from the start of the request, so
    /// a large one has a limit of its own.
    uploads: reqwest::Client,
    base: String,
    token: String,
}

impl Api {
    /// The API for the stored sign-in, renewed first when its token ends.
    pub async fn open(store: PathBuf, endpoints: &Endpoints) -> Result<Self, Error> {
        let client = client().map_err(Error::Other)?;
        let accounts = oauth::Store::load(store.clone()).map_err(Error::Other)?;
        let (account, stored) = accounts
            .accounts(STORE)
            .into_iter()
            .find_map(|one| {
                let credential = accounts.account_credential(STORE, &one.id)?.clone();
                Some((one.id, credential))
            })
            .ok_or_else(|| Error::SignIn("nobody is signed in".into()))?;
        let token = if oauth::is_fresh(&stored, now_ms()) {
            stored.access
        } else {
            let renewed = oauth::refresh_stored(store, STORE, &account, None, |refresh| {
                let (client, endpoints) = (client.clone(), endpoints.clone());
                async move {
                    let answer = post_form(
                        &client,
                        &format!("{}/login/oauth/access_token", endpoints.web),
                        format!(
                            "client_id={}&grant_type=refresh_token&refresh_token={}",
                            urlencode(&endpoints.client_id),
                            urlencode(&refresh)
                        ),
                    )
                    .await?;
                    match refusal(&answer) {
                        Some((_, why)) => Err(why),
                        None => credential(&answer),
                    }
                }
            })
            .await
            .map_err(|error| match error {
                RefreshError::Store(why) => Error::Other(why),
                RefreshError::Refresh(why) => Error::SignIn(why),
            })?;
            renewed.access
        };
        Ok(Self {
            client,
            uploads: builder().build().map_err(other)?,
            base: endpoints.api.clone(),
            token,
        })
    }

    async fn call(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
        max: usize,
    ) -> Result<Value, Error> {
        let client = match body {
            Some(_) => &self.uploads,
            None => &self.client,
        };
        let mut request = client
            .request(method, format!("{}{path}", self.base))
            .bearer_auth(&self.token)
            .header("accept", "application/vnd.github+json")
            .header("x-github-api-version", API_VERSION);
        if let Some(body) = body {
            let bytes = body.to_string();
            let sending = Duration::from_secs(bytes.len() as u64 / UPLOAD_BYTES_PER_SECOND);
            request = request
                .timeout(ANSWER_TIME + sending)
                .header("content-type", "application/json")
                .body(bytes);
        }
        let mut response = request.send().await.map_err(|error| {
            other(format!(
                "GitHub could not be reached: {}",
                error.without_url()
            ))
        })?;
        let status = response.status();
        let bytes = crate::llm::read_capped(&mut response, max)
            .await
            .map_err(other)?
            .ok_or_else(|| other("the answer of GitHub is too large"))?;
        let answer: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        if status.is_success() {
            return Ok(answer);
        }
        let why = answer
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("no reason given");
        Err(match status.as_u16() {
            401 => Error::SignIn(why.to_string()),
            code => Error::Other(format!("GitHub answered HTTP {code}: {why}")),
        })
    }

    /// The person's own repository the app was installed on. GitHub also
    /// lists those of others they were invited to: nothing is read from or
    /// written to one that another account owns, or that is public.
    pub async fn repository(&self) -> Result<Repository, Error> {
        let get = |path: String| async move {
            self.call(reqwest::Method::GET, &path, None, LIST_MAX_BYTES)
                .await
        };
        let person = get("/user".into()).await?["id"]
            .as_u64()
            .ok_or_else(|| Error::Other("GitHub did not say who is signed in".into()))?;
        let installations = get("/user/installations?per_page=100".into()).await?;
        for id in installations["installations"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|installation| installation["id"].as_u64())
        {
            for page in 1.. {
                let found = get(format!(
                    "/user/installations/{id}/repositories?per_page=100&page={page}"
                ))
                .await?;
                let list = found["repositories"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                if let Some(repository) = list.iter().find(|one| {
                    one["owner"]["id"].as_u64() == Some(person)
                        && one["name"]
                            .as_str()
                            .is_some_and(|name| name.eq_ignore_ascii_case(REPOSITORY))
                }) {
                    if repository["private"] != json!(true) {
                        return Err(Error::Public);
                    }
                    return Ok(Repository {
                        api: self.clone(),
                        id: repository["id"]
                            .as_u64()
                            .ok_or_else(|| other("GitHub did not say which repository it is"))?,
                        path: format!(
                            "/repos/{}",
                            text(repository, "full_name").map_err(Error::Other)?
                        ),
                        branch: text(repository, "default_branch").map_err(Error::Other)?,
                    });
                }
                if list.len() < 100 {
                    break;
                }
            }
        }
        Err(Error::NoRepository)
    }
}

pub struct Repository {
    api: Api,
    /// GitHub's number for it.
    pub id: u64,
    path: String,
    branch: String,
}

/// The files of the repository at one commit: the blob of each path.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Tree {
    /// The commit and the tree it holds.
    commit: Option<(String, String)>,
    pub files: BTreeMap<String, String>,
}

impl Repository {
    /// `owner/name`.
    pub fn name(&self) -> &str {
        self.path.trim_start_matches("/repos/")
    }

    async fn get(&self, path: &str, max: usize) -> Result<Value, Error> {
        self.api
            .call(
                reqwest::Method::GET,
                &format!("{}{path}", self.path),
                None,
                max,
            )
            .await
    }

    async fn send(&self, method: reqwest::Method, path: &str, body: Value) -> Result<Value, Error> {
        self.api
            .call(
                method,
                &format!("{}{path}", self.path),
                Some(body),
                LIST_MAX_BYTES,
            )
            .await
    }

    /// The repository can be made public at any time, so each sending asks.
    async fn check_private(&self) -> Result<(), Error> {
        match self.get("", LIST_MAX_BYTES).await?["private"] {
            Value::Bool(true) => Ok(()),
            _ => Err(Error::Public),
        }
    }

    pub async fn tree(&self) -> Result<Tree, Error> {
        // A repository without a commit has no branch in this list.
        let branches = self
            .get(
                &format!("/git/matching-refs/heads/{}", self.branch),
                LIST_MAX_BYTES,
            )
            .await;
        let branches = match branches {
            Err(Error::Other(why)) if why.contains("HTTP 409") => return Ok(Tree::default()),
            answer => answer?,
        };
        let name = format!("refs/heads/{}", self.branch);
        let Some(commit) = branches
            .as_array()
            .into_iter()
            .flatten()
            .find(|one| one["ref"] == json!(name))
            .and_then(|one| one["object"]["sha"].as_str())
        else {
            return Ok(Tree::default());
        };
        let held = self
            .get(&format!("/git/commits/{commit}"), LIST_MAX_BYTES)
            .await?;
        let root = text(&held["tree"], "sha").map_err(Error::Other)?;
        let answer = self
            .get(&format!("/git/trees/{root}?recursive=1"), LIST_MAX_BYTES)
            .await?;
        if answer["truncated"] == json!(true) {
            return Err(other("the repository has too many files to list"));
        }
        let files = answer["tree"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|entry| entry["type"] == json!("blob"))
            .filter_map(|entry| {
                Some((
                    entry["path"].as_str()?.to_string(),
                    entry["sha"].as_str()?.to_string(),
                ))
            })
            .collect();
        Ok(Tree {
            commit: Some((commit.to_string(), root)),
            files,
        })
    }

    pub async fn read(&self, blob: &str) -> Result<Vec<u8>, Error> {
        use base64::Engine;
        let answer = self
            .get(&format!("/git/blobs/{blob}"), BLOB_MAX_BYTES)
            .await?;
        let content: String = text(&answer, "content")
            .or_else(|error| match answer["size"].as_u64() {
                Some(0) => Ok(String::new()),
                _ => Err(error),
            })
            .map_err(Error::Other)?
            .split_whitespace()
            .collect();
        base64::engine::general_purpose::STANDARD
            .decode(content)
            .map_err(other)
    }

    /// Puts `changes` (a path and its text, or `None` to remove it) on top
    /// of `tree` as one commit. [`Error::Moved`] when another machine sent
    /// something since `tree` was read.
    pub async fn write(
        &self,
        tree: &Tree,
        changes: &BTreeMap<String, Option<String>>,
        message: &str,
    ) -> Result<(), Error> {
        use base64::Engine;
        self.check_private().await?;
        let Some((parent, root)) = &tree.commit else {
            // The first file makes the branch: the git database of an empty
            // repository takes nothing.
            let encoded = base64::engine::general_purpose::STANDARD
                .encode("The data of InoCode. Keep this repository private.\n");
            self.send(
                reqwest::Method::PUT,
                "/contents/README.md",
                json!({ "message": "Start", "content": encoded, "branch": self.branch }),
            )
            .await?;
            let started = self.tree().await?;
            if started.commit.is_none() {
                return Err(other("the repository is still empty"));
            }
            return Box::pin(self.write(&started, changes, message)).await;
        };
        let entries: Vec<Value> = changes
            .iter()
            .filter(|(path, content)| content.is_some() || tree.files.contains_key(*path))
            .map(|(path, content)| match content {
                Some(content) => {
                    json!({ "path": path, "mode": "100644", "type": "blob", "content": content })
                }
                None => json!({ "path": path, "mode": "100644", "type": "blob", "sha": null }),
            })
            .collect();
        if entries.is_empty() {
            return Ok(());
        }
        let made = self
            .send(
                reqwest::Method::POST,
                "/git/trees",
                json!({ "base_tree": root, "tree": entries }),
            )
            .await?;
        let commit = self
            .send(
                reqwest::Method::POST,
                "/git/commits",
                json!({
                    "message": message,
                    "tree": text(&made, "sha").map_err(Error::Other)?,
                    "parents": [parent],
                }),
            )
            .await?;
        match self
            .send(
                reqwest::Method::PATCH,
                &format!("/git/refs/heads/{}", self.branch),
                json!({ "sha": text(&commit, "sha").map_err(Error::Other)?, "force": false }),
            )
            .await
        {
            Err(Error::Other(why)) if why.contains("HTTP 422") => Err(Error::Moved),
            answer => answer.map(|_| ()),
        }
    }
}
