//! The person's machines, listed in their private GitHub repository, and
//! the tools with which a model works on another one over its remote access
//! (docs/evidence/github-sync.md).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::watch;

use crate::agent_tools::{Answer, Context};
use crate::conversation::ToolSpec;
use crate::github::{Api, Endpoints, Repository};
use crate::remote_client::Remote;
use crate::store::{SessionId, Store};
use crate::{code_transfer, oauth, shell, Core, ErrorInfo};

pub(crate) const LIST: &str = "pc_list";
pub(crate) const RUN: &str = "pc_run";
pub(crate) const TASK: &str = "pc_task";

const FOLDER: &str = "machines/";
/// The machines as last read, and those the person let the model use.
const STATE_FILE: &str = "github-machines.json";
/// Characters of a task's answer that are shown.
const ANSWER_CHARS: usize = 20_000;

/// One machine as its file in the repository says.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Machine {
    #[serde(default)]
    id: String,
    name: String,
    address: String,
    port: u16,
    os: String,
    shell: String,
    /// Whether its remote access was on when it was registered.
    remote: bool,
    #[serde(default)]
    plugins: Vec<String>,
}

impl Machine {
    fn endpoint(&self) -> String {
        match self.address.contains(':') {
            true => format!("[{}]:{}", self.address, self.port),
            false => format!("{}:{}", self.address, self.port),
        }
    }

    /// What passwords and approvals are kept under. The address is part of
    /// it: whoever can write the repository could send the machine's
    /// password elsewhere by changing the address.
    fn key(&self) -> String {
        format!("{} {}", self.id, self.endpoint())
    }

    fn is_phone(&self) -> bool {
        self.os.split(' ').next() == Some("android")
    }

    fn password_store(&self) -> String {
        format!("github-machine/{}", self.key())
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct State {
    /// This machine's id.
    here: String,
    machines: Vec<Machine>,
    /// What the person allowed: a [`Machine::key`], alone, with a folder
    /// there, or with the address code goes through.
    approved: BTreeSet<String>,
    /// The threads the calls started there, by [`Machine::key`].
    threads: BTreeMap<String, BTreeSet<i64>>,
}

/// Keeps two changes of the file from losing one of them.
static CHANGING: Mutex<()> = Mutex::new(());

impl State {
    fn path(store: &Store) -> PathBuf {
        store.files_folder().with_file_name(STATE_FILE)
    }

    fn load(store: &Store) -> Self {
        std::fs::read(Self::path(store))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn change(store: &Store, edit: impl FnOnce(&mut Self)) -> Result<(), String> {
        let _held = CHANGING
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut state = Self::load(store);
        edit(&mut state);
        let path = Self::path(store);
        let text = serde_json::to_vec(&state).map_err(|error| error.to_string())?;
        let new = path.with_extension("json.new");
        std::fs::write(&new, text)
            .and_then(|()| std::fs::rename(&new, &path))
            .map_err(|error| format!("{}: {error}", path.display()))
    }

    fn others(&self) -> impl Iterator<Item = &Machine> {
        self.machines
            .iter()
            .filter(|machine| machine.id != self.here)
    }

    /// The other machine `name` names, by name or id.
    fn find(&self, name: &str) -> Result<Machine, String> {
        let name = name.trim();
        let found: Vec<&Machine> = self
            .others()
            .filter(|machine| machine.id == name || machine.name.eq_ignore_ascii_case(name))
            .collect();
        match found.as_slice() {
            [machine] => Ok((*machine).clone()),
            [] => Err(format!("no other machine \"{name}\" is known")),
            _ => Err(format!(
                "several machines are named \"{name}\"; give the id"
            )),
        }
    }
}

fn folder_key(machine: &Machine, folder: &str) -> String {
    format!("{} folder {folder}", machine.key())
}

fn code_key(machine: &Machine, url: &str) -> String {
    format!("{} code {url}", machine.key())
}

fn failed(error: String) -> ErrorInfo {
    ErrorInfo::new("machine_failed", error)
}

fn invalid(error: impl Into<String>) -> ErrorInfo {
    ErrorInfo::new("invalid_params", error)
}

/// This machine's id in the repository, made at the first need.
fn own_id(store: &Store) -> Result<String, String> {
    let made = crate::github_history::random_id()?;
    State::change(store, |state| {
        if state.here.is_empty() {
            state.here = made;
        }
    })?;
    Ok(State::load(store).here)
}

/// The longest `tailscale` is waited for.
const TAILSCALE: std::time::Duration = std::time::Duration::from_secs(10);

async fn read_all(repository: &Repository) -> Result<Vec<Machine>, ErrorInfo> {
    let tree = repository.tree().await?;
    let mut machines = Vec::new();
    for (path, blob) in &tree.files {
        let Some(id) = path
            .strip_prefix(FOLDER)
            .and_then(|name| name.strip_suffix(".json"))
        else {
            continue;
        };
        // One unreadable file does not hide the other machines.
        if let Ok(machine) = serde_json::from_slice::<Machine>(&repository.read(blob).await?) {
            machines.push(Machine {
                id: id.to_string(),
                ..machine
            });
        }
    }
    machines.sort_by(|a, b| (&a.name, &a.id).cmp(&(&b.name, &b.id)));
    Ok(machines)
}

/// This machine's name and address in the tailnet; none when Tailscale is
/// not here or not running.
async fn tailscale() -> Option<(String, String)> {
    let programs = [
        "tailscale",
        r"C:\Program Files\Tailscale\tailscale.exe",
        "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
    ];
    let mut said = None;
    for program in programs {
        let mut command = tokio::process::Command::new(program);
        command
            .args(["status", "--json", "--peers=false"])
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        if let Ok(output) = tokio::time::timeout(TAILSCALE, command.output())
            .await
            .ok()?
        {
            said = Some(output);
            break;
        }
    }
    let output = said?;
    let status: Value = serde_json::from_slice(&output.stdout).ok()?;
    if status["BackendState"] != "Running" {
        return None;
    }
    let own = &status["Self"];
    let addresses: Vec<&str> = own["TailscaleIPs"]
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let address = addresses
        .iter()
        .find(|address| !address.contains(':'))
        .or(addresses.first())?;
    Some((
        own["HostName"].as_str().unwrap_or_default().to_string(),
        address.to_string(),
    ))
}

fn text<'a>(params: &'a Value, name: &str) -> Option<&'a str> {
    params
        .get(name)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

fn required<'a>(params: &'a Value, name: &str) -> Result<&'a str, ErrorInfo> {
    text(params, name).ok_or_else(|| invalid(format!("\"{name}\" is missing")))
}

impl Core {
    fn machine_view(&self, state: &State) -> Result<Value, ErrorInfo> {
        let passwords = oauth::Store::load(self.credentials_path()?)
            .map_err(|error| ErrorInfo::new("provider_config", error))?;
        let machines: Vec<Value> = state
            .machines
            .iter()
            .map(|machine| {
                let mut view = json!(machine);
                view["endpoint"] = json!(machine.endpoint());
                view["here"] = json!(machine.id == state.here);
                view["password_set"] =
                    json!(passwords.credential(&machine.password_store()).is_some());
                view
            })
            .collect();
        Ok(json!({ "machines": machines }))
    }

    /// `github/register {name?, address?}`: puts this machine into the list
    /// of the person's machines, or its entry up to date. Its remote access
    /// is not turned on.
    pub async fn github_register(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let _busy = self.github.busy.lock().await;
        let store = self.store()?;
        let id = own_id(store).map_err(failed)?;
        let server = self.settings().await?.server;
        let (host, found) = tailscale().await.unzip();
        let found = match found {
            Some(found) => Some(found),
            None => crate::phone::tailnet_address(store).await,
        };
        let address = text(params, "address")
            .map(str::to_string)
            .or(found)
            .ok_or_else(|| {
                invalid("Tailscale is not running here; start it, or give this machine's address")
            })?;
        let odd = |c: char| c.is_whitespace() || c.is_control() || "/@?#\\[]".contains(c);
        let port = address.contains(':') && address.parse::<std::net::Ipv6Addr>().is_err();
        if port || address.contains(odd) {
            return Err(invalid(
                "\"address\" is a name or an address without a port",
            ));
        }
        let name = text(params, "name")
            .map(str::to_string)
            .or(host.filter(|host| !host.is_empty()))
            .unwrap_or_else(|| address.clone());
        let plugins = self.plugins().await?["plugins"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|plugin| plugin["id"].as_str().map(str::to_string))
            .collect();
        let machine = Machine {
            id: id.clone(),
            name,
            address,
            port: server
                .remote_port
                .unwrap_or(crate::settings::DEFAULT_REMOTE_PORT),
            os: format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
            shell: shell::COMMAND_SHELL.into(),
            remote: server.remote == Some(true),
            plugins,
        };
        let repository = self.github_repository().await?;
        let tree = repository.tree().await?;
        let file =
            serde_json::to_string_pretty(&machine).map_err(|error| failed(error.to_string()))?;
        let changes = BTreeMap::from([(format!("{FOLDER}{id}.json"), Some(file + "\n"))]);
        repository.write(&tree, &changes, "Machine").await?;
        self.keep_machines(store, &repository, id).await
    }

    async fn keep_machines(
        &self,
        store: &Store,
        repository: &Repository,
        id: String,
    ) -> Result<Value, ErrorInfo> {
        let machines = read_all(repository).await?;
        State::change(store, |state| {
            state.here = id;
            state.machines = machines;
        })
        .map_err(failed)?;
        self.machine_view(&State::load(store))
    }

    /// `github/machines`: the person's machines, read anew.
    pub async fn github_machines(&self) -> Result<Value, ErrorInfo> {
        let store = self.store()?;
        let id = own_id(store).map_err(failed)?;
        let repository = self.github_repository().await?;
        self.keep_machines(store, &repository, id).await
    }

    /// The address and port of the other machine `name`, for the person to
    /// check before giving its password.
    pub fn machine_endpoint(&self, name: &str) -> Result<String, ErrorInfo> {
        State::load(self.store()?)
            .find(name)
            .map(|machine| machine.endpoint())
            .map_err(failed)
    }

    /// `github/machines/password {machine, password, endpoint?}`: keeps the
    /// password of another machine's remote access once it let this one in.
    /// With `endpoint`, the address the person was shown, it goes to no other.
    pub async fn github_machine_password(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let machine = State::load(self.store()?)
            .find(required(params, "machine")?)
            .map_err(failed)?;
        if text(params, "endpoint").is_some_and(|shown| shown != machine.endpoint()) {
            return Err(failed(format!(
                "the address of {} is now {}; try again",
                machine.name,
                machine.endpoint()
            )));
        }
        let password = params["password"]
            .as_str()
            .filter(|password| !password.is_empty())
            .ok_or_else(|| invalid("\"password\" is missing"))?;
        Remote::connect(&machine.endpoint(), password)
            .await
            .map_err(|error| failed(error.to_string()))?;
        oauth::Store::load(self.credentials_path()?)
            .and_then(|mut store| {
                store.update(&machine.password_store(), |credential| {
                    credential.api_key = Some(password.to_string());
                })
            })
            .map_err(|error| ErrorInfo::new("provider_config", error))?;
        Ok(json!({ "machine": machine.name, "password_set": true }))
    }

    /// `pc/run {thread_id, command, wait_seconds?, outside_sandbox?}` and
    /// `pc/job {thread_id, id, input?, wait_seconds?, stop?}`: the `shell`
    /// and `job` tools in a thread here, for a model on another machine.
    pub async fn machine_shell(
        &self,
        thread: SessionId,
        params: &Value,
        job: bool,
    ) -> Result<Value, ErrorInfo> {
        let folder = self.thread_folder(thread).await?;
        let store = self.store()?;
        let (_running, cancel) = watch::channel(false);
        let place = shell::Place {
            session: thread,
            folder: folder.as_deref(),
            logs: store.files_folder().join("logs"),
            cancel,
            sandboxed: crate::sandbox::enabled(),
            programs: crate::plugins::programs(store),
            activity: store.activity(),
        };
        let arguments = params.to_string();
        let said = match job {
            true => shell::job(place, &arguments).await,
            false => shell::shell(place, &arguments).await,
        };
        let (text, error) = said.map_or_else(|text| (text, true), |text| (text, false));
        Ok(json!({ "text": text, "is_error": error }))
    }

    /// `pc/screen {op, params}`: the screen of this phone, for a model on
    /// another machine.
    pub async fn machine_screen(&self, params: &Value) -> Result<Value, ErrorInfo> {
        crate::phone::asked_from_afar(self.store()?, params)
            .await
            .map_err(failed)
    }

    /// `pc/receive {url, branch, commit, user}`: the code another machine
    /// passed, in a folder here.
    pub async fn machine_receive(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let own = passing(self.store()?);
        let (folder, stashed) = code_transfer::receive(
            required(params, "url")?,
            required(params, "branch")?,
            required(params, "commit")?,
            required(params, "user")?,
            &own,
        )
        .await
        .map_err(failed)?;
        Ok(json!({ "folder": folder.to_string_lossy(), "stashed": stashed }))
    }
}

/// Where inocode's own repositories and the folders of passed code are.
fn passing(store: &Store) -> PathBuf {
    store.files_folder().join("passed")
}

/// The tools, when the person has another machine.
pub(crate) fn specs(store: &Store) -> Vec<ToolSpec> {
    if State::load(store).others().next().is_none() {
        return Vec::new();
    }
    let pc = json!({"type": "string", "description": "The machine's name or id from pc_list."});
    let folder = json!({
        "type": "string",
        "description": "A project folder on that machine. Give one of folder, send_code and thread."
    });
    let send_code = json!({
        "type": "boolean",
        "description": "Work there on this project's code as it is now: the tracked files, \
            committed or not, go through a temporary branch of the repository's origin. New \
            files are sent once `git add` was run on them."
    });
    let thread = json!({
        "type": "integer",
        "description": "Go on in the thread an earlier call returned, in its folder."
    });
    vec![
        ToolSpec {
            name: LIST.into(),
            description: "List the person's other machines, with their system and shell, that \
                pc_run and pc_task work on."
                .into(),
            parameters: json!({"type": "object", "properties": {}}),
        },
        ToolSpec {
            name: RUN.into(),
            description: "Run a command in the shell of another machine of the person, such as a \
                build or test on another system. A command still running after wait_seconds goes \
                on there as a job: call again with thread and job to wait for it, type to it or \
                stop it."
                .into(),
            parameters: json!({
                "type": "object",
                "required": ["pc"],
                "properties": {
                    "pc": pc.clone(),
                    "command": {"type": "string", "description": "In the syntax of that machine's shell."},
                    "folder": folder.clone(),
                    "send_code": send_code.clone(),
                    "thread": thread.clone(),
                    "job": {"type": "integer", "description": "The running job, in place of command."},
                    "input": {"type": "string", "description": "Text typed to the job."},
                    "stop": {"type": "boolean", "description": "Stop the job."},
                    "wait_seconds": {"type": "number", "minimum": 0, "maximum": 600},
                    "outside_sandbox": {
                        "type": "boolean",
                        "description": "Run it outside that machine's sandbox, as when a build must \
                            write outside its folder."
                    }
                }
            }),
        },
        ToolSpec {
            name: TASK.into(),
            description:
                "Give a task to the inocode of another machine of the person and wait for \
                its answer. It works with that machine's own model and settings, knows nothing of \
                this conversation, and what needs an approval there is declined. What it changes \
                stays in its folder there."
                    .into(),
            parameters: json!({
                "type": "object",
                "required": ["pc", "task"],
                "properties": {
                    "pc": pc,
                    "task": {"type": "string"},
                    "folder": folder,
                    "send_code": send_code,
                    "thread": thread
                }
            }),
        },
    ]
}

#[derive(Debug, Clone, Deserialize)]
struct Call {
    pc: String,
    command: Option<String>,
    task: Option<String>,
    folder: Option<String>,
    #[serde(default)]
    send_code: bool,
    thread: Option<i64>,
    job: Option<u64>,
    input: Option<String>,
    #[serde(default)]
    stop: bool,
    wait_seconds: Option<f64>,
    #[serde(default)]
    outside_sandbox: bool,
}

/// Whether the call runs outside the other machine's sandbox.
pub(crate) fn leaves_sandbox(name: &str, arguments: &str) -> bool {
    name == RUN && serde_json::from_str::<Call>(arguments).is_ok_and(|call| call.outside_sandbox)
}

/// Whether the call runs or types into a command on a machine that has no
/// sandbox: a phone.
pub(crate) fn unconfined(store: &Store, name: &str, arguments: &str) -> bool {
    name == RUN
        && serde_json::from_str::<Call>(arguments).is_ok_and(|call| {
            (call.command.is_some() || call.input.is_some()) && {
                let state = State::load(store);
                state.find(&call.pc).is_ok_and(|machine| {
                    machine.is_phone() || state.approved.contains(&phone_key(&machine))
                })
            }
        })
}

/// Kept with the approval of a phone: the list of machines comes from
/// GitHub, where its system can be changed.
fn phone_key(machine: &Machine) -> String {
    format!("phone {}", machine.key())
}

/// Whether one of the other machines is a phone.
pub(crate) fn has_phone(store: &Store) -> bool {
    State::load(store).others().any(Machine::is_phone)
}

/// The name of the phone `name` names, and what approvals for it are kept
/// under.
pub(crate) fn phone(store: &Store, name: &str) -> Result<(String, String), String> {
    let machine = State::load(store).find(name)?;
    match machine.is_phone() {
        true => Ok((machine.name.clone(), machine.key())),
        false => Err(format!("{} is not a phone", machine.name)),
    }
}

/// Sends `pc/screen` to the phone `name`, as long as it is still the one of
/// `key`.
pub(crate) async fn ask_phone(
    store: &Store,
    name: &str,
    key: &str,
    params: Value,
) -> Result<Value, String> {
    let machine = State::load(store).find(name)?;
    if machine.key() != key {
        return Err(format!("the address of {name} changed; try again"));
    }
    let remote = Remote::connect(&machine.endpoint(), &password(store, &machine)?)
        .await
        .map_err(|error| error.to_string())?;
    Session { remote, last: 0 }.ask("pc/screen", params).await
}

fn password(store: &Store, machine: &Machine) -> Result<String, String> {
    oauth::Store::load(crate::connectors::store_beside(store))?
        .credential(&machine.password_store())
        .and_then(|credential| credential.api_key.clone())
        .ok_or_else(|| {
            format!(
                "the password of {name}'s remote access is not known here, or its address changed. \
                 The person sets it with: inocode-server github password \"{name}\"",
                name = machine.name
            )
        })
}

/// The command the call runs on the other machine.
pub(crate) fn command(name: &str, arguments: &str) -> Option<String> {
    (name == RUN).then(|| serde_json::from_str::<Call>(arguments).ok()?.command)?
}

/// What a call does for the first time.
pub(crate) struct First {
    /// For the person, who is asked about it whatever the approval mode.
    pub reason: String,
    keys: Vec<String>,
}

/// Keeps what the person allowed; the call uses nothing else.
pub(crate) fn approve(store: &Store, first: First) -> Result<(), String> {
    State::change(store, |state| state.approved.extend(first.keys))
}

/// What the call does for the first time: the machine, the folder there or
/// the place code goes through on the way.
pub(crate) async fn first_use(
    store: &Store,
    folder: Option<&Path>,
    name: &str,
    arguments: &str,
) -> Option<First> {
    if name != RUN && name != TASK {
        return None;
    }
    let call: Call = serde_json::from_str(arguments).ok()?;
    let state = State::load(store);
    let machine = state.find(&call.pc).ok()?;
    let (mut reasons, mut keys) = (Vec::new(), Vec::new());
    let mut ask = |key: String, reason: String| {
        if !state.approved.contains(&key) {
            keys.push(key);
            reasons.push(reason);
        }
    };
    let later = match machine.is_phone() {
        true => "every command there is asked for, as a phone has no sandbox",
        false => "later calls there follow the approval mode",
    };
    ask(
        machine.key(),
        format!(
            "it is the first use of your machine {} ({}); {later}",
            machine.name,
            machine.endpoint()
        ),
    );
    if let Some(there) = &call.folder {
        ask(
            folder_key(&machine, there),
            format!(
                "it is the first work in the folder {there} of {}",
                machine.name
            ),
        );
    }
    if let (true, Some(folder)) = (call.send_code, folder) {
        // Without an address the call itself says what is wrong.
        if let Ok(url) = code_transfer::origin(folder).await {
            ask(
                code_key(&machine, &url),
                format!(
                    "this project's whole repository, with changes not committed, goes through a \
                     temporary branch of {url}, where everyone who can read it can see them"
                ),
            );
        }
    }
    if !keys.is_empty() && machine.is_phone() {
        keys.push(phone_key(&machine));
    }
    (!keys.is_empty()).then(|| First {
        reason: reasons.join("; "),
        keys,
    })
}

/// Runs one of the tools; `None` when `name` is not one of them.
pub(crate) async fn run(context: &Context<'_>, name: &str, arguments: &str) -> Option<Answer> {
    let answer = match name {
        LIST => list(context.store).await,
        // The other machine's inocode chooses its model by its own settings.
        TASK if crate::limited(context.store, context.session)
            .await
            .unwrap_or(true) =>
        {
            Err(
                "Not run: this thread is limited to chosen models, and the other machine would \
                 work with a model of its own. Do the task here, or tell the person."
                    .to_string(),
            )
        }
        RUN | TASK => {
            let call = match serde_json::from_str::<Call>(arguments) {
                Ok(call) => call,
                Err(error) => return Some((format!("invalid arguments: {error}"), true)),
            };
            let work = work(
                context.store.clone(),
                context.session,
                context.folder.map(Path::to_path_buf),
                context.cancel.clone(),
                name == TASK,
                call,
            );
            // On a task of its own: when the turn stops, the temporary
            // branch is still removed and the other machine told.
            match tokio::spawn(work).await {
                Ok(answer) => answer,
                Err(error) => Err(error.to_string()),
            }
        }
        _ => return None,
    };
    Some(answer.unwrap_or_else(|error| (error, true)))
}

async fn list(store: &Store) -> Result<Answer, String> {
    let read = async {
        let api = Api::open(
            crate::connectors::store_beside(store),
            &Endpoints::default(),
        )
        .await?;
        read_all(&api.repository().await?).await
    };
    let note = match read.await {
        Ok(machines) => {
            State::change(store, |state| state.machines = machines)?;
            String::new()
        }
        Err(error) => format!("\nNot read anew from GitHub: {}", error.message),
    };
    let lines: Vec<String> = State::load(store)
        .others()
        .map(|machine| {
            format!(
                "- {} (id {}): {}; {}{}",
                machine.name,
                machine.id,
                machine.os,
                machine.shell,
                match machine.remote {
                    true => "",
                    false => "; its remote access was off when it was registered",
                }
            )
        })
        .collect();
    Ok((format!("{}{note}", lines.join("\n")), false))
}

/// A connection with the numbers of its requests.
struct Session {
    remote: Remote,
    last: u64,
}

impl Session {
    async fn send(&mut self, method: &str, params: Value) -> Result<u64, String> {
        self.last += 1;
        let request = json!({"id": self.last, "method": method, "params": params});
        self.remote
            .send(self.last, &request)
            .await
            .map_err(|error| error.to_string())?;
        Ok(self.last)
    }

    async fn ask(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.send(method, params).await?;
        loop {
            let (stream, mut answer) = self
                .remote
                .receive()
                .await
                .map_err(|error| error.to_string())?;
            if stream != id {
                continue;
            }
            return match answer["error"]["message"].as_str() {
                Some(error) => Err(format!("{method}: {error}")),
                None => Ok(answer["result"].take()),
            };
        }
    }
}

async fn work(
    store: Store,
    session: SessionId,
    folder: Option<PathBuf>,
    cancel: watch::Receiver<bool>,
    task: bool,
    call: Call,
) -> Result<Answer, String> {
    let state = State::load(&store);
    let machine = state.find(&call.pc)?;
    let places = [call.folder.is_some(), call.send_code, call.thread.is_some()];
    if places.iter().filter(|given| **given).count() != 1 {
        return Err("give exactly one of folder, send_code and thread".into());
    }
    let words = if task { &call.task } else { &call.command };
    let given = words
        .as_deref()
        .is_some_and(|words| !words.trim().is_empty());
    if given == (!task && call.job.is_some()) {
        return Err("give what to run: one of command and job, or the task".into());
    }
    let password = password(&store, &machine)?;
    let allowed = |key: &str, what: &str| match state.approved.contains(key) {
        true => Ok(()),
        false => Err(format!("the person did not allow {what}")),
    };
    allowed(&machine.key(), "this machine")?;
    if let Some(folder) = &call.folder {
        allowed(&folder_key(&machine, folder), "this folder there")?;
    }
    let url = match (call.send_code, &folder) {
        (true, Some(folder)) => {
            let url = code_transfer::origin(folder).await?;
            allowed(
                &code_key(&machine, &url),
                &format!("sending the code through {url}"),
            )?;
            url
        }
        _ => String::new(),
    };
    if let Some(thread) = call.thread {
        let started = state.threads.get(&machine.key());
        if !started.is_some_and(|threads| threads.contains(&thread)) {
            return Err(format!("no earlier call started the thread {thread} there"));
        }
    }
    let remote = Remote::connect(&machine.endpoint(), &password)
        .await
        .map_err(|error| error.to_string())?;
    let mut there = Session { remote, last: 0 };
    let mut told = Vec::new();
    let thread = match call.thread {
        Some(thread) => thread,
        None => {
            let place = match (&call.folder, folder) {
                (Some(folder), _) => folder.clone(),
                (None, Some(folder)) => {
                    let user = format!("{}-{}", state.here, session.0);
                    pass(&store, &mut there, &folder, &url, &user, &mut told).await?
                }
                (None, None) => return Err("this thread has no project folder".into()),
            };
            let started = there
                .ask("thread/start", json!({ "project": place }))
                .await?;
            let thread = started["thread_id"]
                .as_i64()
                .ok_or("the other machine started no thread")?;
            State::change(&store, |state| {
                state
                    .threads
                    .entry(machine.key())
                    .or_default()
                    .insert(thread);
            })?;
            told.push(format!("Folder there: {place}"));
            if !task {
                let title = shell::cut(words.as_deref().unwrap_or_default(), 60);
                let named = json!({ "thread_id": thread, "title": title });
                let _ = there.ask("thread/rename", named).await;
            }
            thread
        }
    };
    told.push(format!("On {}, thread {thread}:", machine.name));
    if *cancel.borrow() {
        return Err("Stopped with the turn before it ran.".into());
    }
    let (text, error) = match task {
        true => {
            let task = call.task.unwrap_or_default();
            assign(&mut there, thread, &task, cancel).await?
        }
        false => {
            let mut params = json!({ "thread_id": thread });
            if let Some(seconds) = call.wait_seconds {
                params["wait_seconds"] = json!(seconds);
            }
            let method = match call.job {
                Some(job) => {
                    params["id"] = json!(job);
                    params["stop"] = json!(call.stop);
                    params["input"] = json!(call.input);
                    "pc/job"
                }
                None => {
                    params["command"] = json!(call.command);
                    params["outside_sandbox"] = json!(call.outside_sandbox);
                    "pc/run"
                }
            };
            let answer = there.ask(method, params).await?;
            (
                answer["text"].as_str().unwrap_or_default().to_string(),
                answer["is_error"] == true,
            )
        }
    };
    told.push(text);
    Ok((told.join("\n"), error))
}

/// Brings this project's code to the other machine and returns its folder.
async fn pass(
    store: &Store,
    there: &mut Session,
    folder: &Path,
    url: &str,
    user: &str,
    told: &mut Vec<String>,
) -> Result<String, String> {
    let own = passing(store);
    let sent = code_transfer::send(folder, url, &own).await?;
    let received = there
        .ask(
            "pc/receive",
            json!({"url": sent.url, "branch": sent.branch, "commit": sent.commit, "user": user}),
        )
        .await;
    if let Err(error) = code_transfer::withdraw(&sent, &own).await {
        told.push(format!(
            "The temporary branch {} could not be removed from {}: {error}",
            sent.branch, sent.url
        ));
    }
    let received = received?;
    if !sent.left_out.is_empty() {
        told.push(format!(
            "Not sent, as git does not track them: {}",
            sent.left_out.join(", ")
        ));
    }
    if received["stashed"] == true {
        told.push("Changes made in the folder there before were put aside with git stash.".into());
    }
    match received["folder"].as_str() {
        Some(top) if sent.inside.is_empty() => Ok(top.to_string()),
        Some(top) => Ok(format!("{top}/{}", sent.inside)),
        None => Err("the other machine named no folder".into()),
    }
}

/// Has the other machine's inocode do `task` and returns its last answer.
async fn assign(
    there: &mut Session,
    thread: i64,
    task: &str,
    mut cancel: watch::Receiver<bool>,
) -> Result<Answer, String> {
    let turn = there
        .send("turn/start", json!({ "thread_id": thread, "prompt": task }))
        .await?;
    let mut last = String::new();
    let mut declined = Vec::new();
    let mut stopping = false;
    loop {
        let (stream, event) = tokio::select! {
            received = there.remote.receive() => received.map_err(|error| {
                format!("{error}. The task may go on there in thread {thread}")
            })?,
            () = crate::turn::cancelled(&mut cancel), if !stopping => {
                stopping = true;
                there.send("cancel", json!({ "request_id": turn })).await?;
                continue;
            }
        };
        if stream != turn {
            continue;
        }
        if event.get("event").is_none() {
            if let Some(error) = event["error"]["message"].as_str() {
                return Err(format!("turn/start: {error}"));
            }
        }
        let ended = match event["event"].as_str().unwrap_or_default() {
            "message" => {
                let body = &event["message"]["message"]["body"];
                if body["role"] == "assistant" {
                    let text: String = body["parts"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|part| part["type"] == "text")
                        .filter_map(|part| part["text"].as_str())
                        .collect();
                    if !text.is_empty() {
                        last = text;
                    }
                }
                continue;
            }
            "elicitation" => {
                let asked = &event["elicitation"];
                let why = asked["reason"].as_str().or(asked["message"].as_str());
                declined.push(why.unwrap_or("a question for the person").to_string());
                let answer = json!({
                    "thread_id": thread, "elicitation": asked["id"], "action": "decline"
                });
                there.send("turn/answer", answer).await?;
                continue;
            }
            "completed" => None,
            "failed" => Some(format!(
                "The task failed there: {}",
                event["error"]["message"]
                    .as_str()
                    .unwrap_or("unknown error")
            )),
            "cancelled" => Some("The task was stopped there.".to_string()),
            _ => continue,
        };
        let mut text = shell::cut(&last, ANSWER_CHARS);
        for why in &declined {
            text.push_str(&format!("\nDeclined there, as nobody was asked: {why}"));
        }
        if let Some(ended) = &ended {
            text.push_str(&format!("\n{ended}"));
        }
        return Ok((text, ended.is_some()));
    }
}
