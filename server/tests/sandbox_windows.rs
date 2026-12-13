#![cfg(windows)]

use std::path::Path;
use std::process::Command;

#[test]
fn a_confined_command_writes_only_in_the_project_and_temp_folders() {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("inocode-sandbox-{}", std::process::id()));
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
    let base = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("inocode-hidden-{}", std::process::id()));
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
    Command::new(env!("CARGO_BIN_EXE_inocode-server"))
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
        .current_dir(workspace)
        .status()
        .expect("runner")
        .code()
}

#[test]
fn a_program_put_in_a_confined_project_starts_at_the_users_integrity_level() {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("inocode-built-{}", std::process::id()));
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
    let base = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("inocode-confined-built-{}", std::process::id()));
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

#[test]
fn the_labels_and_grants_of_the_earlier_confinement_are_removed() {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("inocode-migrate-{}", std::process::id()));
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
