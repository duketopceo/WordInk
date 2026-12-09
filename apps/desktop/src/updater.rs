//! Hex's in-app updater on every OS, a client of the Anomaly release service
//! (`docs/plans/release-service.md`). One worker polls the channel's manifest
//! 10 seconds after launch, then hourly or on "Check for updates", decides with the
//! protocol's client rules, and for a direct install downloads the target,
//! checks its size, SHA-256, and OS code signature, and stages it until the
//! user restarts. Checks continue while an update is staged, so a newer
//! release replaces it, and Restart to update checks once more before it
//! switches over. Versions are display text and never compared: whenever the
//! channel's current release is not the running build (its target SHA-256,
//! else its exact version), Hex takes it, and switching channels does so
//! after the user confirms. Package-managed installs only learn the command to run;
//! source builds, test builds, and installs whose administrator set
//! `DisableUpdates` never check. Manifests are not signed: HTTPS, the
//! manifest's SHA-256, and the release's Ed25519-signed `SHA256SUMS` are the
//! integrity checks.

#[cfg(any(target_os = "linux", target_os = "windows"))]
pub mod legacy;
pub(crate) mod notes;
#[cfg_attr(target_os = "linux", path = "updater/linux.rs")]
#[cfg_attr(target_os = "macos", path = "updater/macos.rs")]
#[cfg_attr(target_os = "windows", path = "updater/windows.rs")]
mod platform;
pub mod protocol;
mod transport;
mod wordink_release;
#[cfg(target_os = "windows")]
mod wordink_windows;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use color_eyre::eyre::{Result, WrapErr, eyre};

use crate::app_settings::{AppSettings, UpdateChannel};
use crate::desktop::host::{DesktopAction, DesktopUpdateStatus, UpdateNotes};
use protocol::{Decision, Install};

use platform::Staged;
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub use platform::finish_on_launch;

const APP: &str = "hex";
const ARTIFACT: &str = "desktop";
/// WordInk's GitHub Releases page: where "download" links point, and the
/// fallback for a download-only install whose release names no file.
pub(crate) const RELEASES_URL: &str = "https://github.com/duketopceo/WordInk/releases";
/// The stable manifest, a schema-1 release asset (`stable.json`) of the
/// newest `desktop-v*` GitHub Release. Its targets name that release's assets
/// by absolute `github.com` URLs, the manifest's own host, which
/// `protocol::resolve_url` requires; GitHub then redirects the download to
/// `objects.githubusercontent.com`, and the transport follows HTTPS redirects.
/// `HEX_RELEASE_BASE_URL` (HTTPS) points a build at a fixture service that
/// serves every channel.
const STABLE_MANIFEST_URL: &str =
    "https://github.com/duketopceo/WordInk/releases/latest/download/stable.json";
/// The Dev channel's manifest (`dev.json`), an asset of the rolling
/// `desktop-dev` prerelease. Release candidates and final releases both
/// refresh it, so Dev never lags stable.
const DEV_MANIFEST_URL: &str =
    "https://github.com/duketopceo/WordInk/releases/download/desktop-dev/dev.json";
const STARTUP_DELAY: Duration = Duration::from_secs(10);
const CHECK_INTERVAL: Duration = Duration::from_secs(60 * 60);
/// Dev builds land on every push to dev, so the Dev channel checks often.
const DEV_CHECK_INTERVAL: Duration = Duration::from_secs(10 * 60);
/// Opening or focusing the window checks the Dev channel at most this often.
const FOCUS_CHECK_GAP: Duration = Duration::from_secs(60);
/// Failed checks back off, but never past hourly: the release service counts
/// a running install from at least one check an hour.
const MAX_BACKOFF: Duration = CHECK_INTERVAL;
/// The manifest fetch of an ordinary check.
const MANIFEST_TIMEOUT: Duration = Duration::from_secs(60);
/// The final check behind Restart to update: an unreachable service must
/// not hold the restart for long.
const RESTART_MANIFEST_TIMEOUT: Duration = Duration::from_secs(15);

/// How this install receives updates, which decides what the updater does.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Method {
    /// Our installer's receipt (or, on macOS, a writable `Hex.app`): Hex
    /// downloads and stages updates itself on this channel.
    Direct { channel: String },
    /// WordInk's per-user Windows Setup install, updated from signed release checksums.
    #[cfg(target_os = "windows")]
    WindowsSetup,
    /// A direct install Hex cannot replace (macOS: a read-only or translocated
    /// location); updates link to the download.
    DownloadOnly,
    /// A package manager (`aur`, `deb-x64`, `rpm-arm64`, `nix`, `brew`, …) updates
    /// it; Hex shows its command once it serves a newer version.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Package(&'static str),
    /// Built from a checkout, which updates it.
    Source,
    /// Anything else, such as a downloaded executable run in place.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    Unknown,
}

impl Method {
    fn distribution(&self) -> &str {
        match self {
            Self::Direct { .. } | Self::DownloadOnly => "direct",
            #[cfg(target_os = "windows")]
            Self::WindowsSetup => "direct",
            Self::Package(kind) => kind,
            Self::Source | Self::Unknown => "unknown",
        }
    }

    fn channel(&self) -> &str {
        match self {
            Self::Direct { channel } => channel,
            #[cfg(target_os = "windows")]
            Self::WindowsSetup => "stable",
            _ => "stable",
        }
    }
}

/// Why this build never checks for updates, if it doesn't. A local build
/// (`HEX_LOCAL_BUILD=1`, made from a checkout) is a source build: its
/// checkout updates it, never a release.
fn disabled_status(
    test_build: bool,
    local_build: bool,
    managed: impl FnOnce() -> bool,
    method: &Method,
) -> Option<DesktopUpdateStatus> {
    if test_build {
        Some(DesktopUpdateStatus::Unavailable)
    } else if local_build || *method == Method::Source {
        Some(DesktopUpdateStatus::SourceBuild)
    } else if managed() {
        Some(DesktopUpdateStatus::Managed)
    } else {
        None
    }
}

/// Install layouts that can replace themselves in place keep their method;
/// others fall back to a release download link.
fn update_method(method: Method) -> Method {
    match method {
        Method::Source => method,
        Method::Direct { .. } => method,
        #[cfg(target_os = "windows")]
        Method::WindowsSetup => method,
        Method::Package(_) => method,
        Method::DownloadOnly => method,
        Method::Unknown => method,
    }
}

fn detected_method() -> Method {
    #[cfg(target_os = "windows")]
    let raw = if wordink_windows::is_managed_install() {
        Method::WindowsSetup
    } else {
        platform::method()
    };
    #[cfg(not(target_os = "windows"))]
    let raw = platform::method();
    update_method(raw)
}

/// The channel the Release workflow published this build on, stamped at
/// build time beside its version (`HEX_BUILD_CHANNEL`).
const BUILD_CHANNEL: Option<&str> = option_env!("HEX_BUILD_CHANNEL");

/// The channel this build belongs to: the one it was published on, else
/// (builds from before the stamp) `dev` for a dev version, else the
/// install's own channel. Package managers follow `stable`.
fn home_channel(method: &Method, built: Option<&str>, version: &str) -> String {
    if matches!(method, Method::Package(_)) {
        return method.channel().into();
    }
    match built.filter(|channel| ["stable", "beta", "dev"].contains(channel)) {
        Some(channel) => channel.into(),
        None if is_dev_version(version) => UpdateChannel::Dev.name().into(),
        None => method.channel().into(),
    }
}

/// The channel to check: the `updates.channel` setting, else the build's
/// own. Package managers follow `stable`. A setting other than the build's
/// channel makes the decision a switch, which waits for the user.
fn channel(method: &Method, setting: Option<UpdateChannel>, home: &str) -> String {
    match setting {
        Some(channel) if !matches!(method, Method::Package(_)) => channel.name().into(),
        _ => home.into(),
    }
}

/// The update channel this install follows and how it was installed, in
/// words, for the diagnostics summary. Reads the install, never the network.
pub fn install_summary() -> (String, String) {
    let method = detected_method();
    let home = home_channel(&method, BUILD_CHANNEL, crate::VERSION);
    let channel = channel(&method, AppSettings::saved_update_channel(), &home);
    let install = match &method {
        Method::Direct { .. } => "direct".to_owned(),
        #[cfg(target_os = "windows")]
        Method::WindowsSetup => "direct (signed update)".to_owned(),
        Method::DownloadOnly => "direct (download only)".to_owned(),
        Method::Package(kind) => (*kind).to_owned(),
        Method::Source => "source build".to_owned(),
        Method::Unknown => "unknown (run in place)".to_owned(),
    };
    (channel, install)
}

/// Dev builds are `0.0.0-dev-<run>` (`X.Y.Z-dev.N` before 2026-10-27).
fn is_dev_version(version: &str) -> bool {
    version.contains("-dev")
}

/// Whether `target` is an older version than `running`. Only the switch
/// confirmation asks; the protocol itself never orders versions. A version
/// this cannot read is never called older.
fn is_older(target: &str, running: &str) -> bool {
    fn parse(version: &str) -> Option<([u64; 3], Vec<&str>)> {
        let version = version.split('+').next()?;
        let (core, pre) = match version.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (version, None),
        };
        let mut numbers = core.split('.').map(|part| part.parse::<u64>().ok());
        let core = [numbers.next()??, numbers.next()??, numbers.next()??];
        if numbers.next().is_some() {
            return None;
        }
        let pre = pre
            .map(|pre| pre.split(['.', '-']).collect())
            .unwrap_or_default();
        Some((core, pre))
    }
    fn identifier(left: &str, right: &str) -> std::cmp::Ordering {
        match (left.parse::<u64>(), right.parse::<u64>()) {
            (Ok(left), Ok(right)) => left.cmp(&right),
            (Ok(_), Err(_)) => std::cmp::Ordering::Less,
            (Err(_), Ok(_)) => std::cmp::Ordering::Greater,
            (Err(_), Err(_)) => left.cmp(right),
        }
    }
    let (Some((target_core, target_pre)), Some((running_core, running_pre))) =
        (parse(target), parse(running))
    else {
        return false;
    };
    target_core
        .cmp(&running_core)
        .then_with(|| match (target_pre.is_empty(), running_pre.is_empty()) {
            (true, true) => std::cmp::Ordering::Equal,
            // A release outranks its own candidates.
            (true, false) => std::cmp::Ordering::Greater,
            (false, true) => std::cmp::Ordering::Less,
            (false, false) => target_pre
                .iter()
                .zip(&running_pre)
                .map(|(left, right)| identifier(left, right))
                .find(|order| order.is_ne())
                .unwrap_or_else(|| target_pre.len().cmp(&running_pre.len())),
        })
        .is_lt()
}

/// The control that confirms a channel switch, e.g. "Switch to Stable 2.3.1".
/// A target older than this build says it will install an older version.
pub fn switch_label(channel: &str, version: &str) -> String {
    switch_label_for(channel, version, crate::VERSION)
}

fn switch_label_for(channel: &str, version: &str, running: &str) -> String {
    let channel = match channel {
        "dev" => UpdateChannel::Dev.label(),
        "stable" => UpdateChannel::Stable.label(),
        other => other,
    };
    let template = if is_older(version, running) {
        "Switch to {channel} {version} (installs an older version)"
    } else {
        "Switch to {channel} {version}"
    };
    crate::desktop::i18n::tr_named(
        template,
        &[
            ("channel", crate::desktop::i18n::tr(channel)),
            ("version", version),
        ],
    )
}

/// The Update channel Settings shows when none is saved: this build's own.
pub fn build_channel() -> UpdateChannel {
    let home = home_channel(&Method::Unknown, BUILD_CHANNEL, crate::VERSION);
    if home == UpdateChannel::Dev.name() {
        UpdateChannel::Dev
    } else {
        UpdateChannel::Stable
    }
}

#[derive(Clone, Debug)]
enum State {
    Disabled(DesktopUpdateStatus),
    Checking,
    Current,
    Failed,
    Downloading,
    /// `Shared::staged` waits for the restart.
    Ready,
    /// Switched over; the restart is under way.
    Applied,
    /// A newer release this install cannot apply itself.
    Download {
        url: String,
    },
    /// The setting names another channel, whose current release waits for
    /// the user to confirm the switch.
    Switch {
        channel: String,
        version: String,
        sha256: String,
    },
    /// The package manager serves another version.
    Command {
        command: String,
    },
}

struct Shared {
    state: Mutex<State>,
    /// A package manager installed Hex, so "up to date" is its to say.
    packaged: bool,
    /// Set by "Check for updates" and `stop`; the worker waits on it between checks.
    wake: Mutex<Wake>,
    signal: Condvar,
    /// The channel and start of the latest check.
    last: Mutex<Option<(String, std::time::Instant)>>,
    /// The SHA-256 of the other channel's release the user agreed to switch to.
    confirmed: Mutex<Option<String>>,
    /// The newest staged update. Checks continue while one waits, and a
    /// different current release replaces it before the restart.
    staged: Mutex<Option<StagedUpdate>>,
    /// What the staged dev build changed, when the dev notes said.
    notes: Mutex<Option<UpdateNotes>>,
    restart: Mutex<Restart>,
    /// Why this install cannot update itself, from the platform probe.
    blocked: Mutex<Option<&'static str>>,
}

impl Shared {
    fn new(state: State, packaged: bool) -> Self {
        Self {
            state: Mutex::new(state),
            packaged,
            wake: Mutex::new(Wake::default()),
            signal: Condvar::new(),
            last: Mutex::new(None),
            confirmed: Mutex::new(None),
            staged: Mutex::new(None),
            notes: Mutex::new(None),
            restart: Mutex::new(Restart::Idle),
            blocked: Mutex::new(None),
        }
    }
}

/// A staged update and the SHA-256 of the target it came from, which tells
/// a later check whether the channel still offers that release.
#[derive(Clone, Debug)]
struct StagedUpdate {
    staged: Staged,
    sha256: String,
    version: String,
}

#[derive(Debug, Default)]
enum Restart {
    #[default]
    Idle,
    /// Restart to update was pressed: the worker checks the channel once
    /// more, then switches to the newest staged update.
    Requested,
    /// The worker switched over (the host quits) or could not.
    Done(std::result::Result<(), String>),
}

#[derive(Default)]
struct Wake {
    check: bool,
    stop: bool,
}

#[derive(Clone)]
pub struct Updater {
    shared: Arc<Shared>,
}

impl Updater {
    pub fn start() -> Self {
        let method = detected_method();
        let disabled = disabled_status(
            option_env!("HEX_TEST_BUILD") == Some("1"),
            crate::app_paths::is_local_build(),
            managed_by_policy,
            &method,
        );
        let checks = disabled.is_none();
        let shared = Arc::new(Shared::new(
            match disabled {
                Some(status) => State::Disabled(status),
                None => State::Checking,
            },
            matches!(method, Method::Package(_)),
        ));
        if matches!(method, Method::Unknown) {
            *lock(&shared.blocked) = platform::blocked();
        }
        if checks {
            let worker = shared.clone();
            if let Err(error) = std::thread::Builder::new()
                .name("updater".into())
                .spawn(move || run(&worker, &method))
            {
                tracing::error!(%error, "could not start the updater");
                *lock(&shared.state) = State::Failed;
            }
        }
        Self { shared }
    }

    /// An updater with no worker in the Current state, for tests of when it
    /// asks for a check.
    #[cfg(test)]
    fn idle_checking() -> Self {
        Self {
            shared: Arc::new(Shared::new(State::Current, false)),
        }
    }

    /// An updater that never checks, for tests of the hosts that own one.
    #[cfg(all(test, target_os = "linux"))]
    pub fn idle() -> Self {
        Self {
            shared: Arc::new(Shared::new(
                State::Disabled(DesktopUpdateStatus::Unavailable),
                false,
            )),
        }
    }

    /// Checks now instead of at the next interval. A staged update stays
    /// offered while the check looks for a newer release.
    pub fn check_now(&self) {
        crate::debug_log::dlog!(Info, "updater.check", "update check requested");
        let mut state = lock(&self.shared.state);
        match &*state {
            State::Disabled(_) | State::Applied | State::Downloading => return,
            State::Ready => {}
            _ => *state = State::Checking,
        }
        drop(state);
        self.wake();
    }

    fn wake(&self) {
        lock(&self.shared.wake).check = true;
        self.shared.signal.notify_all();
    }

    /// The window opened or gained focus: on the Dev channel, check now
    /// unless a check started within the last minute.
    pub fn window_focused(&self) {
        let recent = lock(&self.shared.last)
            .as_ref()
            .is_some_and(|(channel, at)| channel != "dev" || at.elapsed() < FOCUS_CHECK_GAP);
        if !recent {
            self.check_now();
        }
    }

    pub fn stop(&self) {
        lock(&self.shared.wake).stop = true;
        self.shared.signal.notify_all();
    }

    /// What the sidebar shows when this install cannot update itself.
    pub fn blocked(&self) -> Option<&'static str> {
        matches!(*lock(&self.shared.state), State::Download { .. })
            .then(|| *lock(&self.shared.blocked))
            .flatten()
    }

    /// What the staged dev build changed, while Restart to update shows.
    pub fn notes(&self) -> Option<UpdateNotes> {
        matches!(*lock(&self.shared.state), State::Ready | State::Applied)
            .then(|| lock(&self.shared.notes).clone())
            .flatten()
    }

    pub fn status(&self) -> DesktopUpdateStatus {
        match &*lock(&self.shared.state) {
            State::Disabled(status) => status.clone(),
            // A package manager updates Hex: its own checks only look for
            // the manager's command, so they show nothing of their own.
            State::Checking | State::Current | State::Failed if self.shared.packaged => {
                DesktopUpdateStatus::PackageManager
            }
            State::Checking => DesktopUpdateStatus::Checking,
            State::Current => DesktopUpdateStatus::Current,
            State::Failed => DesktopUpdateStatus::Failed,
            State::Downloading => DesktopUpdateStatus::Downloading,
            State::Ready | State::Applied => DesktopUpdateStatus::ReadyToRestart,
            State::Download { .. } => DesktopUpdateStatus::Available,
            State::Switch {
                channel, version, ..
            } => DesktopUpdateStatus::SwitchAvailable {
                channel: channel.clone(),
                version: version.clone(),
            },
            State::Command { command } => DesktopUpdateStatus::PackageUpdate {
                command: command.clone(),
            },
        }
    }

    /// Carries out an update control: check now, open the download, or
    /// restart into the staged update. A restart finishes on the worker;
    /// [`Self::take_restart`] says when Hex must quit.
    pub fn act(&self, action: &DesktopAction) -> Result<()> {
        match action {
            DesktopAction::CheckForUpdates => self.check_now(),
            DesktopAction::WindowFocused => self.window_focused(),
            DesktopAction::OpenUpdate => self.open_download(),
            DesktopAction::ConfirmUpdateSwitch => self.confirm_switch(),
            DesktopAction::RestartIntoUpdate => self.request_restart()?,
            _ => {}
        }
        Ok(())
    }

    /// Restart to update: the worker checks the channel once more, so a
    /// release published since the update was staged replaces it first,
    /// then switches to the newest staged update.
    fn request_restart(&self) -> Result<()> {
        let mut state = lock(&self.shared.state);
        let mut restart = lock(&self.shared.restart);
        // A second click while the restart is under way changes nothing.
        if matches!(*restart, Restart::Requested) || matches!(*state, State::Applied) {
            return Ok(());
        }
        if !matches!(*state, State::Ready) {
            return Err(eyre!("no update is ready"));
        }
        *restart = Restart::Requested;
        *state = State::Checking;
        drop(restart);
        drop(state);
        self.wake();
        Ok(())
    }

    /// The outcome of Restart to update, once: `Ok` when the update starts
    /// as soon as Hex quits, which the caller must now do.
    pub fn take_restart(&self) -> Option<Result<()>> {
        let mut restart = lock(&self.shared.restart);
        if !matches!(*restart, Restart::Done(_)) {
            return None;
        }
        match std::mem::take(&mut *restart) {
            Restart::Done(result) => Some(result.map_err(|error| eyre!(error))),
            Restart::Idle | Restart::Requested => None,
        }
    }

    /// The action of a single "update" menu item, which follows the status.
    #[cfg(target_os = "macos")]
    pub fn menu_action(&self) -> DesktopAction {
        match self.status() {
            DesktopUpdateStatus::ReadyToRestart => DesktopAction::RestartIntoUpdate,
            DesktopUpdateStatus::Available => DesktopAction::OpenUpdate,
            DesktopUpdateStatus::SwitchAvailable { .. } => DesktopAction::ConfirmUpdateSwitch,
            _ => DesktopAction::CheckForUpdates,
        }
    }

    /// The user agreed to switch to the other channel's release on offer:
    /// download and stage it now.
    fn confirm_switch(&self) {
        let State::Switch { sha256, .. } = lock(&self.shared.state).clone() else {
            return;
        };
        *lock(&self.shared.confirmed) = Some(sha256);
        self.check_now();
    }

    /// Opens the download an install that cannot update itself needs.
    fn open_download(&self) {
        let State::Download { url } = lock(&self.shared.state).clone() else {
            return;
        };
        if let Err(error) = crate::desktop::opencode_catalog::open_url(&url) {
            tracing::warn!(%error, "could not open the WordInk download");
        }
    }

    /// Quitting with an update ready installs it for the next launch; the
    /// other platforms activate it when it is staged.
    #[cfg(target_os = "macos")]
    pub fn install_on_quit(&self) {
        let mut state = lock(&self.shared.state);
        if matches!(*state, State::Applied) {
            return;
        }
        if let Some(update) = lock(&self.shared.staged).as_ref() {
            platform::install_on_quit(&update.staged);
            *state = State::Applied;
        }
    }
}

/// Whether an administrator turned updates off (`DisableUpdates`), read
/// once per launch so a managed value applies at the next one.
pub fn managed_by_policy() -> bool {
    static MANAGED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *MANAGED.get_or_init(platform::updates_disabled_by_policy)
}

/// Shown in place of update actions when an administrator turned them off.
#[cfg(target_os = "macos")]
pub const MANAGED_LABEL: &str = "Updates Managed by Your Organization";

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

/// Waits `delay` or until woken; true when the updater should stop.
fn wait(shared: &Shared, delay: Duration) -> bool {
    let mut wake = lock(&shared.wake);
    let deadline = std::time::Instant::now() + delay;
    while !wake.check && !wake.stop {
        let now = std::time::Instant::now();
        if now >= deadline {
            break;
        }
        wake = shared
            .signal
            .wait_timeout(wake, deadline - now)
            .unwrap_or_else(|error| error.into_inner())
            .0;
    }
    wake.check = false;
    wake.stop
}

/// How often a channel is checked: Dev every few minutes, others hourly.
fn check_interval(channel: &str) -> Duration {
    if channel == "dev" {
        DEV_CHECK_INTERVAL
    } else {
        CHECK_INTERVAL
    }
}

fn run(shared: &Shared, method: &Method) {
    let mut cache = transport::ManifestCache::default();
    let mut failures = 0;
    if wait(shared, STARTUP_DELAY) {
        return;
    }
    loop {
        let restarting = matches!(*lock(&shared.restart), Restart::Requested);
        let staged = lock(&shared.staged).clone();
        {
            // A staged update stays offered while the check runs.
            let mut state = lock(&shared.state);
            if !matches!(*state, State::Ready) {
                *state = State::Checking;
            }
        }
        let result = check(shared, method, &mut cache, staged.as_ref(), restarting);
        let interval = lock(&shared.last)
            .as_ref()
            .map_or(CHECK_INTERVAL, |(channel, _)| check_interval(channel));
        let (next, delay) = match result {
            Ok(next) => {
                failures = 0;
                (next, interval)
            }
            Err(error) => {
                tracing::warn!(error = %format!("{error:#}"), "update check failed");
                crate::debug_log::dlog!(
                    Info,
                    "updater.check",
                    "update check failed",
                    error = format!("{error:#}"),
                    failures = failures + 1,
                );
                failures = (failures + 1).min(8);
                let next = if lock(&shared.staged).is_some() {
                    State::Ready
                } else {
                    State::Failed
                };
                (next, (interval * 2u32.pow(failures)).min(MAX_BACKOFF))
            }
        };
        if restarting {
            if finish_restart(shared, next) {
                return;
            }
        } else {
            let mut state = lock(&shared.state);
            // Restart to update was pressed during this check: the next
            // check, which starts at once, finishes it.
            if !matches!(*lock(&shared.restart), Restart::Requested) {
                *state = next;
            }
        }
        if wait(shared, delay) {
            return;
        }
    }
}

/// Switches to the newest staged update once Restart to update's final
/// check has run, whatever its result. True when Hex now quits.
fn finish_restart(shared: &Shared, next: State) -> bool {
    let mut state = lock(&shared.state);
    let staged = lock(&shared.staged).clone();
    let result = match &staged {
        Some(update) => {
            platform::restart_into(&update.staged).map_err(|error| format!("{error:#}"))
        }
        None => Err("no update is ready".into()),
    };
    let restarted = result.is_ok();
    if let Err(error) = &result {
        tracing::warn!(%error, "could not restart into the update");
    }
    *state = if restarted {
        State::Applied
    } else if staged.is_some() {
        State::Ready
    } else {
        next
    };
    *lock(&shared.restart) = Restart::Done(result);
    restarted
}

// Channel switches are explicit; background checks must not downgrade the app.
fn guard_downgrade(decision: Decision, running: &str) -> Decision {
    if let Decision::Install {
        reason, version, ..
    } = &decision
        && !matches!(reason, protocol::Reason::Switch)
        && is_older(version, running)
    {
        return Decision::None {
            reason: "older_release",
        };
    }
    decision
}

fn check(
    shared: &Shared,
    method: &Method,
    cache: &mut transport::ManifestCache,
    staged: Option<&StagedUpdate>,
    restarting: bool,
) -> Result<State> {
    let updates = updates_dir()?;
    // Read each check, so a change from the window or `hex settings` applies
    // at the next one.
    let setting = AppSettings::saved_update_channel();
    let home = home_channel(method, BUILD_CHANNEL, crate::VERSION);
    let channel = channel(method, setting, &home);
    let user_agent = transport::user_agent(&home, crate::VERSION);
    *lock(&shared.last) = Some((channel.clone(), std::time::Instant::now()));
    let manifest_url = manifest_url(&channel)
        .ok_or_else(|| eyre!("WordInk publishes no {channel} update channel"))?;
    let timeout = if restarting {
        RESTART_MANIFEST_TIMEOUT
    } else {
        MANIFEST_TIMEOUT
    };
    let manifest = cache.fetch(&manifest_url, &user_agent, &updates, timeout)?;
    let install = Install {
        version: crate::VERSION.into(),
        target: platform::TARGET.into(),
        distribution: method.distribution().into(),
        rollout_bucket: rollout_bucket(&crate::app_paths::support_dir()?)?,
        sha256: match method {
            Method::Direct { .. } => running_sha256(),
            _ => None,
        },
        channel: (!matches!(method, Method::Package(_))).then_some(home),
    };
    let decision = guard_downgrade(
        protocol::decide(APP, ARTIFACT, &channel, &manifest, &install),
        &install.version,
    );
    tracing::info!(?decision, "update decision");
    crate::debug_log::dlog!(
        Info,
        "updater.decision",
        "update decision",
        decision = format!("{decision:?}"),
    );
    match decision {
        Decision::Reject { reason } => Err(eyre!("the update manifest was rejected: {reason}")),
        Decision::None { .. } | Decision::Install { .. }
            if staged.is_some_and(|staged| !replaces_staged(&decision, &staged.sha256)) =>
        {
            // The notes may have been published after the build was staged.
            if let Some(staged) = staged
                && !restarting
                && lock(&shared.notes).is_none()
            {
                fetch_notes(shared, &channel, &user_agent, &updates, &staged.version);
            }
            Ok(State::Ready)
        }
        Decision::None { .. } => {
            transport::prune(&updates, None);
            #[cfg(target_os = "windows")]
            if matches!(method, Method::Direct { .. }) && platform::console_missing() {
                let installed = download_console(&manifest, &manifest_url, &user_agent, &updates)
                    .and_then(|file| file.map_or(Ok(()), |file| platform::install_console(&file)));
                if let Err(error) = installed {
                    tracing::warn!(error = %format!("{error:#}"), "could not add wordink.com to this install");
                }
            }
            Ok(State::Current)
        }
        Decision::Notify {
            command, notes_url, ..
        } => Ok(match command {
            Some(command) => State::Command { command },
            None => State::Download {
                url: notes_url.unwrap_or_else(|| RELEASES_URL.into()),
            },
        }),
        Decision::Install {
            reason: protocol::Reason::Switch,
            version,
            target,
        } if *method != Method::DownloadOnly
            && lock(&shared.confirmed).as_deref() != Some(target.sha256.as_str()) =>
        {
            Ok(State::Switch {
                channel,
                version,
                sha256: target.sha256,
            })
        }
        Decision::Install {
            version, target, ..
        } => {
            if *method == Method::DownloadOnly {
                let url = release_asset_url(platform::TARGET, platform::running_appimage())
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        download_page_url(&manifest, &manifest_url, platform::DOWNLOAD_TARGET)
                    });
                return Ok(State::Download { url });
            }
            #[cfg(target_os = "windows")]
            if *method == Method::WindowsSetup {
                if staged.is_none() || restarting {
                    *lock(&shared.state) = State::Downloading;
                }
                let (installer, checksum) =
                    wordink_windows::prepare(&target, &version, &user_agent, &updates)?;
                *lock(&shared.staged) = Some(StagedUpdate {
                    staged: platform::setup_installer(installer, checksum),
                    sha256: target.sha256,
                    version,
                });
                *lock(&shared.notes) = None;
                return Ok(State::Ready);
            }
            let url = protocol::resolve_url(&manifest_url, &target.url)
                .ok_or_else(|| eyre!("the update URL {} is not usable", target.url))?;
            // A staged update stays offered while a newer one downloads in
            // the background.
            if staged.is_none() || restarting {
                *lock(&shared.state) = State::Downloading;
            }
            transport::prune(&updates, Some(&target.sha256));
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            wordink_release::verify_target_in_release(&version, &target, &user_agent)?;
            let file = transport::download(&url, &user_agent, &target, &updates)?;
            #[cfg(target_os = "windows")]
            let staged = download_console(&manifest, &manifest_url, &user_agent, &updates)
                .and_then(|console| platform::stage(&file, console.as_deref(), &version));
            #[cfg(not(target_os = "windows"))]
            let staged = platform::stage(&file, &version);
            let staged = staged.wrap_err_with(|| format!("could not stage WordInk {version}"))?;
            *lock(&shared.staged) = Some(StagedUpdate {
                staged,
                sha256: target.sha256,
                version: version.clone(),
            });
            *lock(&shared.notes) = None;
            // Restart to update's final check quits right after; notes
            // would only hold it up.
            if !restarting {
                fetch_notes(shared, &channel, &user_agent, &updates, &version);
            }
            Ok(State::Ready)
        }
    }
}

/// Where a download-only install is sent: its target's file in the release,
/// else the release notes, else the Releases page.
macro_rules! asset {
    ($name:literal) => {
        concat!(
            "https://github.com/duketopceo/WordInk/releases/latest/download/",
            $name
        )
    };
}

/// The versionless asset an install that cannot replace itself opens to
/// update: the installer or image a first-time user downloads, not the bare
/// executable zip in the manifest. `None` falls back to the manifest's file
/// for the target, then the Releases page.
fn release_asset_url(target: &str, appimage: bool) -> Option<&'static str> {
    match (target, appimage) {
        ("windows-x64", _) => Some(asset!("WordInk-for-Windows-Setup.exe")),
        ("macos-arm64", _) => Some(asset!("WordInk-for-Mac-Apple-Silicon.dmg")),
        ("linux-x64", true) => Some(asset!("WordInk-for-Linux-x86_64.AppImage")),
        ("linux-arm64", true) => Some(asset!("WordInk-for-Linux-ARM64.AppImage")),
        _ => None,
    }
}

fn download_page_url(manifest: &str, manifest_url: &str, target: &str) -> String {
    protocol::parse_manifest(manifest)
        .and_then(|manifest| {
            manifest
                .release
                .target(target)
                .and_then(|target| protocol::resolve_url(manifest_url, &target.url))
                .or(manifest.release.notes_url)
        })
        .unwrap_or_else(|| RELEASES_URL.into())
}

/// What the staged dev build changed; nothing for other channels or when
/// the dev notes don't list it yet.
fn fetch_notes(shared: &Shared, channel: &str, user_agent: &str, updates: &Path, version: &str) {
    if channel != UpdateChannel::Dev.name() {
        return;
    }
    let notes = notes::fetch(user_agent, &updates.join("notes"), crate::VERSION, version);
    *lock(&shared.notes) = notes;
}

/// Fetches the console entry point (`hex.com` / `wordink.com`) when the
/// manifest names a separate target; none when the release has no console
/// artifact or the download fails.
#[cfg(target_os = "windows")]
fn download_console(
    manifest: &str,
    manifest_url: &str,
    user_agent: &str,
    updates: &Path,
) -> Result<Option<PathBuf>> {
    let Some(manifest) = protocol::parse_manifest(manifest) else {
        return Ok(None);
    };
    let Some(target) = manifest.release.target(platform::CONSOLE_TARGET) else {
        return Ok(None);
    };
    let url = protocol::resolve_url(manifest_url, &target.url)
        .ok_or_else(|| eyre!("the console URL {} is not usable", target.url))?;
    transport::download(&url, user_agent, target, updates).map(Some)
}

/// Whether `decision` replaces the staged update: only a different release
/// this install takes by itself does. A rollout that has not reached this
/// install, an unconfirmed channel switch, or the same release keeps it.
fn replaces_staged(decision: &Decision, staged_sha256: &str) -> bool {
    matches!(
        decision,
        Decision::Install {
            reason: protocol::Reason::Update | protocol::Reason::Required,
            target,
            ..
        } if target.sha256 != staged_sha256
    )
}

/// `HEX_RELEASE_BASE_URL` (HTTPS only) points a build at a service origin,
/// for local tests against a fixture service.
fn release_origin() -> Option<String> {
    std::env::var("HEX_RELEASE_BASE_URL")
        .ok()
        .filter(|origin| origin.starts_with("https://"))
}

/// The manifest of `channel`: the fixture service's, when one is set, else
/// WordInk's GitHub Releases, which publish stable and dev.
fn manifest_url(channel: &str) -> Option<String> {
    manifest_url_for(release_origin().as_deref(), channel)
}

fn manifest_url_for(origin: Option<&str>, channel: &str) -> Option<String> {
    match origin {
        Some(origin) => Some(format!(
            "{}/{APP}/{ARTIFACT}/{channel}.json",
            origin.trim_end_matches('/')
        )),
        None => match channel {
            "stable" => Some(STABLE_MANIFEST_URL.to_owned()),
            "dev" => Some(DEV_MANIFEST_URL.to_owned()),
            _ => None,
        },
    }
}

/// This build's target SHA-256, when the platform can tell (the target is
/// the executable itself); hashed once per launch.
fn running_sha256() -> Option<String> {
    static SHA256: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    SHA256.get_or_init(platform::running_sha256).clone()
}

fn updates_dir() -> Result<PathBuf> {
    let updates = crate::app_paths::support_dir()?.join("updates");
    std::fs::create_dir_all(&updates)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&updates, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(updates)
}

/// This install's rollout bucket, 0–99: a random 32-bit number drawn once
/// from the OS's secure source and kept with the install. It never leaves
/// the device.
fn rollout_bucket(support: &Path) -> Result<u64> {
    let path = support.join("update-bucket");
    if let Some(number) = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| text.trim().parse::<u32>().ok())
    {
        return Ok(u64::from(number) % 100);
    }
    let mut bytes = [0; 4];
    getrandom::fill(&mut bytes).map_err(|error| eyre!("no secure random source: {error}"))?;
    let number = u32::from_le_bytes(bytes);
    std::fs::create_dir_all(support)?;
    let partial = path.with_extension("partial");
    std::fs::write(&partial, format!("{number}\n"))?;
    std::fs::rename(&partial, &path)?;
    Ok(u64::from(number) % 100)
}

/// The channel in our installer's receipt at `root`, when it names this app
/// and root and no other user can write the root.
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn receipt_channel(root: &Path) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Receipt {
        app: String,
        artifact: String,
        channel: String,
        method: String,
        root: PathBuf,
    }
    let bytes = std::fs::read(root.join("install.json")).ok()?;
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    let receipt: Receipt = serde_json::from_slice(bytes).ok()?;
    let canonical = |path: &Path| path.canonicalize().ok();
    (receipt.app == APP
        && receipt.artifact == ARTIFACT
        && receipt.method == "direct"
        && canonical(&receipt.root).is_some()
        && canonical(&receipt.root) == canonical(root)
        && ["stable", "beta", "dev"].contains(&receipt.channel.as_str()))
    .then_some(receipt.channel)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_updates_do_not_downgrade() {
        use protocol::{Decision, Reason, Target};
        let install = |version: &str, reason| Decision::Install {
            reason,
            version: version.into(),
            target: Target {
                url: "https://example.com/app".into(),
                size: 1,
                sha256: "a".repeat(64),
            },
        };
        assert!(matches!(
            guard_downgrade(install("1.0.2", Reason::Update), "1.0.3"),
            Decision::None {
                reason: "older_release"
            }
        ));
        assert!(matches!(
            guard_downgrade(install("1.0.2", Reason::Required), "1.0.3"),
            Decision::None {
                reason: "older_release"
            }
        ));
        assert!(matches!(
            guard_downgrade(install("1.0.4", Reason::Update), "1.0.3"),
            Decision::Install { .. }
        ));
        assert!(matches!(
            guard_downgrade(install("1.0.2", Reason::Switch), "1.0.3"),
            Decision::Install { .. }
        ));
    }

    fn temporary(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("hex-updater-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn release_asset_routing() {
        let base = "https://github.com/duketopceo/WordInk/releases/latest/download/";
        assert_eq!(
            release_asset_url("windows-x64", false),
            Some(format!("{base}WordInk-for-Windows-Setup.exe").as_str())
        );
        assert_eq!(
            release_asset_url("macos-arm64", false),
            Some(format!("{base}WordInk-for-Mac-Apple-Silicon.dmg").as_str())
        );
        assert_eq!(
            release_asset_url("linux-x64", true),
            Some(format!("{base}WordInk-for-Linux-x86_64.AppImage").as_str())
        );
        assert_eq!(
            release_asset_url("linux-arm64", true),
            Some(format!("{base}WordInk-for-Linux-ARM64.AppImage").as_str())
        );
        // A non-AppImage Linux install and unknown targets use the manifest.
        assert_eq!(release_asset_url("linux-x64", false), None);
        assert_eq!(release_asset_url("freebsd-x64", true), None);
    }

    #[test]
    fn the_rollout_bucket_is_drawn_once_and_kept() {
        let support = temporary("bucket");
        let first = rollout_bucket(&support).unwrap();
        assert!(first < 100);
        assert_eq!(rollout_bucket(&support).unwrap(), first);
        std::fs::write(support.join("update-bucket"), "4294967295\n").unwrap();
        assert_eq!(rollout_bucket(&support).unwrap(), 95);
        let _ = std::fs::remove_dir_all(support);
    }

    #[test]
    fn receipts_must_name_this_app_and_root() {
        let root = temporary("receipt");
        let write = |value: serde_json::Value| {
            std::fs::write(root.join("install.json"), value.to_string()).unwrap()
        };
        let receipt = |channel: &str, root_path: &Path| serde_json::json!({"app":"hex","artifact":"desktop","channel":channel,"method":"direct","root":root_path});
        assert_eq!(receipt_channel(&root), None);
        write(receipt("stable", &root));
        assert_eq!(receipt_channel(&root).as_deref(), Some("stable"));
        write(receipt("beta", &root));
        assert_eq!(receipt_channel(&root).as_deref(), Some("beta"));
        write(receipt("nightly", &root));
        assert_eq!(receipt_channel(&root), None);
        write(receipt("stable", &std::env::temp_dir()));
        assert_eq!(receipt_channel(&root), None);
        write(
            serde_json::json!({"app":"opencode","artifact":"desktop","channel":"stable","method":"direct","root":root}),
        );
        assert_eq!(receipt_channel(&root), None);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn methods_map_to_protocol_distributions() {
        assert_eq!(
            Method::Direct {
                channel: "beta".into()
            }
            .distribution(),
            "direct"
        );
        assert_eq!(
            Method::Direct {
                channel: "beta".into()
            }
            .channel(),
            "beta"
        );
        assert_eq!(Method::DownloadOnly.distribution(), "direct");
        assert_eq!(Method::Package("aur").distribution(), "aur");
        assert_eq!(Method::Unknown.distribution(), "unknown");
        assert_eq!(Method::Package("aur").channel(), "stable");
    }

    #[test]
    fn a_package_manager_install_never_shows_its_own_checks() {
        let updater = |state: State, packaged: bool| Updater {
            shared: Arc::new(Shared::new(state, packaged)),
        };
        for state in [State::Checking, State::Current, State::Failed] {
            assert_eq!(
                updater(state, true).status(),
                DesktopUpdateStatus::PackageManager
            );
        }
        assert_eq!(
            updater(State::Checking, false).status(),
            DesktopUpdateStatus::Checking
        );
        assert_eq!(
            updater(State::Failed, false).status(),
            DesktopUpdateStatus::Failed
        );
    }

    #[test]
    fn a_build_belongs_to_the_channel_it_was_published_on() {
        let direct = Method::Direct {
            channel: "beta".into(),
        };
        assert_eq!(home_channel(&direct, Some("dev"), "0.0.0-dev-40"), "dev");
        assert_eq!(home_channel(&direct, Some("stable"), "2.4.0"), "stable");
        // Builds from before the stamp: a dev version, else the receipt.
        assert_eq!(home_channel(&direct, None, "2.3.2-dev.29"), "dev");
        assert_eq!(home_channel(&direct, None, "0.0.0-dev-40"), "dev");
        assert_eq!(home_channel(&direct, None, "2.4.0"), "beta");
        assert_eq!(home_channel(&direct, Some("nightly"), "2.4.0"), "beta");
        assert_eq!(
            home_channel(&Method::Package("aur"), Some("dev"), "0.0.0-dev-40"),
            "stable"
        );
    }

    #[test]
    fn the_setting_picks_the_channel_unless_a_package_manager_updates_hex() {
        let direct = Method::Direct {
            channel: "stable".into(),
        };
        assert_eq!(channel(&direct, None, "dev"), "dev");
        assert_eq!(
            channel(&direct, Some(UpdateChannel::Stable), "dev"),
            "stable"
        );
        assert_eq!(channel(&direct, Some(UpdateChannel::Dev), "stable"), "dev");
        assert_eq!(
            channel(&Method::DownloadOnly, Some(UpdateChannel::Dev), "stable"),
            "dev"
        );
        assert_eq!(
            channel(&Method::Package("aur"), Some(UpdateChannel::Dev), "stable"),
            "stable"
        );
    }

    fn manifest(channel: &str, version: &str, sha: char) -> String {
        let sha = sha.to_string().repeat(64);
        serde_json::json!({
            "schema": 1,
            "app": "hex",
            "artifact": "desktop",
            "channel": channel,
            "sequence": 1,
            "published_at": "2026-10-27T00:00:00Z",
            "release": {
                "version": version,
                "rollout_percent": 100,
                "revoked_versions": [],
                "distributions": [{ "kind": "direct" }],
                "targets": {
                    "linux-x64": {
                        "url": format!("/release/hex/files/{sha}/hex"),
                        "sha256": sha,
                        "size": 1
                    }
                }
            }
        })
        .to_string()
    }

    fn install(version: &str, sha: char, channel: &str) -> Install {
        Install {
            version: version.into(),
            target: "linux-x64".into(),
            distribution: "direct".into(),
            rollout_bucket: 0,
            sha256: Some(sha.to_string().repeat(64)),
            channel: Some(channel.into()),
        }
    }

    #[test]
    fn versions_are_never_compared_across_or_within_channels() {
        let dev = install("0.0.0-dev-40", 'a', "dev");
        // A legacy dev version above the new numbering still moves to it.
        let legacy = install("2.3.2-dev.29", 'f', "dev");
        let next = manifest("dev", "0.0.0-dev-41", 'b');
        for running in [&dev, &legacy] {
            assert!(matches!(
                protocol::decide(APP, ARTIFACT, "dev", &next, running),
                Decision::Install {
                    reason: protocol::Reason::Update,
                    ..
                }
            ));
        }
        let same = manifest("dev", "0.0.0-dev-40", 'a');
        assert!(matches!(
            protocol::decide(APP, ARTIFACT, "dev", &same, &dev),
            Decision::None { .. }
        ));
        // Stable 2.3.1 is a switch from dev, never "older".
        let stable = manifest("stable", "2.3.1", 'c');
        assert!(matches!(
            protocol::decide(APP, ARTIFACT, "stable", &stable, &dev),
            Decision::Install {
                reason: protocol::Reason::Switch,
                ..
            }
        ));
    }

    #[test]
    fn a_dev_json_naming_a_newer_candidate_is_offered_without_a_switch_prompt() {
        // A Dev-stamped install follows dev.json: the next candidate is a
        // plain update, never a channel switch.
        let running = install("1.0.0-rc.1", 'a', "dev");
        let next = manifest("dev", "1.0.0-rc.2", 'b');
        assert!(matches!(
            protocol::decide(APP, ARTIFACT, "dev", &next, &running),
            Decision::Install {
                reason: protocol::Reason::Update,
                ..
            }
        ));
        // After the final, dev.json names the final: still an update for Dev.
        let released = manifest("dev", "1.0.0", 'c');
        assert!(matches!(
            protocol::decide(APP, ARTIFACT, "dev", &released, &running),
            Decision::Install {
                reason: protocol::Reason::Update,
                ..
            }
        ));
        // The final's own build is already what dev.json names: no move.
        let stable = install("1.0.0", 'c', "stable");
        assert!(matches!(
            protocol::decide(APP, ARTIFACT, "dev", &released, &stable),
            Decision::None { .. }
        ));
        // A stable install on another build that picks Dev is asked first.
        let stable = install("0.9.0", 'd', "stable");
        assert!(matches!(
            protocol::decide(APP, ARTIFACT, "dev", &released, &stable),
            Decision::Install {
                reason: protocol::Reason::Switch,
                ..
            }
        ));
    }

    #[test]
    fn versions_order_like_semver() {
        for (older, newer) in [
            ("1.0.0-rc.1", "1.0.0-rc.2"),
            ("1.0.0-rc.2", "1.0.0-rc.10"),
            ("1.0.0-rc.2", "1.0.0"),
            ("0.9.9", "1.0.0-rc.1"),
            ("0.0.0-dev-9", "0.0.0-dev-10"),
            ("1.0.0", "1.0.1"),
            ("1.0.0-rc", "1.0.0-rc.1"),
        ] {
            assert!(is_older(older, newer), "{older} < {newer}");
            assert!(!is_older(newer, older), "{newer} !< {older}");
        }
        assert!(!is_older("1.0.0", "1.0.0"));
        assert!(!is_older("1.0.0+build5", "1.0.0"));
        assert!(!is_older("garbage", "1.0.0"));
        assert!(!is_older("1.0.0", "1.0"));
    }

    #[test]
    fn a_switch_to_an_older_version_says_so_in_both_directions() {
        // Stable user on a final picks Dev while dev.json trails: older.
        assert_eq!(
            switch_label_for("dev", "1.0.0-rc.2", "1.0.0"),
            "Switch to Dev 1.0.0-rc.2 (installs an older version)"
        );
        // Dev user on a candidate picks Stable while stable is older.
        assert_eq!(
            switch_label_for("stable", "0.9.0", "1.0.0-rc.1"),
            "Switch to Stable 0.9.0 (installs an older version)"
        );
        // A newer or equal target keeps the plain wording; after a final,
        // dev.json names the final, so Dev is not older than stable.
        assert_eq!(
            switch_label_for("dev", "1.0.0", "1.0.0"),
            "Switch to Dev 1.0.0"
        );
        assert_eq!(
            switch_label_for("stable", "1.0.0", "1.0.0-rc.2"),
            "Switch to Stable 1.0.0"
        );
    }

    #[test]
    fn a_switch_waits_for_the_user_to_confirm() {
        let updater = Updater::idle_checking();
        *lock(&updater.shared.state) = State::Switch {
            channel: "stable".into(),
            version: "2.3.1".into(),
            sha256: "c".repeat(64),
        };
        assert_eq!(
            updater.status(),
            DesktopUpdateStatus::SwitchAvailable {
                channel: "stable".into(),
                version: "2.3.1".into()
            }
        );
        assert!(lock(&updater.shared.confirmed).is_none());
        updater.act(&DesktopAction::ConfirmUpdateSwitch).unwrap();
        assert_eq!(
            lock(&updater.shared.confirmed).as_deref(),
            Some("c".repeat(64).as_str())
        );
        assert!(lock(&updater.shared.wake).check, "confirming checks now");
    }

    #[test]
    fn only_a_different_release_this_install_takes_replaces_a_staged_update() {
        let running = install("0.0.0-dev-40", 'a', "dev");
        let staged = "b".repeat(64);
        let decide = |channel: &str, version: &str, sha: char| {
            protocol::decide(
                APP,
                ARTIFACT,
                channel,
                &manifest(channel, version, sha),
                &running,
            )
        };
        assert!(!replaces_staged(
            &decide("dev", "0.0.0-dev-41", 'b'),
            &staged
        ));
        assert!(replaces_staged(
            &decide("dev", "0.0.0-dev-42", 'c'),
            &staged
        ));
        // The channel rolled back to the running build: nothing to install.
        assert!(!replaces_staged(
            &decide("dev", "0.0.0-dev-40", 'a'),
            &staged
        ));
        // Another channel's release waits for the user to confirm it.
        assert!(!replaces_staged(&decide("stable", "2.3.1", 'c'), &staged));
    }

    #[test]
    fn restart_to_update_checks_once_more_and_reports_once() {
        let updater = Updater::idle_checking();
        assert!(
            updater.act(&DesktopAction::RestartIntoUpdate).is_err(),
            "nothing is staged"
        );
        *lock(&updater.shared.state) = State::Ready;
        updater.check_now();
        assert_eq!(
            updater.status(),
            DesktopUpdateStatus::ReadyToRestart,
            "a check keeps the staged update offered"
        );
        assert!(
            lock(&updater.shared.wake).check,
            "a staged update still checks"
        );
        lock(&updater.shared.wake).check = false;

        updater.act(&DesktopAction::RestartIntoUpdate).unwrap();
        assert_eq!(updater.status(), DesktopUpdateStatus::Checking);
        assert!(
            lock(&updater.shared.wake).check,
            "the final check starts at once"
        );
        updater
            .act(&DesktopAction::RestartIntoUpdate)
            .expect("a second click changes nothing");
        assert!(
            updater.take_restart().is_none(),
            "the final check is running"
        );

        *lock(&updater.shared.restart) = Restart::Done(Ok(()));
        assert!(matches!(updater.take_restart(), Some(Ok(()))));
        assert!(updater.take_restart().is_none(), "reported once");
    }

    #[test]
    fn the_dev_channel_checks_every_ten_minutes_and_others_hourly() {
        assert_eq!(check_interval("dev"), Duration::from_secs(600));
        assert_eq!(check_interval("stable"), Duration::from_secs(3600));
        assert_eq!(check_interval("beta"), Duration::from_secs(3600));
    }

    #[test]
    fn focusing_the_window_checks_the_dev_channel_at_most_once_a_minute() {
        let updater = Updater::idle_checking();
        updater.window_focused();
        assert!(lock(&updater.shared.wake).check, "the first focus checks");
        lock(&updater.shared.wake).check = false;
        *lock(&updater.shared.last) = Some(("dev".into(), std::time::Instant::now()));
        updater.window_focused();
        assert!(!lock(&updater.shared.wake).check, "a check just started");
        *lock(&updater.shared.last) = Some((
            "dev".into(),
            std::time::Instant::now() - FOCUS_CHECK_GAP - Duration::from_secs(1),
        ));
        updater.window_focused();
        assert!(
            lock(&updater.shared.wake).check,
            "the last check is over a minute old"
        );
        lock(&updater.shared.wake).check = false;
        *lock(&updater.shared.last) =
            Some(("stable".into(), std::time::Instant::now() - CHECK_INTERVAL));
        updater.window_focused();
        assert!(
            !lock(&updater.shared.wake).check,
            "Stable keeps its hourly checks"
        );
    }

    #[test]
    fn the_stable_manifest_is_a_release_asset_of_this_repository() {
        assert_eq!(
            manifest_url_for(None, "stable").as_deref(),
            Some("https://github.com/duketopceo/WordInk/releases/latest/download/stable.json")
        );
        assert_eq!(
            manifest_url_for(None, "dev").as_deref(),
            Some("https://github.com/duketopceo/WordInk/releases/download/desktop-dev/dev.json")
        );
        // GitHub publishes no other channel; the fixture service serves any.
        assert_eq!(manifest_url_for(None, "beta"), None);
        assert_eq!(
            manifest_url_for(Some("https://fixture.test/"), "dev").as_deref(),
            Some("https://fixture.test/hex/desktop/dev.json")
        );
        // Nothing contacts Anomaly's release service.
        assert!(!STABLE_MANIFEST_URL.contains("anoma"));
    }

    #[test]
    fn release_asset_urls_resolve_on_github_and_nowhere_else() {
        let manifest = STABLE_MANIFEST_URL;
        let asset = "https://github.com/duketopceo/WordInk/releases/download/desktop-v1.0.0/wordink-1.0.0-linux-x64";
        // Absolute and path-absolute references on the manifest's host work.
        assert_eq!(
            protocol::resolve_url(manifest, asset).as_deref(),
            Some(asset)
        );
        assert_eq!(
            protocol::resolve_url(
                manifest,
                "/duketopceo/WordInk/releases/download/desktop-v1.0.0/wordink-1.0.0-linux-x64"
            )
            .as_deref(),
            Some(asset)
        );
        // A manifest cannot name the redirect target or any other host: GitHub
        // sends the download there itself, and the transport follows it.
        for elsewhere in [
            "https://objects.githubusercontent.com/github-production-release-asset/1",
            "https://github.com.example.com/a",
            "https://github.com@example.com/a",
            "http://github.com/duketopceo/WordInk/a",
        ] {
            assert_eq!(
                protocol::resolve_url(manifest, elsewhere),
                None,
                "{elsewhere}"
            );
        }
    }

    #[test]
    fn only_self_updating_layouts_keep_direct_updates() {
        let direct = || Method::Direct {
            channel: "stable".into(),
        };
        assert_eq!(update_method(direct()), direct());
        assert_eq!(update_method(Method::Source), Method::Source);
        assert_eq!(update_method(Method::DownloadOnly), Method::DownloadOnly);
        assert_eq!(update_method(Method::Unknown), Method::Unknown);
        assert_ne!(Method::DownloadOnly, direct());
        assert_eq!(Method::DownloadOnly.distribution(), "direct");
    }

    #[test]
    fn a_download_only_install_is_sent_to_its_release_file() {
        let sha = "e".repeat(64);
        let file = "https://github.com/duketopceo/WordInk/releases/download/desktop-v1.0.0/wordink-1.0.0-windows-x64.zip";
        let manifest = serde_json::json!({
            "schema": 1, "app": APP, "artifact": ARTIFACT, "channel": "stable",
            "sequence": 1, "published_at": "2026-11-02T00:00:00Z",
            "release": {
                "version": "1.0.0", "rollout_percent": 100,
                "distributions": [{ "kind": "direct" }],
                "targets": { platform::DOWNLOAD_TARGET: { "url": file, "sha256": sha, "size": 1 } }
            }
        })
        .to_string();
        assert_eq!(
            download_page_url(&manifest, STABLE_MANIFEST_URL, platform::DOWNLOAD_TARGET),
            file
        );
        // No file for this platform, or a bad manifest: the Releases page.
        assert_eq!(
            download_page_url(&manifest, STABLE_MANIFEST_URL, "freebsd-x64"),
            RELEASES_URL
        );
        assert_eq!(
            download_page_url("{}", STABLE_MANIFEST_URL, platform::DOWNLOAD_TARGET),
            RELEASES_URL
        );
    }

    #[test]
    fn a_local_build_never_checks_for_updates() {
        let never = || unreachable!("a source build never asks the policy");
        assert_eq!(
            disabled_status(false, true, never, &Method::DownloadOnly),
            Some(DesktopUpdateStatus::SourceBuild)
        );
        assert_eq!(
            disabled_status(false, false, never, &Method::Source),
            Some(DesktopUpdateStatus::SourceBuild)
        );
        assert_eq!(
            disabled_status(true, false, never, &Method::DownloadOnly),
            Some(DesktopUpdateStatus::Unavailable)
        );
        assert_eq!(
            disabled_status(false, false, || true, &Method::DownloadOnly),
            Some(DesktopUpdateStatus::Managed)
        );
        assert_eq!(
            disabled_status(false, false, || false, &Method::DownloadOnly),
            None
        );
    }

    #[test]
    fn nothing_contacts_the_old_release_service() {
        assert_eq!(
            notes::fetch(
                "ua",
                Path::new("/nonexistent/scratch"),
                "0.0.0-dev-1",
                "0.0.0-dev-2"
            ),
            None
        );
    }
}
