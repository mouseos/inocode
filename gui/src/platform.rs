//! What the operating system does for the window: opening an address, the clipboard, the file
//! dialogs and the folders for the GUI's own files. On Android there are no other programs to
//! start and no file dialogs, and the files are in the app's private folder.

use std::path::PathBuf;

/// The window runs on a phone or a tablet.
pub(crate) const PHONE: bool = cfg!(target_os = "android");

/// The person's home folder; on Android the app's private folder.
pub(crate) fn home() -> PathBuf {
    #[cfg(target_os = "android")]
    return android::folder();
    #[cfg(not(target_os = "android"))]
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .unwrap_or_default()
        .into()
}

/// The folder of the GUI's own settings (`INOCODE_DESKTOP_DATA` names another one).
pub(crate) fn data_dir() -> PathBuf {
    if let Some(p) = std::env::var_os("INOCODE_DESKTOP_DATA") {
        return PathBuf::from(p);
    }
    #[cfg(target_os = "android")]
    return android::folder().join("inocode-desktop");
    #[cfg(not(target_os = "android"))]
    {
        if crate::home::separate() {
            return crate::client::home().join("desktop");
        }
        if let Some(p) = std::env::var_os("LOCALAPPDATA") {
            return PathBuf::from(p).join("inocode-desktop");
        }
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default();
        home.join(".local").join("share").join("inocode-desktop")
    }
}

/// Opens an address, a file or a folder with the program the system has for it.
pub(crate) fn open(target: &str) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", target])
            .creation_flags(0x0800_0000)
            .spawn();
    }
    #[cfg(target_os = "android")]
    if let Err(e) = android::view(target) {
        // Without the address: that of a sign-in is private.
        eprintln!("cannot open a link: {e}");
    }
    #[cfg(not(any(windows, target_os = "android")))]
    {
        let _ = std::process::Command::new("xdg-open").arg(target).spawn();
    }
}

pub(crate) fn copy_text(text: impl Into<String>) -> Result<(), String> {
    #[cfg(not(target_os = "android"))]
    return arboard::Clipboard::new()
        .and_then(|mut c| c.set_text(text.into()))
        .map_err(|e| e.to_string());
    #[cfg(target_os = "android")]
    android::clipboard(|platform, which| platform.set_clipboard_text(&text.into(), which))
}

pub(crate) fn clipboard_text() -> Option<String> {
    #[cfg(not(target_os = "android"))]
    return arboard::Clipboard::new().ok()?.get_text().ok();
    #[cfg(target_os = "android")]
    android::clipboard(|platform, which| platform.clipboard_text(which)).ok()?
}

/// The picture on the clipboard: width, height and RGBA bytes.
pub(crate) fn clipboard_picture() -> Option<(u32, u32, Vec<u8>)> {
    #[cfg(not(target_os = "android"))]
    {
        let picture = arboard::Clipboard::new().ok()?.get_image().ok()?;
        Some((
            picture.width as u32,
            picture.height as u32,
            picture.bytes.into_owned(),
        ))
    }
    #[cfg(target_os = "android")]
    None
}

/// The files chosen in the system's dialog; none on Android.
pub(crate) fn pick_files(title: &str) -> Vec<PathBuf> {
    #[cfg(not(target_os = "android"))]
    return rfd::FileDialog::new()
        .set_title(title)
        .pick_files()
        .unwrap_or_default();
    #[cfg(target_os = "android")]
    {
        let _ = title;
        Vec::new()
    }
}

pub(crate) fn pick_folder(title: &str) -> Option<PathBuf> {
    #[cfg(not(target_os = "android"))]
    return rfd::FileDialog::new().set_title(title).pick_folder();
    #[cfg(target_os = "android")]
    {
        let _ = title;
        None
    }
}

/// Where to save a file named `name`; `kind` is the name and the extension the dialog filters by.
pub(crate) fn pick_save(
    title: Option<&str>,
    name: &str,
    kind: Option<(&str, &str)>,
) -> Option<PathBuf> {
    #[cfg(not(target_os = "android"))]
    {
        let mut dialog = rfd::FileDialog::new().set_file_name(name);
        if let Some(title) = title {
            dialog = dialog.set_title(title);
        }
        if let Some((label, extension)) = kind {
            dialog = dialog.add_filter(label, &[extension]);
        }
        dialog.save_file()
    }
    #[cfg(target_os = "android")]
    {
        let _ = (title, name, kind);
        None
    }
}

/// What the person gives the app in the phone's settings.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Given {
    /// The files of the phone.
    Files,
    /// The screens of other apps.
    Screen,
    /// Showing notifications.
    Notices,
}

#[cfg(not(target_os = "android"))]
pub(crate) fn has(_: Given) -> bool {
    false
}

#[cfg(not(target_os = "android"))]
pub(crate) fn asks(_: Given) -> Result<(), String> {
    Ok(())
}

#[cfg(not(target_os = "android"))]
pub(crate) fn ask_notices() -> Result<(), String> {
    Ok(())
}

#[cfg(target_os = "android")]
pub(crate) use android::{
    address, ask_notices, asks, has, install_back, server, start, utc_offset_minutes,
};

#[cfg(target_os = "android")]
mod android {
    use super::Given;
    use crate::AppWindow;
    use i_slint_core::platform::{Clipboard, Platform, PlatformError};
    use i_slint_core::window::WindowInner;
    use jni::objects::{JClass, JObject, JString, JValue};
    use jni::strings::JNIStr;
    use jni::{jni_sig, jni_str, Env, JavaVM};
    use slint::android::AndroidApp;
    use slint::ComponentHandle;
    use std::path::PathBuf;
    use std::sync::OnceLock;

    static APP: OnceLock<AndroidApp> = OnceLock::new();

    pub(crate) fn start(app: &AndroidApp) {
        let _ = APP.set(app.clone());
        // The system's own temporary folder is closed to apps.
        let temporary = folder().join("tmp");
        let _ = std::fs::create_dir_all(&temporary);
        std::env::set_var("TMPDIR", temporary);
    }

    pub(super) fn folder() -> PathBuf {
        APP.get()
            .and_then(AndroidApp::internal_data_path)
            .unwrap_or_default()
    }

    /// Runs `work` with the activity, on this thread.
    fn with_activity<R>(
        work: impl FnOnce(&mut Env<'_>, &JObject<'_>) -> jni::errors::Result<R>,
    ) -> Result<R, String> {
        let app = APP.get().ok_or("no activity")?;
        // SAFETY: android-activity gives the process's Java VM and the activity it keeps alive.
        let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
        vm.attach_current_thread(|env| {
            let activity = app.activity_as_ptr().cast();
            let activity = unsafe { env.as_cast_raw::<jni::refs::Global<JObject>>(&activity)? };
            let done = work(env, activity.as_ref());
            if done.is_err() {
                env.exception_clear();
            }
            done
        })
        .map_err(|e: jni::errors::Error| e.to_string())
    }

    /// The app's class `Phone`. A thread that Java did not start finds only the system's classes by
    /// name, so the activity's class loader is asked.
    fn phone<'a>(env: &mut Env<'a>, activity: &JObject<'_>) -> jni::errors::Result<JClass<'a>> {
        let loader = env
            .call_method(
                activity,
                jni_str!("getClassLoader"),
                jni_sig!("()Ljava/lang/ClassLoader;"),
                &[],
            )?
            .l()?;
        let name = env.new_string("io.github.mouseos.inocode.Phone")?;
        let class = env
            .call_method(
                &loader,
                jni_str!("loadClass"),
                jni_sig!("(Ljava/lang/String;)Ljava/lang/Class;"),
                &[JValue::Object(&name)],
            )?
            .l()?;
        env.cast_local::<JClass>(class)
    }

    /// Hands `action` ("start", "restart" or "stop") to the service that runs the server here.
    pub(crate) fn server(action: &str) -> Result<(), String> {
        with_activity(|env, activity| {
            let class = phone(env, activity)?;
            let action = env.new_string(action)?;
            env.call_static_method(
                &class,
                jni_str!("server"),
                jni_sig!("(Landroid/app/Activity;Ljava/lang/String;)V"),
                &[JValue::Object(activity), JValue::Object(&action)],
            )?;
            Ok(())
        })
    }

    /// The phone's address in its tailnet; empty without one.
    pub(crate) fn address() -> Result<String, String> {
        with_activity(|env, activity| {
            let class = phone(env, activity)?;
            let found = env
                .call_static_method(
                    &class,
                    jni_str!("address"),
                    jni_sig!("()Ljava/lang/String;"),
                    &[],
                )?
                .l()?;
            env.cast_local::<JString>(found)?.try_to_string(env)
        })
    }

    /// Whether the person gave the app `what`.
    pub(crate) fn has(what: Given) -> bool {
        with_activity(|env, activity| {
            let class = phone(env, activity)?;
            let name = match what {
                Given::Files => jni_str!("files"),
                Given::Screen => jni_str!("screen"),
                Given::Notices => jni_str!("notices"),
            };
            env.call_static_method(
                &class,
                name,
                jni_sig!("(Landroid/app/Activity;)Z"),
                &[JValue::Object(activity)],
            )?
            .z()
        })
        .unwrap_or(false)
    }

    /// Opens the page of the phone's settings where the person gives `what` or takes it back.
    pub(crate) fn asks(what: Given) -> Result<(), String> {
        tell(match what {
            Given::Files => jni_str!("askFiles"),
            Given::Screen => jni_str!("askScreen"),
            Given::Notices => jni_str!("openNotices"),
        })
    }

    /// The system's question whether the app may show notifications.
    pub(crate) fn ask_notices() -> Result<(), String> {
        tell(jni_str!("askNotices"))
    }

    fn tell(name: &'static JNIStr) -> Result<(), String> {
        with_activity(|env, activity| {
            let class = phone(env, activity)?;
            env.call_static_method(
                &class,
                name,
                jni_sig!("(Landroid/app/Activity;)V"),
                &[JValue::Object(activity)],
            )?;
            Ok(())
        })
    }

    /// Starts the app the person has for `address` (`Intent.ACTION_VIEW`).
    pub(super) fn view(address: &str) -> Result<(), String> {
        with_activity(|env, activity| {
            let address = env.new_string(address)?;
            let uri = env
                .call_static_method(
                    jni_str!("android/net/Uri"),
                    jni_str!("parse"),
                    jni_sig!("(Ljava/lang/String;)Landroid/net/Uri;"),
                    &[JValue::Object(&address)],
                )?
                .l()?;
            let action = env.new_string("android.intent.action.VIEW")?;
            let intent = env.new_object(
                jni_str!("android/content/Intent"),
                jni_sig!("(Ljava/lang/String;Landroid/net/Uri;)V"),
                &[JValue::Object(&action), JValue::Object(&uri)],
            )?;
            env.call_method(
                activity,
                jni_str!("startActivity"),
                jni_sig!("(Landroid/content/Intent;)V"),
                &[JValue::Object(&intent)],
            )?;
            Ok(())
        })
    }

    /// Slint's Android backend holds the ClipboardManager.
    pub(super) fn clipboard<R>(
        use_it: impl FnOnce(&dyn Platform, Clipboard) -> R,
    ) -> Result<R, String> {
        i_slint_core::with_global_context(
            || Err(PlatformError::NoPlatform),
            |context| use_it(context.platform(), Clipboard::DefaultClipboard),
        )
        .map_err(|e| e.to_string())
    }

    /// The back button closes what is on top, and leaves the app when nothing is left to close.
    pub(crate) fn install_back(app: &AppWindow) {
        let weak = app.as_weak();
        i_slint_backend_android_activity::set_back_handler(move || {
            let Some(app) = weak.upgrade() else {
                return false;
            };
            let window = WindowInner::from_pub(app.window());
            if !window.active_popups().is_empty() {
                window.close_top_popup();
                return true;
            }
            app.invoke_step_back()
        });
    }

    /// Minutes east of UTC of the phone's time zone now.
    pub(crate) fn utc_offset_minutes() -> i64 {
        // SAFETY: localtime_r reads the time and fills `parts`; both are valid for the call.
        let mut parts: libc::tm = unsafe { std::mem::zeroed() };
        let now = unsafe { libc::time(std::ptr::null_mut()) };
        if unsafe { libc::localtime_r(&now, &mut parts) }.is_null() {
            return 0;
        }
        parts.tm_gmtoff as i64 / 60
    }
}
