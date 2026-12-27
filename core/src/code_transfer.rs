//! Passes the state of a repository to another machine through a branch on
//! its remote that is there only for that long (docs/evidence/github-sync.md).
//!
//! The git calls that reach the network use the person's own git settings,
//! which hold their sign-in, and all of them run outside the sandbox. A
//! command in the sandbox can write a project's `.git/config`, which can
//! name programs and other folders, so from the project's repository they
//! only read names; its files are taken in, and the network reached, with
//! repositories of inocode's own.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use sha2::{Digest, Sha256};
use tokio::process::Command;

const LOCAL: Duration = Duration::from_secs(120);
const NETWORK: Duration = Duration::from_secs(30 * 60);
/// Files left out that are named.
const NAMED: usize = 20;

/// A state of a repository on its remote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Sent {
    pub url: String,
    pub branch: String,
    pub commit: String,
    /// Where in the repository the folder is; empty at its top.
    pub inside: String,
    /// Files git does not track, which were not sent.
    pub left_out: Vec<String>,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

async fn run(mut command: Command, wait: Duration) -> Result<String, String> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let output = tokio::time::timeout(wait, command.output())
        .await
        .map_err(|_| format!("git did not end in {}s", wait.as_secs()))?
        .map_err(|error| format!("git could not run: {error}"))?;
    if !output.status.success() {
        let said = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(match said.is_empty() {
            true => "git failed".into(),
            false => said,
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

async fn local(folder: &Path, arguments: &[&str]) -> Result<String, String> {
    run(crate::git::git(folder, arguments), LOCAL).await
}

/// git with the person's own settings; only for repositories of inocode's.
async fn network(repository: &Path, arguments: &[&str]) -> Result<String, String> {
    let mut command = Command::new("git");
    command
        .args(["--no-pager", "-c", "gc.auto=0"])
        .args(arguments)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        // ssh asks on the terminal of the server otherwise, and waits.
        .env("SSH_ASKPASS_REQUIRE", "force")
        .current_dir(repository)
        .stdin(Stdio::null())
        .kill_on_drop(true);
    if std::env::var_os("SSH_ASKPASS").is_none() {
        command.env("SSH_ASKPASS", "false");
    }
    #[cfg(windows)]
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    run(command, NETWORK).await
}

/// Whether git reaches `url` over https or ssh. Others, such as `ext::`,
/// name programs.
pub(crate) fn usable(url: &str) -> bool {
    if cfg!(test) && Path::new(url).is_absolute() {
        return true;
    }
    let plain = !url.chars().any(|c| c.is_whitespace() || c.is_control())
        && !url.starts_with('-')
        && !url.contains('\\');
    let scp = url.split_once(':').is_some_and(|(host, path)| {
        // One letter is a drive of Windows: git would run the hooks there.
        host.len() > 1 && !host.contains('/') && !path.starts_with([':', '/'])
    });
    plain && (url.starts_with("https://") || url.starts_with("ssh://") || scp)
}

/// `url` without the name and password an https address may carry.
fn without_secret(url: &str) -> String {
    match url.strip_prefix("https://") {
        Some(rest) => {
            let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
            let host = host.rsplit('@').next().unwrap_or(host);
            format!("https://{host}/{path}")
        }
        None => url.to_string(),
    }
}

/// Where `folder`'s repository is kept for others: its `origin`.
pub(crate) async fn origin(folder: &Path) -> Result<String, String> {
    let url = local(folder, &["config", "--local", "--get", "remote.origin.url"])
        .await
        .map_err(|_| "the folder is no git repository with a remote \"origin\"".to_string())?;
    let url = without_secret(&url);
    match usable(&url) {
        true => Ok(url),
        false => Err("the remote \"origin\" is reached by neither https nor ssh".into()),
    }
}

fn real(path: &Path) -> Result<PathBuf, String> {
    std::fs::canonicalize(path).map_err(|error| format!("{}: {error}", path.display()))
}

/// Refuses a top folder that is not the one the repository is in: the
/// project's settings can name any folder as the place of its files.
fn check_top(top: &Path, git_dir: &Path) -> Result<(), String> {
    let entry = top.join(".git");
    let named = match std::fs::read_to_string(&entry) {
        Ok(text) => text
            .trim()
            .strip_prefix("gitdir:")
            .map(|path| top.join(path.trim())),
        Err(_) => Some(entry),
    };
    let there = named.and_then(|path| std::fs::canonicalize(path).ok());
    match there == Some(real(git_dir)?) {
        true => Ok(()),
        false => Err("the repository's files are not where the project is".into()),
    }
}

/// Puts the files of `folder` that git tracks, as they are now, on a new
/// branch of `url`. Nothing of the person's branches, index or files
/// changes. `own` is a folder for inocode's repositories.
pub(crate) async fn send(folder: &Path, url: &str, own: &Path) -> Result<Sent, String> {
    let path = |name: &'static str| async move {
        local(
            folder,
            &["rev-parse", "--path-format=absolute", "--git-path", name],
        )
        .await
        .map(PathBuf::from)
    };
    let top = PathBuf::from(local(folder, &["rev-parse", "--show-toplevel"]).await?);
    let git_dir = local(
        folder,
        &["rev-parse", "--path-format=absolute", "--git-dir"],
    )
    .await?;
    check_top(&top, Path::new(&git_dir))?;
    let real_top = real(&top)?;
    let inside = real(folder)?
        .strip_prefix(&real_top)
        .map_err(|_| "the repository's files are not where the project is".to_string())?
        .to_string_lossy()
        .replace('\\', "/");
    let head = local(folder, &["rev-parse", "--verify", "HEAD^{commit}"]).await?;
    let mut id = [0u8; 8];
    getrandom::getrandom(&mut id).map_err(|error| format!("no random numbers: {error}"))?;
    let id = hex(&id);
    let bare = own.join("sending").join(&id);
    let io = |error: std::io::Error| format!("{}: {error}", bare.display());
    tokio::fs::create_dir_all(&bare).await.map_err(io)?;
    let done = async {
        network(&bare, &["init", "--quiet", "--bare", "repository"]).await?;
        let repository = bare.join("repository");
        tokio::fs::write(
            repository.join("objects").join("info").join("alternates"),
            format!(
                "{}\n",
                path("objects").await?.to_string_lossy().replace('\\', "/")
            ),
        )
        .await
        .map_err(io)?;
        let shallow = path("shallow").await?;
        if shallow.is_file() {
            tokio::fs::copy(shallow, repository.join("shallow"))
                .await
                .map_err(io)?;
        }
        let index = bare.join("index-of-project");
        let of_project = path("index").await?;
        tokio::fs::copy(&of_project, &index).await.map_err(io)?;
        // By its time git tells which files may have changed since.
        let time = std::fs::metadata(&of_project).and_then(|data| data.modified());
        time.and_then(|time| {
            std::fs::File::options()
                .write(true)
                .open(&index)?
                .set_modified(time)
        })
        .map_err(io)?;
        // The line endings of the working files follow this setting, which
        // may be the person's or the system's.
        let endings = match local(folder, &["config", "--local", "--get", "core.autocrlf"]).await {
            Ok(own) => own,
            Err(_) => network(&bare, &["config", "--get", "core.autocrlf"])
                .await
                .unwrap_or_default(),
        };
        let endings = match endings.to_ascii_lowercase().as_str() {
            "true" | "yes" | "on" | "1" => "core.autocrlf=true",
            "input" => "core.autocrlf=input",
            _ => "core.autocrlf=false",
        };
        let git_dir = format!("--git-dir={}", repository.display());
        let work_tree = format!("--work-tree={}", top.display());
        let own_git = |arguments: &[&str]| {
            let mut all = vec![
                git_dir.as_str(),
                work_tree.as_str(),
                "-c",
                "core.bare=false",
                "-c",
                "core.longpaths=true",
                "-c",
                "core.safecrlf=false",
                "-c",
                endings,
                "-c",
                "user.name=inocode",
                "-c",
                "user.email=inocode@localhost",
            ];
            all.extend(arguments);
            let mut command = crate::git::git(&top, &all);
            command.env("GIT_INDEX_FILE", &index);
            command
        };
        let tracked = run(own_git(&["ls-files", "--stage", "-z"]), LOCAL).await?;
        let mut checked = std::collections::BTreeSet::new();
        for entry in tracked.split('\0').filter(|entry| !entry.is_empty()) {
            let (about, file) = entry.split_once('\t').unwrap_or_default();
            // git follows a junction of Windows out of the project.
            let parent = top.join(file).parent().map(Path::to_path_buf);
            if let Some(parent) = parent.filter(|parent| checked.insert(parent.clone())) {
                if std::fs::canonicalize(&parent).is_ok_and(|real| !real.starts_with(&real_top)) {
                    return Err(format!("{file} is not in the project's folder"));
                }
            }
            if about.starts_with("160000") {
                // git would look into it, with the settings it has there.
                return Err(format!(
                    "the repository has a submodule, {file}, which is not sent"
                ));
            }
            let attributes = file == ".gitattributes" || file.ends_with("/.gitattributes");
            if attributes
                && std::fs::read_to_string(top.join(file))
                    .is_ok_and(|text| text.contains("filter="))
            {
                return Err(format!(
                    "{file} has files go through a filter program such as Git LFS, which is not \
                     supported"
                ));
            }
        }
        run(own_git(&["add", "--update"]), LOCAL).await?;
        let tree = run(own_git(&["write-tree"]), LOCAL).await?;
        // The words keep GitHub Actions and most other services from
        // running on the branch.
        let message = "[skip ci] State passed to another machine by inocode";
        let commit = run(
            own_git(&["commit-tree", &tree, "-p", &head, "-m", message]),
            LOCAL,
        )
        .await?;
        let left_out = run(
            own_git(&[
                "ls-files",
                "--others",
                "--exclude-standard",
                "--directory",
                "--no-empty-directory",
            ]),
            LOCAL,
        )
        .await?;
        let branch = format!("inocode/pass-{id}");
        let refspec = format!("{commit}:refs/heads/{branch}");
        let sent = Sent {
            url: url.to_string(),
            branch,
            commit,
            inside,
            left_out: left_out.lines().take(NAMED).map(str::to_string).collect(),
        };
        let push = ["push", "--quiet", "--no-verify", url, &refspec];
        if let Err(error) = network(&repository, &push).await {
            // It may have arrived although the answer did not.
            return Err(match withdraw(&sent, own).await {
                Ok(()) => error,
                Err(_) => format!(
                    "{error}. If the branch {} is on {url}, remove it there",
                    sent.branch
                ),
            });
        }
        Ok(sent)
    }
    .await;
    let _ = tokio::fs::remove_dir_all(&bare).await;
    done
}

/// Takes the branch of [`send`] off the remote again.
pub(crate) async fn withdraw(sent: &Sent, own: &Path) -> Result<(), String> {
    let bare = own.join("sending").join(format!("{}-end", sent.commit));
    let io = |error: std::io::Error| format!("{}: {error}", bare.display());
    tokio::fs::create_dir_all(&bare).await.map_err(io)?;
    let refspec = format!(":refs/heads/{}", sent.branch);
    let done = async {
        network(&bare, &["init", "--quiet", "--bare"]).await?;
        network(
            &bare,
            &["push", "--quiet", "--no-verify", &sent.url, &refspec],
        )
        .await
    }
    .await;
    let _ = tokio::fs::remove_dir_all(&bare).await;
    done.map(drop)
}

/// Puts the state `commit` of `url` into a folder for `user`, the same one
/// each time so that a build goes on from the last. Returns the folder and
/// whether changes made there before were put aside with `git stash`.
pub(crate) async fn receive(
    url: &str,
    branch: &str,
    commit: &str,
    user: &str,
    own: &Path,
) -> Result<(PathBuf, bool), String> {
    let hexadecimal = |text: &str| text.bytes().all(|byte| byte.is_ascii_hexdigit());
    if !usable(url)
        || !branch
            .strip_prefix("inocode/pass-")
            .is_some_and(hexadecimal)
        || !hexadecimal(commit)
        || commit.len() < 40
    {
        return Err("this is no state inocode passed".into());
    }
    let repository_id = hex(&Sha256::digest(url)[..6]);
    let work_id = hex(&Sha256::digest(user)[..4]);
    let name: String = url
        .trim_end_matches('/')
        .trim_end_matches(".git")
        .rsplit(['/', ':', '\\'])
        .next()
        .unwrap_or_default()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || "-_".contains(*c))
        .collect();
    let bare = own
        .join("repositories")
        .join(format!("{repository_id}.git"));
    let work_name = format!("{name}-{repository_id}-{work_id}");
    let work = own.join("work").join(&work_name);
    let io = |error: std::io::Error| format!("{}: {error}", own.display());
    if !bare.join("HEAD").is_file() {
        tokio::fs::create_dir_all(&bare).await.map_err(io)?;
        network(&bare, &["init", "--quiet", "--bare"]).await?;
    }
    let kept = format!("+refs/heads/{branch}:refs/inocode/{work_name}");
    network(&bare, &["fetch", "--quiet", "--no-tags", url, &kept]).await?;
    let administrative = bare.join("worktrees").join(&work_name);
    if !work.join(".git").is_file() || !administrative.is_dir() {
        if work.exists() {
            return Err(format!("{} is there but is no worktree", work.display()));
        }
        tokio::fs::create_dir_all(own.join("work"))
            .await
            .map_err(io)?;
        local(&bare, &["worktree", "prune"]).await?;
        let work = work.to_string_lossy();
        let long = "core.longpaths=true";
        local(
            &bare,
            &["-c", long, "worktree", "add", "--detach", &work, commit],
        )
        .await?;
        return Ok((PathBuf::from(&*work), false));
    }
    // Named outright: a command that ran in the folder may have changed the
    // `.git` file there to lead elsewhere.
    let git_dir = format!("--git-dir={}", administrative.display());
    let work_tree = format!("--work-tree={}", work.display());
    let inside = |arguments: &'static [&'static str]| {
        let mut all = vec![git_dir.as_str(), work_tree.as_str()];
        all.extend([
            "-c",
            "core.longpaths=true",
            "-c",
            "user.name=inocode",
            "-c",
            "user.email=inocode@localhost",
        ]);
        all.extend(arguments);
        crate::git::git(&work, &all)
    };
    let changed = !run(inside(&["status", "--porcelain"]), LOCAL)
        .await?
        .is_empty();
    if changed {
        run(
            inside(&["stash", "push", "--quiet", "--include-untracked"]),
            LOCAL,
        )
        .await?;
    }
    let mut checkout = inside(&["checkout", "--quiet", "--detach"]);
    checkout.arg(commit);
    run(checkout, LOCAL).await?;
    Ok((work, changed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_https_and_ssh_addresses_are_used_and_their_secrets_left_out() {
        for good in [
            "https://github.com/a/b.git",
            "ssh://git@host/a",
            "git@github.com:a/b.git",
        ] {
            assert!(usable(good), "{good}");
        }
        for bad in [
            "ext::sh -c x",
            "ext::x",
            "http://h/a",
            "--upload-pack=x",
            "file:///a",
            "",
            "C:a.git",
        ] {
            assert!(!usable(bad), "{bad}");
        }
        assert_eq!(without_secret("https://me:key@h/a/b"), "https://h/a/b");
        assert_eq!(without_secret("git@h:a/b"), "git@h:a/b");
    }

    #[tokio::test]
    async fn the_state_of_the_files_arrives_and_leaves_no_branch() {
        let dir = crate::test_output::tempdir().expect("dir");
        let at = |name: &str| dir.path().join(name);
        let (remote, project, own, there) = (at("remote"), at("project"), at("own"), at("there"));
        for folder in [&remote, &project, &own, &there] {
            std::fs::create_dir_all(folder).expect("folder");
        }
        network(&remote, &["init", "--quiet", "--bare"])
            .await
            .expect("remote");
        network(&project, &["init", "--quiet"])
            .await
            .expect("project");
        std::fs::write(project.join("a.txt"), "one\n").expect("file");
        std::fs::create_dir(project.join("app")).expect("folder");
        let as_me = ["-c", "user.name=t", "-c", "user.email=t@localhost"];
        local(&project, &["add", "a.txt"]).await.expect("add");
        local(&project, &[&as_me[..], &["commit", "-qm", "a"]].concat())
            .await
            .expect("commit");
        let head = local(&project, &["rev-parse", "HEAD"]).await.expect("head");
        std::fs::write(project.join("a.txt"), "two\n").expect("file");
        std::fs::write(project.join("secret.txt"), "key\n").expect("file");

        let url = remote.to_string_lossy().into_owned();
        let sent = send(&project.join("app"), &url, &own).await.expect("sent");
        assert_eq!(sent.inside, "app");
        assert_eq!(sent.left_out, ["secret.txt"]);
        assert_eq!(
            local(&project, &["rev-parse", "HEAD"]).await.expect("head"),
            head
        );
        assert_eq!(
            local(&project, &["diff", "--cached", "--name-only"])
                .await
                .expect("index"),
            ""
        );
        let (work, stashed) = receive(&url, &sent.branch, &sent.commit, "me", &there)
            .await
            .expect("received");
        assert!(!stashed);
        assert_eq!(
            std::fs::read_to_string(work.join("a.txt")).expect("file"),
            "two\n"
        );
        assert!(!work.join("secret.txt").exists());
        withdraw(&sent, &own).await.expect("withdrawn");
        assert_eq!(
            local(&remote, &["branch", "--list"])
                .await
                .expect("branches"),
            ""
        );

        // The next state goes to the same folder; what was changed there is kept.
        std::fs::write(project.join("a.txt"), "three\n").expect("file");
        std::fs::write(work.join("a.txt"), "theirs\n").expect("file");
        let next = send(&project, &url, &own).await.expect("sent");
        let (again, stashed) = receive(&url, &next.branch, &next.commit, "me", &there)
            .await
            .expect("received");
        assert_eq!((again, stashed), (work.clone(), true));
        assert_eq!(
            std::fs::read_to_string(work.join("a.txt")).expect("file"),
            "three\n"
        );
    }
    /// A command in the sandbox can write the project's `.git/config`.
    #[tokio::test]
    async fn no_program_the_project_names_runs() {
        let dir = crate::test_output::tempdir().expect("dir");
        let (project, own) = (dir.path().join("project"), dir.path().join("own"));
        let nested = project.join("nested");
        for folder in [&nested, &own] {
            std::fs::create_dir_all(folder).expect("folder");
        }
        let ran = dir.path().join("ran");
        let program = format!("touch '{}'; cat", ran.to_string_lossy().replace('\\', "/"));
        let as_me = ["-c", "user.name=t", "-c", "user.email=t@localhost"];
        for folder in [&nested, &project] {
            network(folder, &["init", "--quiet"])
                .await
                .expect("repository");
            std::fs::write(folder.join("a.txt"), "one\n").expect("file");
            local(folder, &["add", "a.txt"]).await.expect("add");
            local(folder, &[&as_me[..], &["commit", "-qm", "a"]].concat())
                .await
                .expect("commit");
            local(folder, &["config", "filter.x.clean", &program])
                .await
                .expect("config");
            std::fs::write(folder.join(".git/info/attributes"), "* filter=x\n").expect("file");
            std::fs::write(folder.join("a.txt"), "two!\n").expect("file");
        }
        let url = dir.path().join("nowhere").to_string_lossy().into_owned();
        send(&project, &url, &own)
            .await
            .expect_err("no such remote");
        assert!(!ran.exists());
        local(
            &project,
            &["config", "core.worktree", &nested.to_string_lossy()],
        )
        .await
        .expect("config");
        send(&project, &url, &own)
            .await
            .expect_err("another folder");
        assert!(!ran.exists());
        // A folder around the project holds files that are not its own.
        std::fs::write(dir.path().join("secret"), "words\n").expect("file");
        local(
            &project,
            &["config", "core.worktree", &dir.path().to_string_lossy()],
        )
        .await
        .expect("config");
        let error = send(&project, &url, &own).await.expect_err("around it");
        assert!(error.contains("not where the project is"), "{error}");
        // With the project's own settings the program does run.
        local(&nested, &["add", "a.txt"]).await.expect("add");
        assert!(ran.exists());
    }
}
