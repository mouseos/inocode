//! Confinement on Windows. The runner starts the command in the AppContainer
//! `inocode.sandbox`. An AppContainer process reaches a file only when the
//! file's DACL grants its package SID, one of its capability SIDs or ALL
//! APPLICATION PACKAGES, so nothing outside those grants is readable or
//! writable, and no mandatory label is put on the user's folders: what the
//! user builds in the project still starts at the user's own integrity level.
//! Files the command itself creates get Windows' Low label, since an
//! AppContainer process runs at Low integrity; the runner watches the
//! project while the command runs and removes that label from what was
//! created ([`unlabel_created`], docs/evidence/sandbox.md).
//!
//! - Writes: the project folder and the temporary folder each grant, by an
//!   inheritable ACE, a capability SID derived from the folder's path, and
//!   the command holds only the capabilities of its own two folders.
//! - Reads: system folders already grant ALL APPLICATION PACKAGES. The
//!   toolchain and configuration folders that commands read ([`read_roots`])
//!   grant the package SID read and execute. The folders above the project
//!   and above the Cargo home let it list them. The repository a worktree
//!   belongs to grants read to the project's capability only.
//! - The folder [`hide`] is given denies the package SID everything.
//! - The network capabilities internetClient, internetClientServer and
//!   privateNetworkClientServer are granted.
//! - The runner starts itself in the container ([`inside`]) to give the
//!   command its temporary folder.
//!
//! The grants stay on the folders after the command ends. The command line
//! quoting and the kill-on-close job follow DeepSeek Harness
//! `packages/subprocess/win32-process/src/process.ts`.

use std::ffi::c_void;
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr::{addr_of, addr_of_mut, null, null_mut};

use sha2::{Digest, Sha256};
use windows_sys::Win32::Foundation::{
    CloseHandle, LocalFree, SetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT,
    INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows_sys::Win32::Globalization::CP_UTF8;
use windows_sys::Win32::Security::Authorization::{
    GetNamedSecurityInfoW, SetEntriesInAclW, SetNamedSecurityInfoW, DENY_ACCESS, EXPLICIT_ACCESS_W,
    GRANT_ACCESS, NO_MULTIPLE_TRUSTEE, SE_FILE_OBJECT, TRUSTEE_IS_SID, TRUSTEE_IS_UNKNOWN,
    TRUSTEE_W,
};
use windows_sys::Win32::Security::Isolation::{
    CreateAppContainerProfile, DeriveAppContainerSidFromAppContainerName,
};
use windows_sys::Win32::Security::{
    AddAce, CopySid, CreateWellKnownSid, DeriveCapabilitySidsFromName, EqualSid, FreeSid, GetAce,
    GetLengthSid, GetSidIdentifierAuthority, GetTokenInformation, InitializeAcl,
    InitializeSecurityDescriptor, SetFileSecurityW, SetSecurityDescriptorControl,
    SetSecurityDescriptorDacl, TokenUser, WinBuiltinAnyPackageSid,
    WinCapabilityInternetClientServerSid, WinCapabilityInternetClientSid,
    WinCapabilityPrivateNetworkClientServerSid, WinLowLabelSid, WinMediumLabelSid, WinWorldSid,
    ACE_HEADER, ACL, CONTAINER_INHERIT_ACE, DACL_SECURITY_INFORMATION, INHERITED_ACE,
    INHERIT_ONLY_ACE, LABEL_SECURITY_INFORMATION, PSID, SECURITY_CAPABILITIES, SECURITY_DESCRIPTOR,
    SECURITY_MAX_SID_SIZE, SE_DACL_AUTO_INHERITED, SID_AND_ATTRIBUTES,
    SUB_CONTAINERS_AND_OBJECTS_INHERIT, TOKEN_QUERY, TOKEN_USER, WELL_KNOWN_SID_TYPE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, ReadDirectoryChangesW, FILE_ACTION_ADDED, FILE_ACTION_RENAMED_NEW_NAME,
    FILE_ALL_ACCESS, FILE_DELETE_CHILD, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED,
    FILE_GENERIC_EXECUTE, FILE_GENERIC_READ, FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_DIR_NAME,
    FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_INFORMATION, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, SYNCHRONIZE, WRITE_DAC, WRITE_OWNER,
};
use windows_sys::Win32::System::Console::{
    GetStdHandle, SetConsoleCtrlHandler, SetConsoleOutputCP, STD_ERROR_HANDLE, STD_INPUT_HANDLE,
    STD_OUTPUT_HANDLE,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows_sys::Win32::System::SystemServices::{
    ACCESS_ALLOWED_ACE_TYPE, ACCESS_DENIED_ACE_TYPE, SECURITY_DESCRIPTOR_REVISION,
    SE_GROUP_ENABLED, SYSTEM_MANDATORY_LABEL_ACE_TYPE, SYSTEM_MANDATORY_LABEL_NO_READ_UP,
    SYSTEM_MANDATORY_LABEL_NO_WRITE_UP,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateProcessW, DeleteProcThreadAttributeList, GetCurrentProcess,
    GetExitCodeProcess, InitializeProcThreadAttributeList, OpenProcessToken, ResetEvent,
    ResumeThread, SetEvent, TerminateProcess, UpdateProcThreadAttribute, WaitForMultipleObjects,
    WaitForSingleObject, CREATE_SUSPENDED, EXTENDED_STARTUPINFO_PRESENT, INFINITE,
    PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, STARTF_USESHOWWINDOW,
    STARTF_USESTDHANDLES, STARTUPINFOEXW, STARTUPINFOW,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

use super::{Roots, RUNNER_ARGUMENT};

/// The AppContainer every confined command runs in.
const CONTAINER: &str = "inocode.sandbox";
/// Everything but `WRITE_DAC` and `WRITE_OWNER`, so the command cannot
/// rewrite the grants.
const WRITE_MASK: u32 = FILE_ALL_ACCESS & !(WRITE_DAC | WRITE_OWNER);
const READ_MASK: u32 = FILE_GENERIC_READ | FILE_GENERIC_EXECUTE;
/// Listing a folder also lets its entries' attributes be read, which is
/// what resolving a path through it needs.
const LIST_MASK: u32 = FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
const GENERIC_ALL: u32 = 0x1000_0000;
const GENERIC_EXECUTE: u32 = 0x2000_0000;
const GENERIC_READ: u32 = 0x8000_0000;
const SW_HIDE: u16 = 0;
/// The first argument of the runner started inside the AppContainer.
const INSIDE: &str = "--inside";

pub(super) fn confine(
    argv: &[String],
    roots: &Roots,
    runner: &Path,
) -> Result<Vec<String>, String> {
    let text = |path: &Path| {
        path.to_str()
            .map(String::from)
            .ok_or_else(|| format!("{} is not valid Unicode", path.display()))
    };
    let mut confined = vec![
        text(runner)?,
        RUNNER_ARGUMENT.to_string(),
        "--workspace".to_string(),
        text(&roots.folder)?,
        "--temp".to_string(),
        text(&roots.temp)?,
        "--".to_string(),
    ];
    confined.extend(argv.iter().cloned());
    Ok(confined)
}

pub(super) fn run(args: &[String]) -> Result<i32, String> {
    if args.first().map(String::as_str) == Some(INSIDE) {
        return inside(&args[1..]);
    }
    let (workspace, temp, command) = parse(args)?;
    let workspace = canonical_folder("--workspace", workspace)?;
    let temp_canonical = canonical_folder("--temp", temp)?;
    if workspace.starts_with(&temp_canonical) || temp_canonical.starts_with(&workspace) {
        return Err(format!(
            "the temporary folder must be outside the project folder and not contain it: workspace={}; temp={}",
            workspace.display(),
            temp_canonical.display()
        ));
    }

    // The command shares this console and handles its own Ctrl+C; the runner
    // must stay alive to report the command's exit code.
    if unsafe { SetConsoleCtrlHandler(None, 1) } == 0 {
        return Err(last_error("SetConsoleCtrlHandler", "ignore Ctrl+C"));
    }

    let container = container_sid(true)?;
    let known = Known::new()?;
    let workspace_capability = capability_sid(&write_capability(&workspace, false))?;
    let temp_capability = capability_sid(&write_capability(&temp_canonical, true))?;
    grant(&workspace, workspace_capability.ptr(), WRITE_MASK, &known)?;
    grant(&temp_canonical, temp_capability.ptr(), WRITE_MASK, &known)?;
    let any_package = well_known_sid(WinBuiltinAnyPackageSid)?;
    let runner = std::env::current_exe()
        .map_err(|error| format!("could not find the runner itself: {error}"))?;
    grant_read(&runner, container.ptr(), any_package.ptr(), &known)?;
    // PowerShell checks every folder on the way to its working folder and
    // starts in C:\ when one of them is unreadable.
    for ancestor in workspace.ancestors().skip(1) {
        let _ = grant_listing(ancestor, container.ptr(), any_package.ptr());
    }
    for root in read_roots() {
        // A folder the user may not change the DACL of stays unreadable to
        // the command, which then fails on its own when it needs it.
        let _ = grant_read(&root, container.ptr(), any_package.ptr(), &known);
    }
    // Cargo opens a fetched git dependency only when every folder on the way
    // to it can be listed; otherwise it takes the repository for a broken
    // one and tries to delete it and fetch it again.
    if let Some(home) = cargo_home()
        .and_then(|home| std::fs::canonicalize(home).ok())
        .filter(|home| home.join("git").is_dir())
    {
        for ancestor in home.ancestors().skip(1) {
            let _ = grant_listing(ancestor, container.ptr(), any_package.ptr());
        }
    }
    if std::env::var_os("VCINSTALLDIR").is_none() && cargo_home().is_some_and(|home| home.is_dir())
    {
        if let Some(studio) = visual_studio() {
            std::env::set_var("VCINSTALLDIR", format!("{studio}\\VC\\"));
            std::env::set_var("VSINSTALLDIR", format!("{studio}\\"));
            // Rust takes the linker from PATH when this names its target,
            // and works it out from VSINSTALLDIR when it names another.
            std::env::set_var("VSCMD_ARG_TGT_ARCH", "none");
        }
    }
    // Granted to this project's capability, so that commands in other
    // projects cannot read the repository.
    if let Some(repository) = worktree_repository(&workspace) {
        let _ = grant_read(
            &repository,
            workspace_capability.ptr(),
            any_package.ptr(),
            &known,
        );
    }

    let mut capabilities = Vec::new();
    for kind in [
        WinCapabilityInternetClientSid,
        WinCapabilityInternetClientServerSid,
        WinCapabilityPrivateNetworkClientServerSid,
    ] {
        capabilities.push(well_known_sid(kind)?);
    }
    capabilities.push(workspace_capability);
    capabilities.push(temp_capability);
    let mut granted: Vec<SID_AND_ATTRIBUTES> = capabilities
        .iter()
        .map(|sid| SID_AND_ATTRIBUTES {
            Sid: sid.ptr(),
            Attributes: SE_GROUP_ENABLED as u32,
        })
        .collect();
    let security = SECURITY_CAPABILITIES {
        AppContainerSid: container.ptr(),
        Capabilities: granted.as_mut_ptr(),
        CapabilityCount: granted.len() as u32,
        Reserved: 0,
    };
    let runner = runner
        .to_str()
        .ok_or_else(|| format!("{} is not valid Unicode", runner.display()))?
        .to_string();
    let mut shim = vec![
        runner,
        RUNNER_ARGUMENT.to_string(),
        INSIDE.to_string(),
        "--temp".to_string(),
        temp.to_string(),
        "--".to_string(),
    ];
    shim.extend(command.iter().cloned());
    // A file's times can lag the clock by the file system's resolution.
    let since = std::time::SystemTime::now() - std::time::Duration::from_secs(2);
    let watch = Watch::start(&workspace);
    let code = spawn_and_wait(Some(&security), &shim);
    unlabel_created(&workspace, watch, since, &known);
    code
}

/// The runner started inside the AppContainer. Windows points TMP and TEMP
/// of every process it starts in an AppContainer at the container's
/// profile, whatever environment it is given; processes those start keep
/// the environment they are given, so this sets the command's temporary
/// folder and starts the command.
fn inside(args: &[String]) -> Result<i32, String> {
    let (temp, command) = match args {
        [flag, temp, separator, command @ ..]
            if flag == "--temp" && separator == "--" && !command.is_empty() =>
        {
            (temp, command)
        }
        _ => return Err(format!("{INSIDE} expects --temp <folder> -- <command>")),
    };
    if unsafe { SetConsoleCtrlHandler(None, 1) } == 0 {
        return Err(last_error("SetConsoleCtrlHandler", "ignore Ctrl+C"));
    }
    std::env::set_var("TMP", temp);
    std::env::set_var("TEMP", temp);
    // PowerShell decodes what a program writes to it with the console's
    // output code page, and most development tools write UTF-8. Without a
    // console there is no code page to set.
    unsafe { SetConsoleOutputCP(CP_UTF8) };
    // Python writes to a pipe in the system's code page unless told.
    if std::env::var_os("PYTHONIOENCODING").is_none() {
        std::env::set_var("PYTHONIOENCODING", "utf-8");
    }
    spawn_and_wait(None, command)
}

fn parse(args: &[String]) -> Result<(&str, &str, &[String]), String> {
    let mut workspace = None;
    let mut temp = None;
    let mut index = 0;
    loop {
        match args.get(index).map(String::as_str) {
            Some("--") => break,
            Some(flag @ ("--workspace" | "--temp")) => {
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| format!("missing value after {flag}"))?;
                if flag == "--workspace" {
                    workspace = Some(value.as_str());
                } else {
                    temp = Some(value.as_str());
                }
                index += 2;
            }
            Some(other) => return Err(format!("unknown argument: {other}")),
            None => return Err("missing -- before the command".into()),
        }
    }
    let command = &args[index + 1..];
    if command.is_empty() {
        return Err("missing command after --".into());
    }
    Ok((
        workspace.ok_or("missing --workspace")?,
        temp.ok_or("missing --temp")?,
        command,
    ))
}

fn canonical_folder(label: &str, path: &str) -> Result<PathBuf, String> {
    let canonical = std::fs::canonicalize(path)
        .map_err(|error| format!("{label} {path} cannot be resolved: {error}"))?;
    if !canonical.is_dir() {
        return Err(format!("{label} is not an existing directory: {path}"));
    }
    Ok(canonical)
}

/// The name of the capability that may write `folder`. The same folder
/// always gets the same name, so a repeated grant finds its ACE in place,
/// and a command holds the capability of no other folder.
fn write_capability(folder: &Path, temp: bool) -> String {
    let mut hasher = Sha256::new();
    if temp {
        hasher.update(b"temp\0");
    }
    hasher.update(folder.to_string_lossy().as_bytes());
    let digest = hasher.finalize();
    let hex: String = digest[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("{CONTAINER}.write.{hex}")
}

fn cargo_home() -> Option<PathBuf> {
    match std::env::var_os("CARGO_HOME").filter(|value| !value.is_empty()) {
        Some(home) => Some(home.into()),
        None => std::env::var_os("USERPROFILE").map(|home| PathBuf::from(home).join(".cargo")),
    }
}

/// The folder of the newest Visual Studio with the C++ tools. Its list of
/// installations is not readable in the container, so the runner asks for it
/// outside.
fn visual_studio() -> Option<String> {
    let programs = PathBuf::from(std::env::var_os("ProgramFiles(x86)")?);
    let output =
        std::process::Command::new(programs.join(r"Microsoft Visual Studio\Installer\vswhere.exe"))
            .args(["-latest", "-products", "*", "-requiresAny", "-requires"])
            .arg("Microsoft.VisualStudio.Component.VC.Tools.x86.x64")
            .arg("Microsoft.VisualStudio.Component.VC.Tools.ARM64")
            .args(["-property", "installationPath", "-utf8", "-nologo"])
            .stdin(std::process::Stdio::null())
            .output()
            .ok()?;
    let folder = String::from_utf8(output.stdout).ok()?;
    let folder = folder.trim().trim_end_matches('\\');
    (!folder.is_empty()).then(|| folder.to_string())
}

/// The `.git` folder of the repository that `workspace` is a worktree of. A
/// confined command can write the workspace's `.git` file, so the folder it
/// names counts only when it is `<repository>/worktrees/<name>` outside the
/// workspace and its own `gitdir` file, which the command cannot write there,
/// names the workspace back.
fn worktree_repository(workspace: &Path) -> Option<PathBuf> {
    let own = workspace.join(".git");
    let text = std::fs::read_to_string(&own).ok()?;
    let named = text.strip_prefix("gitdir:")?.trim();
    let entry = std::fs::canonicalize(workspace.join(named)).ok()?;
    if entry.starts_with(workspace) {
        return None;
    }
    let back = std::fs::read_to_string(entry.join("gitdir")).ok()?;
    let back = std::fs::canonicalize(entry.join(back.trim())).ok()?;
    // `workspace` is canonical, so this also refuses a `.git` that is a link
    // to the one of another worktree.
    if back != own {
        return None;
    }
    let worktrees = entry.parent()?;
    if worktrees.file_name()? != "worktrees" {
        return None;
    }
    worktrees.parent().map(PathBuf::from)
}

/// The folders, besides the system ones, that commands commonly read:
/// every folder on `PATH`, the Cargo and rustup homes, Git's global
/// configuration, Windows PowerShell's module folders and the folder of its
/// module analysis cache. To find a command PowerShell looks through the
/// installed modules, and one module folder it cannot read, or a cache it
/// cannot read, makes it give up before it reaches its own modules
/// (`Get-ChildItem` "is not recognized"). Each module folder is listed, since
/// one installed with its own DACL does not inherit a grant on its parent. Drive roots and the folders that hold the user profile are
/// left out, since granting them would reach every file below. Ancestors
/// come first, so a folder already covered by an inherited grant is skipped.
fn read_roots() -> Vec<PathBuf> {
    let profile = std::env::var_os("USERPROFILE").map(PathBuf::from);
    let var = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty());
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(path) = var("PATH") {
        candidates.extend(std::env::split_paths(&path));
    }
    candidates.extend(cargo_home());
    match var("RUSTUP_HOME") {
        Some(value) => candidates.push(value.into()),
        None => candidates.extend(profile.as_ref().map(|home| home.join(".rustup"))),
    }
    candidates.extend(var("GIT_CONFIG_GLOBAL").map(PathBuf::from));
    match var("XDG_CONFIG_HOME") {
        Some(value) => candidates.push(PathBuf::from(value).join("git")),
        None => candidates.extend(
            profile
                .as_ref()
                .map(|home| home.join(".config").join("git")),
        ),
    }
    candidates.extend(profile.as_ref().map(|home| home.join(".gitconfig")));
    if let Some(path) = var("PSModulePath") {
        for folder in std::env::split_paths(&path) {
            if let Ok(entries) = std::fs::read_dir(&folder) {
                candidates.extend(
                    entries
                        .flatten()
                        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
                        .map(|entry| entry.path()),
                );
            }
            candidates.push(folder);
        }
    }
    match var("PSModuleAnalysisCachePath") {
        Some(file) => candidates.extend(PathBuf::from(file).parent().map(PathBuf::from)),
        None => candidates.extend(var("LOCALAPPDATA").map(|local| {
            PathBuf::from(local)
                .join("Microsoft")
                .join("Windows")
                .join("PowerShell")
        })),
    }

    let profile = profile.and_then(|home| std::fs::canonicalize(home).ok());
    let mut roots: Vec<PathBuf> = candidates
        .into_iter()
        .filter_map(|path| std::fs::canonicalize(path).ok())
        .filter(|path| {
            path.parent().is_some() && !profile.as_ref().is_some_and(|home| home.starts_with(path))
        })
        .collect();
    roots.sort_by_key(|path| path.components().count());
    roots.dedup();
    roots
}

fn last_error(api: &str, context: &str) -> String {
    format!("{api} failed ({context}): {}", io::Error::last_os_error())
}

fn win32_error(api: &str, code: u32, context: &str) -> String {
    format!(
        "{api} failed ({context}): {}",
        io::Error::from_raw_os_error(code as i32)
    )
}

fn wide(text: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

/// Memory the system allocated with `LocalAlloc`.
struct Local(*mut c_void);

impl Drop for Local {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { LocalFree(self.0) };
        }
    }
}

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CloseHandle(self.0) };
        }
    }
}

/// A SID copied into memory this process owns.
struct SidBuffer(Vec<u32>);

impl SidBuffer {
    fn ptr(&self) -> PSID {
        self.0.as_ptr() as PSID
    }
}

fn well_known_sid(kind: WELL_KNOWN_SID_TYPE) -> Result<SidBuffer, String> {
    let mut buffer = vec![0u32; SECURITY_MAX_SID_SIZE as usize / 4];
    let mut size = SECURITY_MAX_SID_SIZE;
    if unsafe { CreateWellKnownSid(kind, null_mut(), buffer.as_mut_ptr().cast(), &mut size) } == 0 {
        return Err(last_error("CreateWellKnownSid", &format!("type {kind}")));
    }
    Ok(SidBuffer(buffer))
}

fn copy_sid(sid: PSID) -> Result<SidBuffer, String> {
    let length = unsafe { GetLengthSid(sid) };
    let mut copy = vec![0u32; (length as usize).div_ceil(4)];
    if unsafe { CopySid(length, copy.as_mut_ptr().cast(), sid) } == 0 {
        return Err(last_error("CopySid", "SID"));
    }
    Ok(SidBuffer(copy))
}

/// The package SID of [`CONTAINER`]. With `create_profile`, the container's
/// profile (its folder and registry key) is created first when it does not
/// exist: `CreateProcessW` fails with "file not found" for a container
/// without one. Deriving the SID alone needs no profile.
fn container_sid(create_profile: bool) -> Result<SidBuffer, String> {
    let name = wide(CONTAINER);
    let mut sid: PSID = null_mut();
    let mut code = -1;
    if create_profile {
        code = unsafe {
            CreateAppContainerProfile(
                name.as_ptr(),
                name.as_ptr(),
                name.as_ptr(),
                null(),
                0,
                &mut sid,
            )
        };
    }
    // Another runner may be creating the profile at the same moment; the SID
    // is the same either way.
    if code != 0 {
        code = unsafe { DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut sid) };
    }
    if code != 0 || sid.is_null() {
        return Err(format!(
            "could not get the AppContainer {CONTAINER}: {}",
            io::Error::from_raw_os_error(code)
        ));
    }
    let copy = copy_sid(sid);
    unsafe { FreeSid(sid) };
    copy
}

fn capability_sid(name: &str) -> Result<SidBuffer, String> {
    let mut groups: *mut PSID = null_mut();
    let mut group_count = 0u32;
    let mut sids: *mut PSID = null_mut();
    let mut sid_count = 0u32;
    let ok = unsafe {
        DeriveCapabilitySidsFromName(
            wide(name).as_ptr(),
            &mut groups,
            &mut group_count,
            &mut sids,
            &mut sid_count,
        )
    };
    if ok == 0 {
        return Err(last_error("DeriveCapabilitySidsFromName", name));
    }
    let free = |array: *mut PSID, count: u32| {
        for index in 0..count as usize {
            unsafe { LocalFree(*array.add(index)) };
        }
        unsafe { LocalFree(array.cast()) };
    };
    let copy = if sid_count == 0 {
        Err(format!("no capability SID for {name}"))
    } else {
        copy_sid(unsafe { *sids })
    };
    free(groups, group_count);
    free(sids, sid_count);
    copy
}

fn explicit_access(sid: PSID, mode: i32, mask: u32, inheritance: u32) -> EXPLICIT_ACCESS_W {
    EXPLICIT_ACCESS_W {
        grfAccessPermissions: mask,
        grfAccessMode: mode,
        grfInheritance: inheritance,
        Trustee: TRUSTEE_W {
            pMultipleTrustee: null_mut(),
            MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_UNKNOWN,
            ptstrName: sid.cast(),
        },
    }
}

/// One ACE of an ACL. Allowed, denied and mandatory-label ACEs share the
/// header, mask, SID layout.
struct Ace {
    raw: *const c_void,
    kind: u32,
    flags: u32,
    mask: u32,
    sid: PSID,
}

fn aces(acl: *const ACL) -> Vec<Ace> {
    if acl.is_null() {
        return Vec::new();
    }
    let count = unsafe { (*acl).AceCount };
    (0..u32::from(count))
        .filter_map(|index| {
            let mut ace: *mut c_void = null_mut();
            if unsafe { GetAce(acl, index, &mut ace) } == 0 {
                return None;
            }
            let header = unsafe { &*(ace as *const ACE_HEADER) };
            Some(Ace {
                raw: ace,
                kind: u32::from(header.AceType),
                flags: u32::from(header.AceFlags),
                mask: unsafe { *(ace.cast::<u8>().add(4) as *const u32) },
                sid: unsafe { ace.cast::<u8>().add(8) } as PSID,
            })
        })
        .collect()
}

fn same_sid(left: PSID, right: PSID) -> bool {
    unsafe { EqualSid(left, right) != 0 }
}

/// A copy of `acl` without the ACEs `drop` selects, and whether any was
/// dropped.
fn without(acl: *const ACL, drop: impl Fn(&Ace) -> bool) -> Result<(Vec<u64>, bool), String> {
    let size = unsafe { (*acl).AclSize };
    let revision = u32::from(unsafe { (*acl).AclRevision });
    let mut buffer = vec![0u64; usize::from(size).div_ceil(8)];
    let copy = buffer.as_mut_ptr() as *mut ACL;
    if unsafe { InitializeAcl(copy, u32::from(size), revision) } == 0 {
        return Err(last_error("InitializeAcl", "copy"));
    }
    let mut dropped = false;
    for ace in aces(acl) {
        if drop(&ace) {
            dropped = true;
            continue;
        }
        let length = u32::from(unsafe { (*(ace.raw as *const ACE_HEADER)).AceSize });
        if unsafe { AddAce(copy, revision, u32::MAX, ace.raw, length) } == 0 {
            return Err(last_error("AddAce", "copy"));
        }
    }
    Ok((buffer, dropped))
}

/// SIDs the grants of the earlier, label-based confinement used.
struct Known {
    user: SidBuffer,
    world: SidBuffer,
    low: SidBuffer,
    medium: SidBuffer,
}

impl Known {
    fn new() -> Result<Self, String> {
        Ok(Self {
            user: current_user()?,
            world: well_known_sid(WinWorldSid)?,
            low: well_known_sid(WinLowLabelSid)?,
            medium: well_known_sid(WinMediumLabelSid)?,
        })
    }

    /// The DACL entries the label-based confinement wrote: the write grant
    /// to a SID derived from the folder (`S-1-4-…`), the deny of
    /// `FILE_DELETE_CHILD` to Everyone on subfolders, and the user's
    /// `WRITE_OWNER`.
    fn is_old_grant(&self, ace: &Ace) -> bool {
        if ace.flags & INHERITED_ACE != 0 {
            return false;
        }
        match ace.kind {
            ACCESS_ALLOWED_ACE_TYPE if ace.flags == SUB_CONTAINERS_AND_OBJECTS_INHERIT => {
                let authority = unsafe { (*GetSidIdentifierAuthority(ace.sid)).Value };
                authority == [0, 0, 0, 0, 0, 4]
            }
            ACCESS_ALLOWED_ACE_TYPE => {
                ace.flags == 0 && ace.mask == WRITE_OWNER && same_sid(ace.sid, self.user.ptr())
            }
            ACCESS_DENIED_ACE_TYPE => {
                ace.flags == CONTAINER_INHERIT_ACE
                    && ace.mask == FILE_DELETE_CHILD
                    && same_sid(ace.sid, self.world.ptr())
            }
            _ => false,
        }
    }

    /// The labels it wrote: Low no-write-up on the folders commands wrote
    /// in, Medium no-read-up and no-write-up on the hidden folder.
    fn is_old_label(&self, ace: &Ace) -> bool {
        ace.kind == SYSTEM_MANDATORY_LABEL_ACE_TYPE
            && ace.flags & INHERITED_ACE == 0
            && ((ace.mask == SYSTEM_MANDATORY_LABEL_NO_WRITE_UP
                && same_sid(ace.sid, self.low.ptr()))
                || (ace.mask
                    == SYSTEM_MANDATORY_LABEL_NO_WRITE_UP | SYSTEM_MANDATORY_LABEL_NO_READ_UP
                    && same_sid(ace.sid, self.medium.ptr())))
    }
}

fn current_user() -> Result<SidBuffer, String> {
    let mut token: HANDLE = null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(last_error("OpenProcessToken", "this process"));
    }
    let token = Handle(token);
    let mut needed = 0u32;
    unsafe { GetTokenInformation(token.0, TokenUser, null_mut(), 0, &mut needed) };
    if needed == 0 {
        return Err(last_error("GetTokenInformation", "TokenUser"));
    }
    let mut buffer = vec![0u64; (needed as usize).div_ceil(8)];
    if unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            needed,
            &mut needed,
        )
    } == 0
    {
        return Err(last_error("GetTokenInformation", "TokenUser"));
    }
    copy_sid(unsafe { (*(buffer.as_ptr() as *const TOKEN_USER)).User.Sid })
}

/// The DACL and mandatory label of `path`, released with the descriptor.
struct Security {
    dacl: *mut ACL,
    label: *mut ACL,
    _descriptor: Local,
}

fn security(path: &Path) -> Result<Security, String> {
    let name = wide(path);
    let mut dacl: *mut ACL = null_mut();
    let mut label: *mut ACL = null_mut();
    let mut descriptor: *mut c_void = null_mut();
    let code = unsafe {
        GetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut dacl,
            &mut label,
            &mut descriptor,
        )
    };
    if code != 0 {
        return Err(win32_error(
            "GetNamedSecurityInfoW",
            code,
            &path.display().to_string(),
        ));
    }
    Ok(Security {
        dacl,
        label,
        _descriptor: Local(descriptor),
    })
}

/// Writes `path`'s DACL with the old grants removed and `entries` added, and,
/// when it carries an old label, its label without it. Windows passes both
/// on to what inherits from `path`. Nothing is written when the DACL holds
/// no old grant and `present` says the entries are already there.
fn rewrite(
    path: &Path,
    entries: &[EXPLICIT_ACCESS_W],
    present: impl Fn(&Security) -> bool,
    known: &Known,
) -> Result<(), String> {
    let context = path.display().to_string();
    let current = security(path)?;
    let old_grant = aces(current.dacl).iter().any(|ace| known.is_old_grant(ace));
    let old_label = aces(current.label)
        .iter()
        .any(|ace| known.is_old_label(ace));
    if !old_grant && !old_label && (entries.is_empty() || present(&current)) {
        return Ok(());
    }
    let stripped = if current.dacl.is_null() {
        None
    } else {
        Some(without(current.dacl, |ace| known.is_old_grant(ace))?.0)
    };
    let base = stripped
        .as_ref()
        .map_or(null(), |buffer| buffer.as_ptr() as *const ACL);
    let mut merged: *mut ACL = null_mut();
    let code =
        unsafe { SetEntriesInAclW(entries.len() as u32, entries.as_ptr(), base, &mut merged) };
    if code != 0 {
        return Err(win32_error("SetEntriesInAclW", code, &context));
    }
    let merged = Local(merged.cast());
    let label = if old_label {
        Some(without(current.label, |ace| known.is_old_label(ace))?.0)
    } else {
        None
    };
    let mut information = DACL_SECURITY_INFORMATION;
    if label.is_some() {
        information |= LABEL_SECURITY_INFORMATION;
    }
    let name = wide(path);
    let code = unsafe {
        SetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            information,
            null_mut(),
            null_mut(),
            merged.0 as *const ACL,
            label
                .as_ref()
                .map_or(null(), |buffer| buffer.as_ptr() as *const ACL),
        )
    };
    if code != 0 {
        return Err(win32_error("SetNamedSecurityInfoW", code, &context));
    }
    Ok(())
}

fn inheritance(path: &Path) -> u32 {
    if path.is_dir() {
        SUB_CONTAINERS_AND_OBJECTS_INHERIT
    } else {
        0
    }
}

/// Grants `sid` `mask` on `folder` and what it holds, and removes what the
/// label-based confinement had put on it. The user is granted `WRITE_OWNER`
/// there too, which changing a file's label needs ([`unlabel`]); the
/// command does not get it, since its capability grant leaves it out.
fn grant(folder: &Path, sid: PSID, mask: u32, known: &Known) -> Result<(), String> {
    let flags = inheritance(folder);
    let has = |current: &Security, sid: PSID, mask: u32| {
        aces(current.dacl).iter().any(|ace| {
            ace.kind == ACCESS_ALLOWED_ACE_TYPE
                && ace.flags == flags
                && ace.mask & mask == mask
                && same_sid(ace.sid, sid)
        })
    };
    rewrite(
        folder,
        &[
            explicit_access(sid, GRANT_ACCESS, mask, flags),
            explicit_access(known.user.ptr(), GRANT_ACCESS, WRITE_OWNER, flags),
        ],
        |current| has(current, sid, mask) && has(current, known.user.ptr(), WRITE_OWNER),
        known,
    )
}

/// Removes the Low label Windows put on `path` when a confined command
/// created it, so a program built by the command starts at the user's own
/// integrity level. Only a label set on `path` itself is removed.
fn unlabel(path: &Path, known: &Known) -> Result<(), String> {
    let current = security(path)?;
    let low = |ace: &Ace| {
        ace.kind == SYSTEM_MANDATORY_LABEL_ACE_TYPE
            && ace.flags & INHERITED_ACE == 0
            && same_sid(ace.sid, known.low.ptr())
    };
    if !aces(current.label).iter().any(low) {
        return Ok(());
    }
    let (label, _) = without(current.label, low)?;
    let code = unsafe {
        SetNamedSecurityInfoW(
            wide(path).as_ptr(),
            SE_FILE_OBJECT,
            LABEL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            null(),
            label.as_ptr() as *const ACL,
        )
    };
    if code != 0 {
        return Err(win32_error(
            "SetNamedSecurityInfoW",
            code,
            &path.display().to_string(),
        ));
    }
    Ok(())
}

/// The names created in a folder while a command runs, read with
/// `ReadDirectoryChangesW`, so the labels are removed without walking a
/// project of hundreds of thousands of files after every command.
struct Watch {
    stop: Handle,
    thread: std::thread::JoinHandle<Result<Created, String>>,
}

#[derive(Default)]
struct Created {
    paths: std::collections::BTreeSet<PathBuf>,
    /// More changes came than the buffer held, so some names are missing.
    overflowed: bool,
}

/// How long the watch waits for changes still queued once the command
/// has ended.
const QUIET_MS: u32 = 200;
const WATCH_BUFFER: usize = 1 << 20;

impl Watch {
    /// Returns once the folder is watched.
    fn start(folder: &Path) -> Result<Self, String> {
        let stop = Handle(unsafe { CreateEventW(null(), 1, 0, null()) });
        if stop.0.is_null() {
            return Err(last_error("CreateEventW", "watch stop"));
        }
        let (ready, started) = std::sync::mpsc::channel();
        let folder = folder.to_path_buf();
        let stop_event = stop.0 as usize;
        let thread = std::thread::spawn(move || watch(&folder, stop_event as HANDLE, ready));
        match started.recv() {
            Ok(Ok(())) => Ok(Self { stop, thread }),
            Ok(Err(error)) => Err(error),
            Err(_) => Err("the watch thread ended before it started".to_string()),
        }
    }

    fn finish(self) -> Result<Created, String> {
        unsafe { SetEvent(self.stop.0) };
        self.thread
            .join()
            .map_err(|_| "the watch thread panicked".to_string())?
    }
}

fn watch(
    folder: &Path,
    stop: HANDLE,
    ready: std::sync::mpsc::Sender<Result<(), String>>,
) -> Result<Created, String> {
    let context = folder.display().to_string();
    let fail = |error: String| {
        let _ = ready.send(Err(error.clone()));
        Err(error)
    };
    let directory = unsafe {
        CreateFileW(
            wide(folder).as_ptr(),
            FILE_LIST_DIRECTORY,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
            null_mut(),
        )
    };
    if directory == INVALID_HANDLE_VALUE {
        return fail(last_error("CreateFileW", &context));
    }
    let directory = Handle(directory);
    let done = Handle(unsafe { CreateEventW(null(), 1, 0, null()) });
    if done.0.is_null() {
        return fail(last_error("CreateEventW", "watch"));
    }
    let mut buffer = vec![0u64; WATCH_BUFFER / 8];
    let mut created = Created::default();
    let mut ready = Some(ready);
    let mut stopping = false;
    loop {
        let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
        overlapped.hEvent = done.0;
        unsafe { ResetEvent(done.0) };
        if unsafe {
            ReadDirectoryChangesW(
                directory.0,
                buffer.as_mut_ptr().cast(),
                WATCH_BUFFER as u32,
                1,
                FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME,
                null_mut(),
                &mut overlapped,
                None,
            )
        } == 0
        {
            let error = last_error("ReadDirectoryChangesW", &context);
            return match ready.take() {
                Some(ready) => {
                    let _ = ready.send(Err(error.clone()));
                    Err(error)
                }
                None => Err(error),
            };
        }
        if let Some(ready) = ready.take() {
            let _ = ready.send(Ok(()));
        }
        let mut signalled = if stopping {
            unsafe { WaitForSingleObject(done.0, QUIET_MS) == WAIT_OBJECT_0 }
        } else {
            let events = [done.0, stop];
            let which = unsafe { WaitForMultipleObjects(2, events.as_ptr(), 0, INFINITE) };
            which == WAIT_OBJECT_0
        };
        if !signalled && !stopping {
            stopping = true;
            signalled = unsafe { WaitForSingleObject(done.0, QUIET_MS) == WAIT_OBJECT_0 };
        }
        let mut bytes = 0u32;
        if !signalled {
            unsafe { CancelIoEx(directory.0, &overlapped) };
            unsafe { GetOverlappedResult(directory.0, &overlapped, &mut bytes, 1) };
            return Ok(created);
        }
        if unsafe { GetOverlappedResult(directory.0, &overlapped, &mut bytes, 0) } == 0 {
            return Err(last_error("GetOverlappedResult", &context));
        }
        if bytes == 0 {
            created.overflowed = true;
            continue;
        }
        let base = buffer.as_ptr().cast::<u8>();
        let mut offset = 0usize;
        loop {
            let entry = unsafe { &*(base.add(offset) as *const FILE_NOTIFY_INFORMATION) };
            if entry.Action == FILE_ACTION_ADDED || entry.Action == FILE_ACTION_RENAMED_NEW_NAME {
                let name = unsafe {
                    std::slice::from_raw_parts(
                        entry.FileName.as_ptr(),
                        entry.FileNameLength as usize / 2,
                    )
                };
                created
                    .paths
                    .insert(folder.join(std::ffi::OsString::from_wide(name)));
            }
            if entry.NextEntryOffset == 0 {
                break;
            }
            offset += entry.NextEntryOffset as usize;
        }
    }
}

/// What in `folder` was created or changed since `since`, for when the
/// watch missed names. Links and junctions are not followed.
fn changed_since(folder: &Path, since: std::time::SystemTime, found: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_symlink() {
            continue;
        }
        let path = entry.path();
        if let Ok(metadata) = entry.metadata() {
            let newest = [metadata.created(), metadata.modified()]
                .into_iter()
                .flatten()
                .max();
            if newest.is_some_and(|time| time >= since) {
                found.push(path.clone());
            }
        }
        if kind.is_dir() {
            changed_since(&path, since, found);
        }
    }
}

/// Removes the Low label from what the command created in `workspace`.
/// The command has run whatever happens here, so a failure is reported
/// and does not change its exit code.
fn unlabel_created(
    workspace: &Path,
    watch: Result<Watch, String>,
    since: std::time::SystemTime,
    known: &Known,
) {
    let created = watch.and_then(Watch::finish);
    let paths: Vec<PathBuf> = match created {
        Ok(created) if !created.overflowed => created.paths.into_iter().collect(),
        _ => {
            let mut found = Vec::new();
            changed_since(workspace, since, &mut found);
            found
        }
    };
    let mut failed = Vec::new();
    for path in paths {
        if std::fs::symlink_metadata(&path).is_err() {
            continue;
        }
        if let Err(error) = unlabel(&path, known) {
            failed.push(error);
        }
    }
    if let Some(first) = failed.first() {
        eprintln!(
            "inocode-sandbox: {} files the command created keep the Low label, so programs among them start at Low integrity: {first}",
            failed.len()
        );
    }
}

/// Grants the package SID read and execute on `root` unless the package SID
/// or ALL APPLICATION PACKAGES can already read it.
fn grant_read(
    root: &Path,
    container: PSID,
    any_package: PSID,
    known: &Known,
) -> Result<(), String> {
    let readable = |current: &Security| {
        aces(current.dacl).iter().any(|ace| {
            ace.kind == ACCESS_ALLOWED_ACE_TYPE
                && ace.flags & INHERIT_ONLY_ACE == 0
                && (same_sid(ace.sid, container) || same_sid(ace.sid, any_package))
                && (ace.mask & READ_MASK == READ_MASK
                    || ace.mask & GENERIC_ALL != 0
                    || ace.mask & (GENERIC_READ | GENERIC_EXECUTE)
                        == GENERIC_READ | GENERIC_EXECUTE)
        })
    };
    let flags = inheritance(root);
    rewrite(
        root,
        &[explicit_access(container, GRANT_ACCESS, READ_MASK, flags)],
        readable,
        known,
    )
}

/// Lets the package SID list `folder` itself, unless it or ALL APPLICATION
/// PACKAGES already may. The ACE is not inherited, so the security
/// descriptor is written with `SetFileSecurityW`, which, unlike
/// `SetNamedSecurityInfoW`, does not walk everything below `folder`.
fn grant_listing(folder: &Path, container: PSID, any_package: PSID) -> Result<(), String> {
    let context = folder.display().to_string();
    let current = security(folder)?;
    let listable = aces(current.dacl).iter().any(|ace| {
        ace.kind == ACCESS_ALLOWED_ACE_TYPE
            && ace.flags & INHERIT_ONLY_ACE == 0
            && (same_sid(ace.sid, container) || same_sid(ace.sid, any_package))
            && (ace.mask & LIST_MASK == LIST_MASK || ace.mask & (GENERIC_ALL | GENERIC_READ) != 0)
    });
    if listable || current.dacl.is_null() {
        return Ok(());
    }
    let entry = explicit_access(container, GRANT_ACCESS, LIST_MASK, 0);
    let mut merged: *mut ACL = null_mut();
    let code = unsafe { SetEntriesInAclW(1, &entry, current.dacl, &mut merged) };
    if code != 0 {
        return Err(win32_error("SetEntriesInAclW", code, &context));
    }
    let merged = Local(merged.cast());
    let mut descriptor: SECURITY_DESCRIPTOR = unsafe { std::mem::zeroed() };
    let pointer = addr_of_mut!(descriptor).cast::<c_void>();
    if unsafe { InitializeSecurityDescriptor(pointer, SECURITY_DESCRIPTOR_REVISION) } == 0
        || unsafe { SetSecurityDescriptorDacl(pointer, 1, merged.0 as *const ACL, 0) } == 0
        || unsafe {
            SetSecurityDescriptorControl(pointer, SE_DACL_AUTO_INHERITED, SE_DACL_AUTO_INHERITED)
        } == 0
    {
        return Err(last_error("security descriptor", &context));
    }
    if unsafe { SetFileSecurityW(wide(folder).as_ptr(), DACL_SECURITY_INFORMATION, pointer) } == 0 {
        return Err(last_error("SetFileSecurityW", &context));
    }
    Ok(())
}

/// Keeps confined commands from reading or writing `folder` and what it
/// holds: an explicit, inherited deny of everything to the package SID,
/// which precedes any grant `folder` would inherit from above. A temporary
/// folder inside it is still writable, since its own explicit grant comes
/// before the deny it inherits. The labels and grants the label-based
/// confinement put on `folder` and what it holds are removed first. Nothing
/// is written when the deny is already there.
pub(super) fn hide(folder: &Path) -> Result<(), String> {
    let container = container_sid(false)?;
    let known = Known::new()?;
    let denied = |current: &Security| {
        aces(current.dacl).iter().any(|ace| {
            ace.kind == ACCESS_DENIED_ACE_TYPE
                && ace.flags == SUB_CONTAINERS_AND_OBJECTS_INHERIT
                && ace.mask == FILE_ALL_ACCESS
                && same_sid(ace.sid, container.ptr())
        })
    };
    if denied(&security(folder)?) {
        return Ok(());
    }
    clean_inside(folder, &known)?;
    rewrite(
        folder,
        &[explicit_access(
            container.ptr(),
            DENY_ACCESS,
            FILE_ALL_ACCESS,
            SUB_CONTAINERS_AND_OBJECTS_INHERIT,
        )],
        denied,
        &known,
    )
}

/// Removes the old labels and grants from everything inside `folder`; the
/// label-based confinement labelled each item there one by one.
fn clean_inside(folder: &Path, known: &Known) -> Result<(), String> {
    let entries = std::fs::read_dir(folder)
        .map_err(|error| format!("could not list {}: {error}", folder.display()))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("{}: {error}", folder.display()))?;
        let path = entry.path();
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            clean_inside(&path, known)?;
        }
        rewrite(&path, &[], |_| true, known)?;
    }
    Ok(())
}

/// Quotes one argument the way `CommandLineToArgvW` splits it.
fn quote(argument: &str) -> String {
    if argument.is_empty() {
        return "\"\"".into();
    }
    if !argument.contains(|c: char| c.is_whitespace() || c == '"') {
        return argument.into();
    }
    let mut quoted = String::from("\"");
    let mut backslashes = 0;
    for c in argument.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                quoted.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                quoted.push('"');
                backslashes = 0;
            }
            _ => {
                quoted.extend(std::iter::repeat_n('\\', backslashes));
                quoted.push(c);
                backslashes = 0;
            }
        }
    }
    quoted.extend(std::iter::repeat_n('\\', backslashes * 2));
    quoted.push('"');
    quoted
}

/// The attribute list that puts a new process in the AppContainer.
struct Attributes(Vec<u64>);

impl Drop for Attributes {
    fn drop(&mut self) {
        unsafe { DeleteProcThreadAttributeList(self.0.as_mut_ptr().cast()) };
    }
}

fn container_attributes(capabilities: &SECURITY_CAPABILITIES) -> Result<Attributes, String> {
    let mut size = 0usize;
    unsafe { InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut size) };
    if size == 0 {
        return Err(last_error("InitializeProcThreadAttributeList", "size"));
    }
    let mut buffer = vec![0u64; size.div_ceil(8)];
    if unsafe { InitializeProcThreadAttributeList(buffer.as_mut_ptr().cast(), 1, 0, &mut size) }
        == 0
    {
        return Err(last_error("InitializeProcThreadAttributeList", "list"));
    }
    let mut attributes = Attributes(buffer);
    if unsafe {
        UpdateProcThreadAttribute(
            attributes.0.as_mut_ptr().cast(),
            0,
            PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES as usize,
            (capabilities as *const SECURITY_CAPABILITIES).cast(),
            std::mem::size_of::<SECURITY_CAPABILITIES>(),
            null_mut(),
            null(),
        )
    } == 0
    {
        return Err(last_error(
            "UpdateProcThreadAttribute",
            "security capabilities",
        ));
    }
    Ok(attributes)
}

/// Starts `command`, in the AppContainer `security` describes when given,
/// sharing this process's console and standard handles, inside a job that
/// kills it (and everything it starts) when this process ends; waits for it
/// and returns its exit code.
fn spawn_and_wait(
    security: Option<&SECURITY_CAPABILITIES>,
    command: &[String],
) -> Result<i32, String> {
    let job = Handle(unsafe { CreateJobObjectW(null(), null()) });
    if job.0.is_null() {
        return Err(last_error("CreateJobObjectW", "kill-on-close job"));
    }
    let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    if unsafe {
        SetInformationJobObject(
            job.0,
            JobObjectExtendedLimitInformation,
            addr_of!(limits).cast(),
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    } == 0
    {
        return Err(last_error("SetInformationJobObject", "kill on job close"));
    }
    let attributes = security.map(container_attributes).transpose()?;

    let mut startup: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    startup.StartupInfo.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES | STARTF_USESHOWWINDOW;
    startup.StartupInfo.wShowWindow = SW_HIDE;
    let mut flags = CREATE_SUSPENDED;
    if let Some(attributes) = &attributes {
        startup.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
        startup.lpAttributeList = attributes.0.as_ptr() as *mut c_void;
        flags |= EXTENDED_STARTUPINFO_PRESENT;
    }
    for (kind, slot, label) in [
        (
            STD_INPUT_HANDLE,
            &mut startup.StartupInfo.hStdInput,
            "stdin",
        ),
        (
            STD_OUTPUT_HANDLE,
            &mut startup.StartupInfo.hStdOutput,
            "stdout",
        ),
        (
            STD_ERROR_HANDLE,
            &mut startup.StartupInfo.hStdError,
            "stderr",
        ),
    ] {
        let handle = unsafe { GetStdHandle(kind) };
        if unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) } == 0 {
            return Err(last_error("SetHandleInformation", label));
        }
        *slot = handle;
    }

    let line = command
        .iter()
        .map(|argument| quote(argument))
        .collect::<Vec<_>>()
        .join(" ");
    let mut line = wide(&line);
    let mut info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe {
        CreateProcessW(
            null(),
            line.as_mut_ptr(),
            null(),
            null(),
            1,
            flags,
            null(),
            null(),
            addr_of!(startup).cast(),
            &mut info,
        )
    } == 0
    {
        return Err(last_error("CreateProcessW", &command[0]));
    }
    drop(attributes);
    let process = Handle(info.hProcess);
    let thread = Handle(info.hThread);
    if unsafe { AssignProcessToJobObject(job.0, process.0) } == 0 {
        let error = last_error("AssignProcessToJobObject", &command[0]);
        unsafe { TerminateProcess(process.0, 1) };
        return Err(error);
    }
    if unsafe { ResumeThread(thread.0) } == u32::MAX {
        return Err(last_error("ResumeThread", &command[0]));
    }
    drop(thread);
    if unsafe { WaitForSingleObject(process.0, INFINITE) } != WAIT_OBJECT_0 {
        return Err(last_error("WaitForSingleObject", &command[0]));
    }
    let mut code = 0u32;
    if unsafe { GetExitCodeProcess(process.0, &mut code) } == 0 {
        return Err(last_error("GetExitCodeProcess", &command[0]));
    }
    Ok(code as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_are_quoted_for_command_line_to_argv() {
        assert_eq!(quote("plain"), "plain");
        assert_eq!(quote(""), "\"\"");
        assert_eq!(quote("a b"), "\"a b\"");
        assert_eq!(quote("say \"hi\""), "\"say \\\"hi\\\"\"");
        assert_eq!(quote("C:\\dir with space\\"), "\"C:\\dir with space\\\\\"");
    }
}
