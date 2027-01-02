#![cfg(windows)]

use std::path::Path;
use std::process::Command;

#[test]
fn a_confined_command_writes_only_in_the_project_and_temp_folders() {
    let base = crate::support::output().join(format!("inocode-sandbox-{}", std::process::id()));
    let workspace = base.join("work");
    let temp = base.join("temp");
    let outside = base.join("outside");
    for folder in [&workspace, &temp, &outside] {
        std::fs::create_dir_all(folder).expect("folder");
    }
    let script = format!(
        "Set-Content -Path '{}' -Value ok -ErrorAction Stop; \
         Set-Content -Path (Join-Path $env:TEMP 'temp.txt') -Value ok -ErrorAction Stop; \
         try {{ Set-Content -Path '{}' -Value bad -ErrorAction Stop; exit 3 }} catch {{ exit 7 }}",
        workspace.join("work.txt").display(),
        outside.join("outside.txt").display(),
    );

    let status = Command::new(env!("CARGO_BIN_EXE_inocode-server"))
        .args(["sandbox-run", "--workspace"])
        .arg(&workspace)
        .arg("--temp")
        .arg(&temp)
        .args([
            "--",
            "powershell.exe",
            "-NoLogo",
            "-NoProfile",
            "-Command",
            &script,
        ])
        .current_dir(&workspace)
        .status()
        .expect("runner");

    assert_eq!(status.code(), Some(7));
    assert!(workspace.join("work.txt").is_file());
    assert!(temp.join("temp.txt").is_file());
    assert!(!outside.join("outside.txt").exists());
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn a_confined_command_cannot_read_the_hidden_folder_but_its_roots_inside_it() {
    let base = crate::support::output().join(format!("inocode-hidden-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let workspace = base.join("work");
    let home = base.join("home");
    let temp = home.join("files").join("logs").join("thread-1").join("tmp");
    for folder in [&workspace, &temp] {
        std::fs::create_dir_all(folder).expect("folder");
    }
    let secret = home.join("server-token");
    std::fs::write(&secret, "secret").expect("secret");
    inocode_core::sandbox::hide(&home).expect("hide");
    assert_eq!(std::fs::read_to_string(&secret).unwrap(), "secret");

    let script = format!(
        "Set-Content -Path (Join-Path $env:TEMP 'temp.txt') -Value ok -ErrorAction Stop; \
         if ((Get-Content -Path (Join-Path $env:TEMP 'temp.txt') -ErrorAction Stop) -ne 'ok') {{ exit 4 }}; \
         try {{ Get-Content -Path '{}' -ErrorAction Stop | Out-Null; exit 3 }} catch {{ exit 7 }}",
        secret.display(),
    );
    let status = Command::new(env!("CARGO_BIN_EXE_inocode-server"))
        .args(["sandbox-run", "--workspace"])
        .arg(&workspace)
        .arg("--temp")
        .arg(&temp)
        .args([
            "--",
            "powershell.exe",
            "-NoLogo",
            "-NoProfile",
            "-Command",
            &script,
        ])
        .current_dir(&workspace)
        .status()
        .expect("runner");

    assert_eq!(status.code(), Some(7), "the token was readable");
    assert!(temp.join("temp.txt").is_file());
    let _ = std::fs::remove_dir_all(&base);
}

/// The `S-1-16-…` integrity SID that `whoami /groups` reports for `exe`.
fn integrity_of(exe: &Path) -> String {
    let output = Command::new(exe).arg("/groups").output().expect("whoami");
    String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .find(|word| word.starts_with("S-1-16-"))
        .expect("an integrity SID")
        .to_string()
}

fn system_whoami() -> std::path::PathBuf {
    Path::new(&std::env::var("SystemRoot").expect("SystemRoot")).join("System32\\whoami.exe")
}

fn run_confined(workspace: &Path, temp: &Path, script: &str) -> Option<i32> {
    confined(workspace, temp, script)
        .status()
        .expect("runner")
        .code()
}

fn confined(workspace: &Path, temp: &Path, script: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_inocode-server"));
    command
        .args(["sandbox-run", "--workspace"])
        .arg(workspace)
        .arg("--temp")
        .arg(temp)
        .args([
            "--",
            "powershell.exe",
            "-NoLogo",
            "-NoProfile",
            "-Command",
            script,
        ])
        .current_dir(workspace);
    command
}

#[test]
fn a_program_put_in_a_confined_project_starts_at_the_users_integrity_level() {
    let base = crate::support::output().join(format!("inocode-built-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let workspace = base.join("work");
    let temp = base.join("temp");
    let output = workspace.join("target").join("debug");
    for folder in [&output, &temp] {
        std::fs::create_dir_all(folder).expect("folder");
    }

    assert_eq!(run_confined(&workspace, &temp, "exit 0"), Some(0));
    // What the user builds in the project after commands were confined there.
    let built = output.join("tool.exe");
    std::fs::copy(system_whoami(), &built).expect("copy");

    assert_eq!(integrity_of(&built), integrity_of(&system_whoami()));
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn a_program_a_confined_command_builds_starts_at_the_users_integrity_level() {
    let base =
        crate::support::output().join(format!("inocode-confined-built-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let workspace = base.join("work");
    let temp = base.join("temp");
    for folder in [&workspace, &temp] {
        std::fs::create_dir_all(folder).expect("folder");
    }
    let built = workspace.join("target").join("debug").join("tool.exe");
    // A new folder and a program in it, made the way a build makes them.
    let script = format!(
        "New-Item -ItemType Directory -Force -Path '{}' | Out-Null; \
         Copy-Item -Path '{}' -Destination '{}' -ErrorAction Stop",
        built.parent().expect("folder").display(),
        system_whoami().display(),
        built.display(),
    );

    assert_eq!(run_confined(&workspace, &temp, &script), Some(0));

    assert_eq!(integrity_of(&built), integrity_of(&system_whoami()));
    let _ = std::fs::remove_dir_all(&base);
}

/// Whether a confined command can open the null device, which git and cargo
/// need. Windows Server 2025, which CI runs on, does not let app containers
/// open it.
fn null_device_opens(workspace: &Path, temp: &Path) -> bool {
    let opens = run_confined(
        workspace,
        temp,
        "cmd.exe /c 'echo x > NUL'; exit $LASTEXITCODE",
    ) == Some(0);
    assert!(
        opens || std::env::var_os("CI").is_some(),
        "a confined command cannot open the null device"
    );
    if !opens {
        eprintln!("the null device cannot be opened: programs that need it are not run");
    }
    opens
}

/// Runs `program` in `folder` as the user, outside the sandbox.
fn run_as_user(folder: &Path, program: &str, args: &[&str], env: &[(&str, &Path)]) {
    let output = Command::new(program)
        .args(args)
        .envs(env.iter().copied())
        .current_dir(folder)
        .output()
        .expect(program);
    assert!(output.status.success(), "{program} {args:?}: {output:?}");
}

/// A repository in `folder` with everything in it committed.
fn commit_all(folder: &Path) {
    run_as_user(folder, "git", &["init", "--quiet"], &[]);
    run_as_user(folder, "git", &["add", "."], &[]);
    run_as_user(
        folder,
        "git",
        &[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--quiet",
            "-m",
            "first",
        ],
        &[],
    );
}

#[test]
fn a_confined_build_uses_the_fetched_git_dependencies_and_cannot_change_them() {
    let base = crate::support::output().join(format!("inocode-cargo-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let workspace = base.join("work");
    let temp = base.join("temp");
    let dependency = base.join("dependency");
    // The folder above the Cargo home is above neither of the writable ones.
    let cargo_home = base.join("rust").join("cargo");
    for folder in [
        &workspace.join("src"),
        &temp,
        &dependency.join("src"),
        &cargo_home,
    ] {
        std::fs::create_dir_all(folder).expect("folder");
    }
    let write = |path: std::path::PathBuf, text: &str| std::fs::write(path, text).expect("file");
    write(
        dependency.join("Cargo.toml"),
        "[package]\nname = \"dependency\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write(
        dependency.join("src").join("lib.rs"),
        "pub fn seven() -> i32 { 7 }\n",
    );
    commit_all(&dependency);
    write(
        workspace.join("Cargo.toml"),
        &format!(
            "[package]\nname = \"work\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
             [dependencies]\ndependency = {{ git = \"file:///{}\" }}\n[workspace]\n",
            dependency.display().to_string().replace('\\', "/")
        ),
    );
    write(
        workspace.join("src").join("main.rs"),
        "fn main() { std::process::exit(dependency::seven()) }\n",
    );
    run_as_user(
        &workspace,
        "cargo",
        &["fetch"],
        &[("CARGO_HOME", &cargo_home)],
    );

    let build = "cargo build --offline; if ($LASTEXITCODE -ne 0) { exit 1 }; \
                 .\\target\\debug\\work.exe; if ($LASTEXITCODE -ne 7) { exit 2 }; ";
    let refused = "try { Set-Content -Path \"$env:CARGO_HOME\\config.toml\" -Value bad -ErrorAction Stop; exit 3 } catch { }; \
                  try { Set-Content -Path \"$env:CARGO_HOME\\..\\new.txt\" -Value bad -ErrorAction Stop; exit 4 } catch { }; \
                  exit 0";
    let script = match null_device_opens(&workspace, &temp) {
        true => format!("{build}{refused}"),
        false => refused.to_string(),
    };
    let output = confined(&workspace, &temp, &script)
        .env("CARGO_HOME", &cargo_home)
        .env("CARGO_TARGET_DIR", workspace.join("target"))
        .output()
        .expect("runner");
    assert_eq!(output.status.code(), Some(0), "{}", shown(&output));
    let _ = std::fs::remove_dir_all(&base);
}

fn shown(output: &std::process::Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn powershell_reads_the_utf8_output_of_a_confined_program() {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let base = crate::support::output().join(format!("inocode-utf8-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let workspace = base.join("work");
    let temp = base.join("temp");
    for folder in [&workspace, &temp] {
        std::fs::create_dir_all(folder).expect("folder");
    }
    let text = "アクセスが拒否されました。";
    std::fs::write(workspace.join("text.txt"), format!("{text}\r\n")).expect("text");
    // findstr passes the bytes of the file on as they are.
    let script = "$read = findstr.exe /r . text.txt; \
                  [IO.File]::WriteAllText((Join-Path $PWD 'read.txt'), $read)";
    // A console of its own starts with the system's code page.
    let output = confined(&workspace, &temp, script)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .expect("runner");
    assert_eq!(output.status.code(), Some(0), "{}", shown(&output));
    assert_eq!(
        std::fs::read_to_string(workspace.join("read.txt")).expect("read"),
        text
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn git_reads_a_confined_worktree_and_cannot_change_its_repository() {
    let base = crate::support::output().join(format!("inocode-worktree-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let repository = base.join("repository");
    let workspace = base.join("work");
    let temp = base.join("temp");
    for folder in [&repository, &temp] {
        std::fs::create_dir_all(folder).expect("folder");
    }
    std::fs::write(repository.join("a.txt"), "a\n").expect("file");
    commit_all(&repository);
    let place = workspace.display().to_string();
    run_as_user(
        &repository,
        "git",
        &["worktree", "add", "--quiet", "-b", "side", &place],
        &[],
    );
    std::fs::write(workspace.join("a.txt"), "changed \n").expect("file");

    let read = match null_device_opens(&workspace, &temp) {
        true => {
            "$status = git status --porcelain; if ($LASTEXITCODE -ne 0) { exit 1 }; \
             if ($status -ne ' M a.txt') { exit 2 }; \
             git diff --check | Out-Null; if ($LASTEXITCODE -ne 2) { exit 3 }; "
        }
        false => "",
    };
    let script = format!(
        "{read}foreach ($file in 'config', 'hooks\\pre-commit', 'worktrees\\work\\commondir') {{ \
           try {{ Add-Content -Path (Join-Path '{}' $file) -Value bad -ErrorAction Stop; exit 4 }} catch {{ }} }}; \
         exit 0",
        repository.join(".git").display()
    );
    let output = confined(&workspace, &temp, &script)
        .output()
        .expect("runner");
    assert_eq!(output.status.code(), Some(0), "{}", shown(&output));
    let _ = std::fs::remove_dir_all(&base);
}

/// The project's `.git` can be written by a confined command, so what it
/// names is not made readable unless the repository there knows the project.
#[test]
fn a_git_file_a_confined_command_wrote_opens_no_other_folder() {
    let base = crate::support::output().join(format!("inocode-forged-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let workspace = base.join("worktrees").join("work");
    let temp = base.join("temp");
    let private = base.join("private");
    let repository = base.join("repository");
    let forged = workspace.join("worktrees").join("work");
    let other = repository.join("worktrees").join("other");
    for folder in [
        &temp,
        &forged,
        &other,
        &private.join("objects"),
        &repository.join("objects"),
    ] {
        std::fs::create_dir_all(folder).expect("folder");
    }
    let own = workspace.join(".git");
    std::fs::write(private.join("secret.txt"), "secret").expect("secret");
    std::fs::write(repository.join("secret.txt"), "secret").expect("secret");
    std::fs::write(
        other.join("gitdir"),
        base.join("else").display().to_string(),
    )
    .expect("back");
    std::fs::write(forged.join("gitdir"), own.display().to_string()).expect("back");
    std::fs::write(forged.join("commondir"), private.display().to_string()).expect("common");
    // Taken for a worktree's folder, the workspace would open `base`.
    std::fs::write(workspace.join("gitdir"), own.display().to_string()).expect("back");

    for (named, secret) in [
        (&private, &private),
        (&forged, &private),
        (&workspace, &private),
        (&other, &repository),
    ] {
        std::fs::write(&own, format!("gitdir: {}\n", named.display())).expect(".git");
        let script = format!(
            "try {{ Get-Content -Path '{}' -ErrorAction Stop | Out-Null; exit 3 }} catch {{ exit 7 }}",
            secret.join("secret.txt").display()
        );
        assert_eq!(
            run_confined(&workspace, &temp, &script),
            Some(7),
            "{} was readable",
            secret.display()
        );
    }
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn the_labels_and_grants_of_the_earlier_confinement_are_removed() {
    let base = crate::support::output().join(format!("inocode-migrate-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let workspace = base.join("work");
    let temp = base.join("temp");
    let nested = workspace.join("target").join("debug");
    for folder in [&nested, &temp] {
        std::fs::create_dir_all(folder).expect("folder");
    }
    let built = nested.join("tool.exe");
    std::fs::copy(system_whoami(), &built).expect("copy");
    // What the label-based confinement put on a project folder. icacls does
    // not take `S-1-4-…` SIDs, so that grant is added through .NET.
    let status = Command::new("icacls")
        .arg(&workspace)
        .args([
            "/deny",
            "*S-1-1-0:(CI)(DC)",
            "/setintegritylevel",
            "(OI)(CI)L",
        ])
        .output()
        .expect("icacls");
    assert!(status.status.success(), "{status:?}");
    let script = format!(
        "$item = Get-Item -LiteralPath '{}'; $acl = $item.GetAccessControl('Access'); \
         $sid = New-Object System.Security.Principal.SecurityIdentifier 'S-1-4-1-2'; \
         $acl.AddAccessRule((New-Object System.Security.AccessControl.FileSystemAccessRule \
         $sid, 'Write, Delete, DeleteSubdirectoriesAndFiles', 'ContainerInherit, ObjectInherit', 'None', 'Allow')); \
         $item.SetAccessControl($acl)",
        workspace.display()
    );
    let status = Command::new("powershell.exe")
        .args(["-NoLogo", "-NoProfile", "-Command", &script])
        .status()
        .expect("powershell");
    assert!(status.success());
    assert_eq!(
        integrity_of(&built),
        "S-1-16-4096",
        "the old label was not set up"
    );

    assert_eq!(run_confined(&workspace, &temp, "exit 0"), Some(0));

    assert_eq!(integrity_of(&built), integrity_of(&system_whoami()));
    for path in [&workspace, &built] {
        let listing = Command::new("icacls").arg(path).output().expect("icacls");
        let listing = String::from_utf8_lossy(&listing.stdout);
        assert!(!listing.contains("Low Mandatory Level"), "{listing}");
        assert!(!listing.contains("S-1-4-1-2"), "{listing}");
        assert!(
            !listing.contains("S-1-1-0") && !listing.contains("Everyone"),
            "{listing}"
        );
    }
    let _ = std::fs::remove_dir_all(&base);
}
