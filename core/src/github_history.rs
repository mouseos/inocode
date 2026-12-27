//! The chats in the person's private GitHub repository
//! (docs/evidence/github-sync.md): one encrypted file for each, written
//! when the chat changed, and read back on another machine.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::Path;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::conversation::{Body, Image, Message};
use crate::github::{Error, Repository, Tree};
use crate::store::{SessionId, Store, ThreadSummary};
use crate::store_imports::Extraction;
use crate::{oauth, Core, ErrorInfo};

/// How the key is made from the passphrase, for every machine.
const KEY_FILE: &str = "chats/key.json";
const FOLDER: &str = "chats/";
const ENDING: &str = ".enc";
/// The name of the key in the credential store.
const KEY_STORE: &str = "github-chats";
/// `imports.source` of a restored chat.
const SOURCE: &str = "github";
/// Whoever gets the repository can try passphrases without end.
const PASSPHRASE_MIN: usize = 12;
const COMMIT_BYTES: usize = 8 * 1024 * 1024;
/// GitHub refuses files over 100 MiB.
const FILE_MAX_BYTES: usize = 90 * 1024 * 1024;
const PLAIN_MAX_BYTES: u64 = 1024 * 1024 * 1024;
/// The second recommended option of RFC 9106 section 4.
const MEMORY_KIB: u32 = 64 * 1024;
const PASSES: u32 = 3;
const LANES: u32 = 4;

type Key = Zeroizing<[u8; 32]>;

#[derive(Serialize, Deserialize)]
struct KeyFile {
    version: u32,
    salt: String,
    memory_kib: u32,
    passes: u32,
    lanes: u32,
    /// Something sealed with the key, to tell a wrong passphrase.
    check: String,
}

impl KeyFile {
    fn make(passphrase: &str) -> Result<(Self, Key), String> {
        let mut file = Self {
            version: 1,
            salt: STANDARD.encode(random::<16>()?),
            memory_kib: MEMORY_KIB,
            passes: PASSES,
            lanes: LANES,
            check: String::new(),
        };
        let key = file.derive(passphrase)?;
        file.check = seal(&key, KEY_FILE, file.salt.as_bytes())?;
        Ok((file, key))
    }

    fn derive(&self, passphrase: &str) -> Result<Key, String> {
        let invalid = || format!("{KEY_FILE} in the repository cannot be used");
        // Bounds keep a changed file from asking for unbounded memory or time.
        if self.version != 1
            || self.memory_kib > 1024 * 1024
            || !(1..=64).contains(&self.passes)
            || !(1..=16).contains(&self.lanes)
        {
            return Err(invalid());
        }
        let salt = STANDARD.decode(&self.salt).map_err(|_| invalid())?;
        let params = argon2::Params::new(self.memory_kib, self.passes, self.lanes, Some(32))
            .map_err(|_| invalid())?;
        let mut key = Zeroizing::new([0u8; 32]);
        argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params)
            .hash_password_into(passphrase.as_bytes(), &salt, key.as_mut())
            .map_err(|_| invalid())?;
        Ok(key)
    }

    fn fits(&self, key: &Key) -> bool {
        open(key, KEY_FILE, self.check.as_bytes()).is_ok_and(|salt| salt == self.salt.as_bytes())
    }
}

/// An id for a machine.
pub(crate) fn random_id() -> Result<String, String> {
    Ok(random::<6>()?
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn random<const N: usize>() -> Result<[u8; N], String> {
    let mut bytes = [0u8; N];
    getrandom::getrandom(&mut bytes).map_err(|error| format!("no random numbers: {error}"))?;
    Ok(bytes)
}

/// `plain` encrypted as the file `path`: moved to another path, it does not
/// open.
fn seal(key: &Key, path: &str, plain: &[u8]) -> Result<String, String> {
    use chacha20poly1305::aead::{Aead, KeyInit, Payload};
    let nonce = random::<24>()?;
    let sealed = chacha20poly1305::XChaCha20Poly1305::new(key.as_ref().into())
        .encrypt(
            chacha20poly1305::XNonce::from_slice(&nonce),
            Payload {
                msg: plain,
                aad: path.as_bytes(),
            },
        )
        .map_err(|_| "cannot encrypt the chat".to_string())?;
    Ok(STANDARD.encode([&nonce[..], &sealed].concat()))
}

fn open(key: &Key, path: &str, sealed: &[u8]) -> Result<Vec<u8>, String> {
    use chacha20poly1305::aead::{Aead, KeyInit, Payload};
    let broken = || format!("{path} cannot be decrypted");
    let bytes = STANDARD.decode(sealed.trim_ascii()).map_err(|_| broken())?;
    let (nonce, sealed) = bytes.split_at_checked(24).ok_or_else(broken)?;
    chacha20poly1305::XChaCha20Poly1305::new(key.as_ref().into())
        .decrypt(
            chacha20poly1305::XNonce::from_slice(nonce),
            Payload {
                msg: sealed,
                aad: path.as_bytes(),
            },
        )
        .map_err(|_| broken())
}

/// What was sent and restored here; kept in the database.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct State {
    /// Tells this machine's files from those of the others.
    machine: String,
    /// The hash of what each file held when it was sent.
    sent: BTreeMap<String, String>,
    restored: BTreeMap<String, Restored>,
}

#[derive(Serialize, Deserialize)]
struct Restored {
    thread: i64,
    /// The file it was read from.
    blob: String,
    /// How many messages the file held; a longer chat was continued here.
    messages: usize,
}

impl State {
    async fn load(store: &Store) -> Result<Self, ErrorInfo> {
        let mut state: Self = match store.github_chats().await? {
            Some(text) => serde_json::from_str(&text).map_err(|error| failed(error.to_string()))?,
            None => Self::default(),
        };
        if state.machine.is_empty() {
            state.machine = random_id().map_err(failed)?;
            state.save(store).await?;
        }
        Ok(state)
    }

    async fn save(&self, store: &Store) -> Result<(), ErrorInfo> {
        let text = serde_json::to_string(self).map_err(|error| failed(error.to_string()))?;
        store.set_github_chats(text).await
    }

    /// The file of `thread`. The time it began keeps a thread that got its
    /// number again, in an older copy of the database, from its file.
    fn path_of(&self, thread: &ThreadSummary) -> String {
        format!(
            "{FOLDER}{}-{}-{}{ENDING}",
            self.machine, thread.id.0, thread.created
        )
    }
}

/// One chat as its file holds it.
#[derive(Serialize, Deserialize)]
struct Chat {
    version: u32,
    project: Option<String>,
    title: String,
    created: i64,
    archived: bool,
    messages: Vec<Line>,
    /// The pictures of the messages in base64, by the path they name.
    images: BTreeMap<String, String>,
}

#[derive(Serialize, Deserialize)]
struct Line {
    created: i64,
    message: Message,
}

fn images(message: &mut Message) -> &mut [Image] {
    match &mut message.body {
        Body::User { images, .. } | Body::ToolResult { images, .. } => images,
        Body::Assistant { .. } => &mut [],
    }
}

impl Chat {
    fn pack(&self, key: &Key, path: &str) -> Result<String, String> {
        let mut packed = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        serde_json::to_writer(&mut packed, self).map_err(|error| error.to_string())?;
        packed.flush().map_err(|error| error.to_string())?;
        seal(
            key,
            path,
            &packed.finish().map_err(|error| error.to_string())?,
        )
    }

    fn unpack(key: &Key, path: &str, sealed: &[u8]) -> Result<Self, String> {
        let packed = open(key, path, sealed)?;
        let mut plain = Vec::new();
        flate2::read::GzDecoder::new(&packed[..])
            .take(PLAIN_MAX_BYTES)
            .read_to_end(&mut plain)
            .map_err(|error| format!("{path}: {error}"))?;
        let chat: Self =
            serde_json::from_slice(&plain).map_err(|error| format!("{path}: {error}"))?;
        if chat.version != 1 {
            return Err(format!("{path} was written by a newer InoCode"));
        }
        Ok(chat)
    }

    fn hash(&self) -> Result<String, String> {
        let plain = serde_json::to_vec(self).map_err(|error| error.to_string())?;
        Ok(Sha256::digest(plain)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect())
    }

    /// Writes the pictures into `folder` and names them there. Only the
    /// contents name the files: a path in the backup is never written to.
    async fn place_images(&mut self, folder: &Path) -> Result<(), String> {
        let mut placed = BTreeMap::new();
        for (path, data) in std::mem::take(&mut self.images) {
            let bytes = STANDARD.decode(data).map_err(|error| error.to_string())?;
            let ending = match Path::new(&path)
                .extension()
                .and_then(|ending| ending.to_str())
            {
                Some(ending @ ("png" | "jpg" | "jpeg" | "gif" | "webp")) => ending.to_string(),
                _ => "img".into(),
            };
            let name: String = Sha256::digest(&bytes)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            tokio::fs::create_dir_all(folder)
                .await
                .map_err(|error| error.to_string())?;
            let target = folder.join(format!("{name}.{ending}"));
            tokio::fs::write(&target, bytes)
                .await
                .map_err(|error| error.to_string())?;
            placed.insert(path, target.to_string_lossy().into_owned());
        }
        for line in &mut self.messages {
            for image in images(&mut line.message) {
                if let Some(target) = placed.get(&image.path) {
                    image.path = target.clone();
                }
            }
        }
        Ok(())
    }
}

fn failed(error: String) -> ErrorInfo {
    ErrorInfo::new("github_failed", error)
}

fn wrong_passphrase() -> ErrorInfo {
    ErrorInfo::new(
        "github_passphrase",
        "the passphrase is not the one the chats in the repository were encrypted with",
    )
}

async fn chat(store: &Store, thread: &ThreadSummary) -> Result<Chat, ErrorInfo> {
    let mut messages = Vec::new();
    let mut found = BTreeMap::new();
    for mut stored in store.since(thread.id, 0, i64::MAX as usize).await? {
        for image in images(&mut stored.message) {
            if found.contains_key(&image.path) {
                continue;
            }
            // A picture that is gone is gone in the chat too.
            if let Ok(bytes) = tokio::fs::read(&image.path).await {
                found.insert(image.path.clone(), STANDARD.encode(bytes));
            }
        }
        messages.push(Line {
            created: stored.created,
            message: stored.message,
        });
    }
    Ok(Chat {
        version: 1,
        project: thread.project.clone(),
        title: thread.title.clone(),
        created: thread.created,
        archived: thread.archived,
        messages,
        images: found,
    })
}

/// Sends `changes` on top of what the repository holds now. No two machines
/// write the same file, so a commit that came between is no conflict.
async fn send(
    repository: &Repository,
    changes: &mut BTreeMap<String, Option<String>>,
) -> Result<(), ErrorInfo> {
    for _ in 0..3 {
        let tree = repository.tree().await?;
        match repository.write(&tree, changes, "Chats").await {
            Err(Error::Moved) => {}
            answer => {
                answer?;
                changes.clear();
                return Ok(());
            }
        }
    }
    Err(Error::Moved.into())
}

impl Core {
    async fn key_file(
        &self,
        repository: &Repository,
        tree: &Tree,
    ) -> Result<Option<KeyFile>, ErrorInfo> {
        let Some(blob) = tree.files.get(KEY_FILE) else {
            return Ok(None);
        };
        serde_json::from_slice(&repository.read(blob).await?)
            .map(Some)
            .map_err(|error| failed(format!("{KEY_FILE}: {error}")))
    }

    /// The key kept here, when it is the one of the repository.
    async fn chats_key(&self, repository: &Repository, tree: &Tree) -> Result<Key, ErrorInfo> {
        let kept = oauth::Store::load(self.credentials_path()?)
            .map_err(|error| ErrorInfo::new("provider_config", error))?
            .credential(KEY_STORE)
            .and_then(|credential| STANDARD.decode(credential.api_key.as_ref()?).ok())
            .and_then(|bytes| <[u8; 32]>::try_from(bytes).ok())
            .map(Zeroizing::new);
        match (kept, self.key_file(repository, tree).await?) {
            (Some(key), Some(file)) if file.fits(&key) => Ok(key),
            (Some(_), Some(_)) => Err(wrong_passphrase()),
            _ => Err(ErrorInfo::new(
                "github_passphrase",
                "set the passphrase of the chats first",
            )),
        }
    }

    /// `github/passphrase {passphrase}`: keeps the key it gives on this
    /// machine. The first one given is the passphrase of all machines.
    pub async fn github_passphrase(&self, passphrase: &str) -> Result<Value, ErrorInfo> {
        let _busy = self.github.busy.lock().await;
        let credentials = self.credentials_path()?;
        let repository = self.github_repository().await?;
        let tree = repository.tree().await?;
        let held = self.key_file(&repository, &tree).await?;
        let first = held.is_none();
        if first && passphrase.chars().count() < PASSPHRASE_MIN {
            return Err(ErrorInfo::new(
                "github_passphrase",
                format!("the passphrase needs at least {PASSPHRASE_MIN} characters"),
            ));
        }
        let passphrase = Zeroizing::new(passphrase.to_string());
        let (file, key) = tokio::task::spawn_blocking(move || match held {
            Some(file) => file.derive(&passphrase).map(|key| (file, key)),
            None => KeyFile::make(&passphrase),
        })
        .await
        .map_err(|error| failed(error.to_string()))?
        .map_err(failed)?;
        if !file.fits(&key) {
            return Err(wrong_passphrase());
        }
        if first {
            let text = serde_json::to_string(&file).map_err(|error| failed(error.to_string()))?;
            let changes = BTreeMap::from([(KEY_FILE.to_string(), Some(text))]);
            // Written only on the state just read, so never over the key
            // another machine made meanwhile.
            repository
                .write(&tree, &changes, "Key of the chats")
                .await?;
        }
        oauth::Store::load(credentials)
            .and_then(|mut store| {
                store.update(KEY_STORE, |credential| {
                    credential.api_key = Some(STANDARD.encode(key.as_ref()));
                })
            })
            .map_err(|error| ErrorInfo::new("provider_config", error))?;
        Ok(json!({ "first": first }))
    }

    /// `github/backup`: sends the chats that changed since they were sent.
    pub async fn github_backup(&self) -> Result<Value, ErrorInfo> {
        let _busy = self.github.busy.lock().await;
        let store = self.store()?;
        let mut state = State::load(store).await?;
        let repository = self.github_repository().await?;
        let tree = repository.tree().await?;
        let key = self.chats_key(&repository, &tree).await?;
        let copies: BTreeMap<i64, usize> = state
            .restored
            .values()
            .map(|one| (one.thread, one.messages))
            .collect();
        let (mut sent, mut unchanged, mut too_large) = (0, 0, Vec::new());
        let (mut changes, mut hashes, mut bytes) = (BTreeMap::new(), Vec::new(), 0);
        for thread in store.sessions(None, None, i64::MAX as usize).await? {
            let as_restored = copies
                .get(&thread.id.0)
                .is_some_and(|count| thread.messages as usize <= *count);
            if thread.messages == 0 || as_restored {
                continue;
            }
            let path = state.path_of(&thread);
            let chat = chat(store, &thread).await?;
            let hash = chat.hash().map_err(failed)?;
            if tree.files.contains_key(&path) && state.sent.get(&path) == Some(&hash) {
                unchanged += 1;
                continue;
            }
            let sealed = chat.pack(&key, &path).map_err(failed)?;
            if sealed.len() > FILE_MAX_BYTES {
                too_large.push(json!({ "thread_id": thread.id.0, "title": thread.title }));
                continue;
            }
            bytes += sealed.len();
            changes.insert(path.clone(), Some(sealed));
            hashes.push((path, hash));
            if bytes >= COMMIT_BYTES {
                send(&repository, &mut changes).await?;
                sent += hashes.len();
                state.sent.extend(hashes.drain(..));
                state.save(store).await?;
                bytes = 0;
            }
        }
        if !changes.is_empty() {
            send(&repository, &mut changes).await?;
            sent += hashes.len();
            state.sent.extend(hashes);
            state.save(store).await?;
        }
        Ok(json!({ "sent": sent, "unchanged": unchanged, "too_large": too_large }))
    }

    /// `github/restore`: the chats of the other machines, and those sent
    /// from here that this database never had, as threads here; and what was
    /// added to those restored before.
    pub async fn github_restore(&self) -> Result<Value, ErrorInfo> {
        let _busy = self.github.busy.lock().await;
        let store = self.store()?;
        let mut state = State::load(store).await?;
        let repository = self.github_repository().await?;
        let tree = repository.tree().await?;
        let key = self.chats_key(&repository, &tree).await?;
        let imported: BTreeMap<String, SessionId> = store
            .imported_threads()
            .await?
            .into_iter()
            .filter(|(_, (source, _))| source == SOURCE)
            .map(|(thread, (_, origin))| (origin, thread))
            .collect();
        let (mut restored, mut extended, mut errors) = (0, 0, Vec::new());
        for (path, blob) in &tree.files {
            if !path.starts_with(FOLDER) || !path.ends_with(ENDING) || state.sent.contains_key(path)
            {
                continue;
            }
            let known = match state.restored.get(path) {
                Some(known) if known.blob == *blob => continue,
                Some(known) => Some((SessionId(known.thread), known.messages)),
                // Restored before, but the end of it was not recorded.
                None => match imported.get(path) {
                    Some(thread) => {
                        let had = store.since(*thread, 0, i64::MAX as usize).await?.len();
                        Some((*thread, had))
                    }
                    None => None,
                },
            };
            // A chat the person deleted here stays deleted.
            if let Some((thread, _)) = known {
                if !store.session_exists(thread).await? {
                    continue;
                }
            }
            let sealed = repository.read(blob).await?;
            match take(store, &key, (path, blob), &sealed, known).await {
                Ok((thread, messages)) => {
                    match known {
                        Some((before, _)) if before == thread => extended += 1,
                        _ => restored += 1,
                    }
                    state.restored.insert(
                        path.clone(),
                        Restored {
                            thread: thread.0,
                            blob: blob.clone(),
                            messages,
                        },
                    );
                    state.save(store).await?;
                }
                Err(error) => errors.push(json!({ "file": path, "error": error })),
            }
        }
        Ok(json!({ "restored": restored, "extended": extended, "errors": errors }))
    }
}

/// Puts the chat of the file `path`, whose contents are `blob`, into the
/// store: the messages the thread restored before lacks, or a new thread,
/// also when that thread went another way than the file.
async fn take(
    store: &Store,
    key: &Key,
    (path, blob): (&str, &str),
    sealed: &[u8],
    known: Option<(SessionId, usize)>,
) -> Result<(SessionId, usize), String> {
    let mut chat = Chat::unpack(key, path, sealed)?;
    chat.place_images(&store.files_folder().join("images"))
        .await?;
    let count = chat.messages.len();
    let mut lines: Vec<(i64, Message)> = chat
        .messages
        .into_iter()
        .map(|line| (line.created, line.message))
        .collect();
    let told = |error: ErrorInfo| error.message;
    if let Some((thread, had)) = known {
        let here = store
            .since(thread, 0, i64::MAX as usize)
            .await
            .map_err(told)?;
        let continued = here.len() == had
            && had <= count
            && here
                .iter()
                .zip(&lines)
                .all(|(here, (_, there))| here.message.id == there.id);
        if continued {
            store
                .extend_thread(thread, lines.split_off(had))
                .await
                .map_err(told)?;
            return Ok((thread, count));
        }
    }
    // The folder of another machine is a project here only when it is here.
    let project = match &chat.project {
        Some(project) if Path::new(project).is_dir() => {
            Some(store.project(project).await.map_err(told)?)
        }
        _ => None,
    };
    let origin = match known {
        None => path.to_string(),
        Some(_) => format!("{path}@{blob}"),
    };
    let thread = store
        .import_thread(SOURCE, &origin, project, &chat.title, Vec::new())
        .await
        .map_err(told)?;
    store.extend_thread(thread, lines).await.map_err(told)?;
    store
        .set_extraction(thread, Extraction::Declined)
        .await
        .map_err(told)?;
    if chat.archived {
        store.set_archived(thread, true).await.map_err(told)?;
    }
    Ok((thread, count))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_opens_only_with_its_key_and_at_its_path() {
        let (file, key) = KeyFile::make("a long passphrase").expect("key");
        assert!(file.fits(&key));
        let other = file.derive("another passphrase").expect("key");
        assert!(!file.fits(&other));
        let sealed = seal(&key, "chats/a.enc", b"secret words").expect("sealed");
        assert!(!sealed.contains("secret"));
        assert_eq!(
            open(&key, "chats/a.enc", sealed.as_bytes()).expect("opened"),
            b"secret words"
        );
        assert!(open(&key, "chats/b.enc", sealed.as_bytes()).is_err());
        assert!(open(&other, "chats/a.enc", sealed.as_bytes()).is_err());
        assert!(open(&key, "chats/a.enc", b"AAAA").is_err());
    }
}
