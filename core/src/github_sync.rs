//! What InoCode keeps in the person's private GitHub repository
//! (docs/evidence/github-sync.md): the sign-in and the shared settings.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::github::{self, Api, Endpoints, Error, Repository};
use crate::{oauth, settings, Core, ErrorInfo};

/// The file of the shared settings in the repository.
const SETTINGS_FILE: &str = "settings.json";
/// What this machine and the repository last agreed on, beside the database.
const AGREED_FILE: &str = "github-settings.json";

enum State {
    Waiting,
    Done,
    Failed(String),
}

struct SignIn {
    shown: Value,
    state: State,
    task: Option<tokio::task::AbortHandle>,
}

/// The sign-in in progress; a new one takes the place of the one before.
#[derive(Default)]
pub(crate) struct GitHub {
    endpoints: Endpoints,
    sign_in: Arc<Mutex<Option<SignIn>>>,
    /// Held while the repository is compared and written.
    pub(crate) busy: tokio::sync::Mutex<()>,
}

impl GitHub {
    pub(crate) fn new(endpoints: Endpoints) -> Self {
        Self {
            endpoints,
            ..Self::default()
        }
    }
}

fn locked(sign_in: &Mutex<Option<SignIn>>) -> MutexGuard<'_, Option<SignIn>> {
    sign_in.lock().unwrap_or_else(PoisonError::into_inner)
}

impl From<Error> for ErrorInfo {
    fn from(error: Error) -> Self {
        let code = match &error {
            Error::SignIn(_) => "github_sign_in",
            Error::NoRepository => "github_no_repository",
            Error::Public => "github_public",
            Error::Moved => "github_moved",
            Error::Other(_) => "github_failed",
        };
        ErrorInfo::new(code, error.to_string())
    }
}

/// Keeps `credential` as the only GitHub account.
fn keep(store: &Path, credential: oauth::Credential) -> Result<(), String> {
    let mut store = oauth::Store::load(store.to_path_buf())?;
    let kept = store.add_signed_in(github::STORE, credential)?;
    let others: Vec<String> = store
        .accounts(github::STORE)
        .into_iter()
        .map(|account| account.id)
        .filter(|id| *id != kept.account)
        .collect();
    for id in others {
        store.remove_account(github::STORE, &id)?;
    }
    Ok(())
}

/// The names of the sections `a` and `b` hold differently.
fn differing(a: &Value, b: &Value) -> Vec<String> {
    settings::SHARED
        .iter()
        .filter(|name| a.get(**name) != b.get(**name))
        .map(|name| name.to_string())
        .collect()
}

/// The providers of `there` whose own address is not the one used here, and
/// a mark of just these. Keys and sign-ins stay on each machine and would go
/// to a new address, which whoever can write the repository can put there.
fn new_addresses(here: &Value, there: &Value) -> Option<(Value, String)> {
    let mut found = Map::new();
    for (id, provider) in there["providers"].as_object().into_iter().flatten() {
        let own = &here["providers"][id];
        let (address, kind) = (&provider["base_url"], &provider["kind"]);
        if !address.is_null() && (address, kind) != (&own["base_url"], &own["kind"]) {
            let change = json!({ "kind": kind, "here": own["base_url"], "there": address });
            found.insert(id.clone(), change);
        }
    }
    if found.is_empty() {
        return None;
    }
    let found = Value::Object(found);
    let mark = Sha256::digest(found.to_string())[..12]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Some((found, mark))
}

impl Core {
    /// Signs in to GitHub at `endpoints` instead of github.com.
    pub fn with_github(mut self, endpoints: Endpoints) -> Self {
        self.github = GitHub::new(endpoints);
        self
    }

    /// `github/status`: who is signed in, the sign-in in progress, and
    /// whether the app may use the repository.
    pub async fn github_status(&self) -> Result<Value, ErrorInfo> {
        let store = oauth::Store::load(self.credentials_path()?)
            .map_err(|error| ErrorInfo::new("provider_config", error))?;
        let accounts = store.accounts(github::STORE);
        let mut view = json!({
            "account": accounts.first().and_then(|account| account.account_id.clone()),
            "available": !self.github.endpoints.client_id.is_empty(),
            "sign_in": self.github_sign_in(),
            "passphrase_set": store.credential(crate::github_history::KEY_STORE).is_some(),
            "auto_backup": self.settings().await?.server.github_backup == Some(true),
            "last_backup": self.last_backup().await,
        });
        if !accounts.is_empty() {
            match self.github_repository().await {
                Ok(repository) => view["repository"] = json!(repository.name()),
                Err(error) => {
                    view["error"] = json!({ "code": error.code, "message": error.message })
                }
            }
        }
        Ok(view)
    }

    fn github_sign_in(&self) -> Value {
        match &*locked(&self.github.sign_in) {
            None => Value::Null,
            Some(sign_in) => {
                let mut view = sign_in.shown.clone();
                let (state, error) = match &sign_in.state {
                    State::Waiting => ("waiting", None),
                    State::Done => ("done", None),
                    State::Failed(error) => ("failed", Some(error)),
                };
                view["status"] = json!(state);
                if let Some(error) = error {
                    view["error"] = json!(error);
                }
                view
            }
        }
    }

    /// `github/login`: a code to enter on GitHub's page.
    pub async fn github_login(&self) -> Result<Value, ErrorInfo> {
        let failed = |error: String| ErrorInfo::new("github_failed", error);
        let endpoints = self.github.endpoints.clone();
        if endpoints.client_id.is_empty() {
            return Err(failed("this build of InoCode has no GitHub App yet".into()));
        }
        let store = self.credentials_path()?;
        let client = github::client().map_err(failed)?;
        let device = github::start(&client, &endpoints).await.map_err(failed)?;
        let shown = json!({ "url": device.verification_uri, "user_code": device.user_code });
        let mut current = locked(&self.github.sign_in);
        if let Some(task) = current.take().and_then(|before| before.task) {
            task.abort();
        }
        let sign_in = Arc::clone(&self.github.sign_in);
        // The lock held here keeps the task from finishing before its entry is there.
        let task = tokio::spawn(async move {
            let finished = github::finish(&client, &endpoints, &device)
                .await
                .and_then(|credential| keep(&store, credential));
            if let Some(entry) = locked(&sign_in).as_mut() {
                entry.state = match finished {
                    Ok(()) => State::Done,
                    Err(error) => State::Failed(error),
                };
            }
        });
        *current = Some(SignIn {
            shown,
            state: State::Waiting,
            task: Some(task.abort_handle()),
        });
        drop(current);
        Ok(self.github_sign_in())
    }

    /// `github/logout`: forgets the sign-in on this machine.
    pub async fn github_logout(&self) -> Result<Value, ErrorInfo> {
        if let Some(task) = locked(&self.github.sign_in).take().and_then(|one| one.task) {
            task.abort();
        }
        oauth::Store::load(self.credentials_path()?)
            .and_then(|mut store| store.remove_provider(github::STORE))
            .map_err(|error| ErrorInfo::new("provider_config", error))?;
        Ok(json!({ "account": null }))
    }

    pub(crate) async fn github_repository(&self) -> Result<Repository, ErrorInfo> {
        let api = Api::open(self.credentials_path()?, &self.github.endpoints).await?;
        Ok(api.repository().await?)
    }

    fn agreed_path(&self) -> Result<PathBuf, ErrorInfo> {
        Ok(self.settings_path()?.with_file_name(AGREED_FILE))
    }

    /// `github/settings {use?, confirm?}`: sends the settings when only this machine
    /// changed them, takes them when only the repository did, and reports
    /// the sections that differ when both did. `use` is `"here"` or
    /// `"there"`, the side the person chose. Provider addresses that are new
    /// here are reported first and taken with the `confirm` that came with
    /// them.
    pub async fn github_settings(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let chosen = match params.get("use").and_then(Value::as_str) {
            None => None,
            Some("here") => Some(true),
            Some("there") => Some(false),
            Some(_) => {
                return Err(ErrorInfo::new(
                    "invalid_params",
                    "\"use\" is \"here\" or \"there\"",
                ))
            }
        };
        let _busy = self.github.busy.lock().await;
        let path = self.writable_settings().await?;
        let invalid = |error: String| ErrorInfo::new("settings_invalid", error);
        let here = settings::shared(&path).await.map_err(invalid)?;
        let repository = self.github_repository().await?;
        let tree = repository.tree().await?;
        let there = match tree.files.get(SETTINGS_FILE) {
            None => None,
            Some(blob) => {
                let read: Value =
                    serde_json::from_slice(&repository.read(blob).await?).map_err(|_| {
                        invalid(format!("{SETTINGS_FILE} in the repository is no JSON"))
                    })?;
                Some(read)
            }
        };
        let agreed_path = self.agreed_path()?;
        let agreed: Option<Value> = tokio::fs::read(&agreed_path)
            .await
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            // What was agreed on with another account's repository says
            // nothing about this one.
            .filter(|agreed| agreed["repository"] == json!(repository.id))
            .map(|mut agreed| agreed["shared"].take());
        let send = match &there {
            None => true,
            Some(there) => {
                let sections = differing(&here, there);
                if sections.is_empty() {
                    self.agree(&agreed_path, &repository, &here).await?;
                    return Ok(json!({ "outcome": "same" }));
                }
                let unchanged = |side: &Value| {
                    agreed
                        .as_ref()
                        .is_some_and(|agreed| differing(agreed, side).is_empty())
                };
                match chosen {
                    Some(here) => here,
                    None if unchanged(there) => true,
                    None if unchanged(&here) => false,
                    None => return Ok(json!({ "outcome": "conflict", "sections": sections })),
                }
            }
        };
        if send {
            let text = serde_json::to_string_pretty(&here)
                .map_err(|error| ErrorInfo::new("internal", error.to_string()))?;
            let changes = BTreeMap::from([(SETTINGS_FILE.to_string(), Some(text + "\n"))]);
            repository.write(&tree, &changes, "Settings").await?;
            self.agree(&agreed_path, &repository, &here).await?;
            return Ok(json!({ "outcome": "sent" }));
        }
        let there = there.unwrap_or_else(|| Value::Object(Map::new()));
        if let Some((providers, mark)) = new_addresses(&here, &there) {
            if params.get("confirm").and_then(Value::as_str) != Some(&mark) {
                return Ok(json!({
                    "outcome": "addresses", "providers": providers, "confirm": mark,
                }));
            }
        }
        settings::set_shared(&path, &there, &here)
            .await
            .map_err(invalid)?;
        self.agree(&agreed_path, &repository, &there).await?;
        Ok(json!({ "outcome": "taken" }))
    }

    async fn agree(
        &self,
        path: &Path,
        repository: &Repository,
        shared: &Value,
    ) -> Result<(), ErrorInfo> {
        let agreed = json!({ "repository": repository.id, "shared": shared });
        tokio::fs::write(path, agreed.to_string())
            .await
            .map_err(|error| ErrorInfo::new("internal", format!("{}: {error}", path.display())))
    }
}
