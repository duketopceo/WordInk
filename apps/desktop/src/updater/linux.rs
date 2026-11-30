//! Linux installs: the user-local version layout (`install-release.sh`),
//! a writable AppImage, or package-managed paths. Direct layouts download
//! release artifacts only after the signed `SHA256SUMS` authenticates them.

use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use color_eyre::eyre::{Result, WrapErr, bail};
use fs2::FileExt;

use super::Method;
use super::protocol::is_version_name;

#[cfg(target_arch = "x86_64")]
pub const TARGET: &str = "linux-x64";
#[cfg(target_arch = "aarch64")]
pub const TARGET: &str = "linux-arm64";
pub const DOWNLOAD_TARGET: &str = TARGET;

const EXEC: &str = "wordink";
const APP_BACKUP_SUFFIX: &str = "wordink-appimage-old";

#[derive(Clone, Debug)]
enum InstallLayout {
    Versioned { support: PathBuf },
    AppImage { destination: PathBuf },
}

/// The activated update.
#[derive(Clone, Debug)]
pub enum Staged {
    Versioned(PathBuf),
    AppImage { destination: PathBuf, staged: PathBuf },
}

fn appimage_path() -> Option<PathBuf> {
    std::env::var_os("APPIMAGE").and_then(|path| {
        let path = PathBuf::from(path);
        path.is_file().then_some(path)
    })
}

pub fn running_appimage() -> bool {
    appimage_path().is_some()
}

fn writable(path: &Path) -> bool {
    CString::new(path.as_os_str().as_bytes())
        .is_ok_and(|path| unsafe { libc::access(path.as_ptr(), libc::W_OK) } == 0)
}

fn layout() -> Option<InstallLayout> {
    if let Some(destination) = appimage_path() {
        let parent = destination.parent()?;
        if writable(parent) && writable(&destination) {
            return Some(InstallLayout::AppImage { destination });
        }
        return None;
    }
    let user = unsafe { libc::geteuid() };
    if user == 0 {
        return None;
    }
    let executable = std::env::current_exe().ok()?.canonicalize().ok()?;
    let (support, version_dir) = installed_layout(&executable, user)?;
    let _ = version_dir;
    Some(InstallLayout::Versioned { support })
}

/// Only Windows explains beside Download update why it can't update itself.
pub fn blocked() -> Option<&'static str> {
    None
}

pub fn method() -> Method {
    if let Some(destination) = appimage_path() {
        let writable_appimage = destination
            .parent()
            .is_some_and(|parent| writable(parent) && writable(&destination));
        return if writable_appimage {
            Method::Direct {
                channel: super::build_channel().name().into(),
            }
        } else {
            Method::DownloadOnly
        };
    }
    let user = unsafe { libc::geteuid() };
    let Ok(executable) = std::env::current_exe().and_then(|path| path.canonicalize()) else {
        return Method::Unknown;
    };
    if let Some((support, version_dir)) = installed_layout(&executable, user) {
        if version_dir.join("source-build").exists() {
            return Method::Source;
        }
        return match super::receipt_channel(&support) {
            Some(channel) => Method::Direct { channel },
            None => Method::Unknown,
        };
    }
    if executable.starts_with("/nix/store") {
        return Method::Package("nix");
    }
    if fs::metadata(&executable).is_ok_and(|metadata| metadata.uid() != user)
        && let Some((_, _, kind)) = PACKAGES.iter().find(|(manager, arguments, _)| {
            Command::new(manager)
                .args(*arguments)
                .arg(&executable)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
        })
    {
        return Method::Package(kind);
    }
    Method::Unknown
}

/// The manifest target holding the obsolete per-file Linux signature.
pub fn signature_target() -> String {
    format!("{TARGET}-sig")
}

/// Per-file signatures are legacy; release authenticity uses `SHA256SUMS`.
pub fn verify_signature(_sha256: &str, _signature: &[u8]) -> Result<()> {
    Ok(())
}

/// The release service's distribution kinds for this architecture's `.deb`
/// and `.rpm` packages: their update commands download this architecture's
/// package.
#[cfg(target_arch = "x86_64")]
const PACKAGES: [(&str, &[&str], &str); 3] = [
    ("pacman", &["-Qqo"], "aur"),
    ("dpkg-query", &["-S"], "deb-x64"),
    ("rpm", &["-qf"], "rpm-x64"),
];
#[cfg(target_arch = "aarch64")]
const PACKAGES: [(&str, &[&str], &str); 3] = [
    ("pacman", &["-Qqo"], "aur"),
    ("dpkg-query", &["-S"], "deb-arm64"),
    ("rpm", &["-qf"], "rpm-arm64"),
];

pub fn updates_disabled_by_policy() -> bool {
    false
}

pub fn running_sha256() -> Option<String> {
    crate::transcription::models::sha256_hex(&std::env::current_exe().ok()?, None).ok()
}

fn installed_layout(executable: &Path, user: u32) -> Option<(PathBuf, PathBuf)> {
    if user == 0 {
        return None;
    }
    let support = crate::app_paths::linux_install_dir()
        .ok()?
        .canonicalize()
        .ok()?;
    let versions = support.join("versions").canonicalize().ok()?;
    let parent = executable.parent()?;
    (executable.starts_with(&versions)
        && [support.as_path(), versions.as_path(), parent]
            .into_iter()
            .all(|path| safe_owned_directory(path, user)))
    .then(|| (support.clone(), parent.to_path_buf()))
}

fn safe_owned_directory(path: &Path, user: u32) -> bool {
    fs::metadata(path).is_ok_and(|metadata| metadata.uid() == user && metadata.mode() & 0o022 == 0)
}

pub fn stage(file: &Path, version: &str) -> Result<Staged> {
    validate_executable(file, version)?;
    match layout().ok_or_else(|| color_eyre::eyre::eyre!("this Linux install cannot update itself"))?
    {
        InstallLayout::Versioned { support } => stage_versioned(&support, file, version),
        InstallLayout::AppImage { destination } => stage_appimage(file, &destination),
    }
}

fn stage_versioned(support: &Path, file: &Path, version: &str) -> Result<Staged> {
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(support.join("updates").join("update.lock"))?;
    lock.try_lock_exclusive()
        .wrap_err("another Linux update is already in progress")?;
    let staging = support.join("updates").join(format!("{EXEC}.staging"));
    let _ = fs::remove_file(&staging);
    fs::copy(file, &staging)?;
    let executable = activate(support, version, &staging).inspect_err(|_| {
        let _ = fs::remove_file(&staging);
    })?;
    Ok(Staged::Versioned(executable))
}

fn stage_appimage(file: &Path, destination: &Path) -> Result<Staged> {
    let staging = destination.with_extension("AppImage.partial");
    let _ = fs::remove_file(&staging);
    fs::copy(file, &staging)?;
    fs::set_permissions(&staging, fs::Permissions::from_mode(0o755))?;
    Ok(Staged::AppImage {
        destination: destination.to_path_buf(),
        staged: staging,
    })
}

pub fn restart_into(staged: &Staged) -> Result<()> {
    match staged {
        Staged::Versioned(path) => {
            if !path.is_file() {
                bail!("the prepared WordInk update is no longer installed");
            }
            crate::linux::service::schedule_restart()
        }
        Staged::AppImage { destination, staged } => {
            let script = format!(
                "while kill -0 \"$WORDINK_PID\" 2>/dev/null; do sleep 0.2; done; \
                 backup=\"$WORDINK_DEST.{APP_BACKUP_SUFFIX}\"; \
                 rm -f \"$backup\"; \
                 if [ -f \"$WORDINK_DEST\" ]; then mv -f \"$WORDINK_DEST\" \"$backup\"; fi; \
                 if ! mv -f \"$WORDINK_STAGED\" \"$WORDINK_DEST\"; then \
                   if [ -f \"$backup\" ]; then mv -f \"$backup\" \"$WORDINK_DEST\"; fi; exit 1; fi; \
                 chmod 755 \"$WORDINK_DEST\" || exit 1; \
                 if ! \"$WORDINK_DEST\" --version >/dev/null 2>&1; then \
                   rm -f \"$WORDINK_DEST\"; if [ -f \"$backup\" ]; then mv -f \"$backup\" \"$WORDINK_DEST\"; fi; exit 1; fi; \
                 exec \"$WORDINK_DEST\" app"
            );
            Command::new("/bin/sh")
                .arg("-c")
                .arg(&script)
                .env("WORDINK_DEST", destination)
                .env("WORDINK_STAGED", staged)
                .env("WORDINK_PID", std::process::id().to_string())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .wrap_err("could not schedule the updated AppImage")?;
            Ok(())
        }
    }
}

/// Drops a successful AppImage swap's backup; removes abandoned partial files.
pub fn finish_on_launch() {
    let Some(destination) = appimage_path() else {
        return;
    };
    let backup = PathBuf::from(format!("{}.{APP_BACKUP_SUFFIX}", destination.display()));
    let _ = fs::remove_file(backup);
    if let Some(parent) = destination.parent() {
        let Ok(entries) = fs::read_dir(parent) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if name.ends_with(".AppImage.partial") {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

fn validate_executable(path: &Path, version: &str) -> Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    let output = Command::new(path)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .wrap_err("could not start the downloaded Linux update")?;
    if !output.status.success()
        || String::from_utf8_lossy(&output.stdout)
            .split_whitespace()
            .last()
            != Some(version)
    {
        bail!("the downloaded Linux update reports the wrong version");
    }
    Ok(())
}

fn activate(support: &Path, version: &str, staging: &Path) -> Result<PathBuf> {
    let versions = support.join("versions");
    let version_dir = versions.join(version);
    fs::create_dir_all(&version_dir)?;
    fs::set_permissions(&versions, fs::Permissions::from_mode(0o700))?;
    fs::set_permissions(&version_dir, fs::Permissions::from_mode(0o700))?;
    let executable = version_dir.join(EXEC);
    let staged = version_dir.join(format!(".{EXEC}.partial"));
    let _ = fs::remove_file(&staged);
    fs::rename(staging, &staged)?;
    fs::set_permissions(&staged, fs::Permissions::from_mode(0o755))?;
    OpenOptions::new().read(true).open(&staged)?.sync_all()?;
    fs::rename(&staged, &executable)?;
    File::open(&version_dir)?.sync_all()?;

    let current = support.join("current");
    let previous = fs::read_link(&current)
        .ok()
        .and_then(|path| path.file_name().map(|name| name.to_owned()));
    let next = support.join(".current.partial");
    let _ = fs::remove_file(&next);
    symlink(Path::new("versions").join(version), &next)?;
    fs::rename(&next, &current)?;
    File::open(support)?.sync_all()?;
    for entry in fs::read_dir(&versions)? {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_str() != Some(version)
            && name.to_str() != Some(crate::VERSION)
            && previous.as_ref() != Some(&name)
            && name.to_str().is_some_and(is_version_name)
            && let Err(error) = fs::remove_dir_all(entry.path())
        {
            tracing::warn!(%error, path = %entry.path().display(), "could not prune an old WordInk version");
        }
    }
    Ok(current.join(EXEC))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn activation_switches_current_without_removing_the_old_version() {
        let root = std::env::temp_dir().join(format!("wordink-linux-activate-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("versions/1.0.0")).unwrap();
        fs::write(root.join("versions/1.0.0/wordink"), b"old").unwrap();
        fs::create_dir_all(root.join("versions/0.9.0")).unwrap();
        fs::write(root.join("versions/0.9.0/wordink"), b"older").unwrap();
        symlink("versions/1.0.0", root.join("current")).unwrap();
        let staging = root.join("wordink.staging");
        fs::write(&staging, b"new").unwrap();

        let executable = activate(&root, "1.1.0", &staging).unwrap();

        assert_eq!(fs::read(&executable).unwrap(), b"new");
        assert_eq!(fs::read(root.join("versions/1.0.0/wordink")).unwrap(), b"old");
        assert!(!root.join("versions/0.9.0").exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn replacing_a_staged_update_keeps_the_running_version() {
        let root = std::env::temp_dir().join(format!("wordink-linux-restage-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let running = root.join("versions").join(crate::VERSION);
        fs::create_dir_all(&running).unwrap();
        fs::write(running.join("wordink"), b"running").unwrap();
        symlink(
            Path::new("versions").join(crate::VERSION),
            root.join("current"),
        )
        .unwrap();
        for (version, bytes) in [("1.1.0", b"first"), ("1.2.0", b"newer")] {
            let staging = root.join("wordink.staging");
            fs::write(&staging, bytes).unwrap();
            activate(&root, version, &staging).unwrap();
        }
        assert_eq!(fs::read(root.join("current/wordink")).unwrap(), b"newer");
        assert_eq!(fs::read(running.join("wordink")).unwrap(), b"running");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn writable_appimage_paths_are_direct_installs() {
        let root =
            std::env::temp_dir().join(format!("wordink-linux-appimage-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let appimage = root.join("WordInk.AppImage");
        fs::write(&appimage, b"#!/bin/sh\n").unwrap();
        assert!(writable(&root));
        assert!(writable(&appimage));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn activate_touches_only_versions_not_user_data() {
        let root = std::env::temp_dir().join(format!("wordink-linux-paths-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let install = root.join("wordink");
        let data = root.join("hex");
        fs::create_dir_all(&data).unwrap();
        fs::write(data.join("settings.json"), b"{}").unwrap();
        fs::create_dir_all(data.join("models")).unwrap();
        fs::create_dir_all(install.join("versions/1.0.0")).unwrap();
        fs::write(install.join("versions/1.0.0/wordink"), b"old").unwrap();
        symlink("versions/1.0.0", install.join("current")).unwrap();
        let staging = install.join("wordink.staging");
        fs::write(&staging, b"new").unwrap();
        activate(&install, "1.1.0", &staging).unwrap();
        assert!(data.join("settings.json").exists());
        assert!(data.join("models").is_dir());
        assert!(!install.join("versions").join("1.1.0").join("settings.json").exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn the_compiled_release_key_matches_packaging() {
        let pem = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("packaging/linux/wordink-signing.pub"),
        )
        .unwrap();
        let mut der = vec![
            0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
        ];
        der.extend_from_slice(&super::super::wordink_release::RELEASE_KEY);
        const ALPHABET: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut encoded = String::new();
        for chunk in der.chunks(3) {
            let bits = chunk.iter().enumerate().fold(0u32, |bits, (index, byte)| {
                bits | u32::from(*byte) << (16 - 8 * index)
            });
            for index in 0..4 {
                encoded.push(if index <= chunk.len() {
                    char::from(ALPHABET[(bits >> (18 - 6 * index) & 63) as usize])
                } else {
                    '='
                });
            }
        }
        assert!(pem.lines().any(|line| line == encoded), "{encoded}");
    }
}