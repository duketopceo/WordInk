//! Which paste shortcut to send: Ctrl+V, or Ctrl+Shift+V for terminals
//! (Linux and Windows; macOS terminals take Cmd+V).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, PoisonError, RwLock};

use crate::app_settings::TerminalPaste;

/// Application IDs, window classes, and executable stems of terminal
/// emulators, lowercase: Wayland app IDs (including reverse-DNS ones), X11
/// `WM_CLASS` names, and Windows executable stems.
const TERMINALS: &[&str] = &[
    "alacritty",
    "blackbox",
    "com.mitchellh.ghostty",
    "com.raggesilver.blackbox",
    "conhost",
    "contour",
    "cool-retro-term",
    "cmd",
    "deepin-terminal",
    "dev.warp.warp",
    "foot",
    "footclient",
    "ghostty",
    "gnome-terminal",
    "gnome-terminal-server",
    "guake",
    "herdr-app",
    "io.elementary.terminal",
    "kgx",
    "kitty",
    "konsole",
    "lxterminal",
    "mate-terminal",
    "mintty",
    "openconsole",
    "org.contourterminal.contour",
    "org.gnome.console",
    "org.gnome.ptyxis",
    "org.gnome.terminal",
    "org.kde.konsole",
    "org.kde.yakuake",
    "org.wezfurlong.wezterm",
    "powershell",
    "ptyxis",
    "pwsh",
    "qterminal",
    "rio",
    "rxvt",
    "sakura",
    "st",
    "st-256color",
    "terminator",
    "tilix",
    "tabby",
    "urxvt",
    "uxterm",
    "warp",
    "wezterm",
    "wezterm-gui",
    "windowsterminal",
    "wt",
    "xfce4-terminal",
    "xterm",
    "yakuake",
];

/// Whether an application ID, window class, or executable stem names a
/// terminal emulator. Case-insensitive; an X11 `WM_CLASS` is two names
/// separated by a space, and either may match.
pub(crate) fn is_terminal(app_id: &str) -> bool {
    let app_id = app_id.to_lowercase();
    app_id
        .split_whitespace()
        .any(|name| TERMINALS.contains(&name))
}

/// Whether to send Ctrl+Shift+V. `focused_app` is only asked in Auto, and a
/// desktop that reports no focused window gets Ctrl+V.
pub(crate) fn paste_with_shift(
    setting: TerminalPaste,
    focused_app: impl FnOnce() -> Option<String>,
) -> bool {
    match setting {
        TerminalPaste::Always => true,
        TerminalPaste::Never => false,
        TerminalPaste::Auto => focused_app().is_some_and(|app| is_terminal(&app)),
    }
}

/// Per-application `terminal_paste` overrides, shared live between settings
/// and the paster.
pub(crate) type SharedOverrides = Arc<RwLock<BTreeMap<String, TerminalPaste>>>;

/// `terminal_paste_overrides` in an RwLock, shared live between the window
/// and the paster like `share`'s atomic.
pub(crate) fn share_overrides(overrides: BTreeMap<String, TerminalPaste>) -> SharedOverrides {
    Arc::new(RwLock::new(normalize_overrides(overrides)))
}

fn normalize_overrides(
    overrides: BTreeMap<String, TerminalPaste>,
) -> BTreeMap<String, TerminalPaste> {
    overrides
        .into_iter()
        .map(|(app, mode)| (app.to_lowercase(), mode))
        .collect()
}

pub(crate) fn store_overrides(
    shared: &SharedOverrides,
    overrides: BTreeMap<String, TerminalPaste>,
) {
    *shared.write().unwrap_or_else(PoisonError::into_inner) = normalize_overrides(overrides);
}

/// The paste chord for one job. An explicit terminal-paste shortcut always
/// shifts; else a per-application override outranks the global setting;
/// else the setting applies, with Auto asking the focused window. Override
/// keys match like `is_terminal`: lowercased, any whitespace-separated part.
pub(crate) fn decide(
    explicit_shift: bool,
    overrides: &BTreeMap<String, TerminalPaste>,
    setting: TerminalPaste,
    focused_app: impl FnOnce() -> Option<String>,
) -> bool {
    if explicit_shift {
        return true;
    }
    if overrides.is_empty() {
        return paste_with_shift(setting, focused_app);
    }
    let app = focused_app().map(|app| app.to_lowercase());
    let mode = app
        .as_deref()
        .and_then(|app| {
            overrides
                .get(app)
                .or_else(|| app.split_whitespace().find_map(|name| overrides.get(name)))
        })
        .copied()
        .filter(|mode| *mode != TerminalPaste::Auto)
        .unwrap_or(setting);
    match mode {
        TerminalPaste::Always => true,
        TerminalPaste::Never => false,
        TerminalPaste::Auto => app.is_some_and(|app| is_terminal(&app)),
    }
}

/// `TerminalPaste` in an atomic, shared live between the window and the
/// paster.
pub(crate) fn share(setting: TerminalPaste) -> std::sync::Arc<AtomicU8> {
    std::sync::Arc::new(AtomicU8::new(encode(setting)))
}

pub(crate) fn store(shared: &AtomicU8, setting: TerminalPaste) {
    shared.store(encode(setting), Ordering::Relaxed);
}

/// Stores `setting` when it is known; a failed read leaves the value alone.
#[cfg(any(test, all(hex_capture, target_os = "linux")))]
pub(crate) fn store_if_known(shared: &AtomicU8, setting: Option<TerminalPaste>) {
    if let Some(setting) = setting {
        store(shared, setting);
    }
}

pub(crate) fn load(shared: &AtomicU8) -> TerminalPaste {
    match shared.load(Ordering::Relaxed) {
        1 => TerminalPaste::Always,
        2 => TerminalPaste::Never,
        _ => TerminalPaste::Auto,
    }
}

fn encode(setting: TerminalPaste) -> u8 {
    match setting {
        TerminalPaste::Auto => 0,
        TerminalPaste::Always => 1,
        TerminalPaste::Never => 2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminals_are_recognized_by_id_class_or_stem() {
        for terminal in [
            "Alacritty",
            "com.mitchellh.ghostty",
            "org.wezfurlong.wezterm",
            "org.gnome.Console",
            "org.gnome.Ptyxis",
            "kitty",
            "foot",
            "footclient",
            "herdr-app",
            "org.kde.konsole",
            "XTerm",
            "Gnome-terminal",
            "xterm XTerm",
            "myterm Alacritty",
            "Xfce4-terminal",
            "Tilix",
            "terminator",
            "dev.warp.warp",
            "WindowsTerminal",
            "conhost",
            "pwsh",
        ] {
            assert!(is_terminal(terminal), "{terminal}");
        }
        for other in [
            "",
            "firefox",
            "org.mozilla.firefox",
            "code",
            "org.gnome.Nautilus",
            "slack",
            "terminal-emulator-settings",
            "notepad",
        ] {
            assert!(!is_terminal(other), "{other}");
        }
    }

    #[test]
    fn the_shortcut_follows_the_setting_and_the_focused_window() {
        let terminal = || Some("kitty".to_string());
        let other = || Some("firefox".to_string());
        assert!(paste_with_shift(TerminalPaste::Auto, terminal));
        assert!(!paste_with_shift(TerminalPaste::Auto, other));
        assert!(!paste_with_shift(TerminalPaste::Auto, || None));
        assert!(paste_with_shift(TerminalPaste::Always, other));
        assert!(!paste_with_shift(TerminalPaste::Never, terminal));
    }

    #[test]
    fn only_auto_looks_at_the_focused_window() {
        for setting in [TerminalPaste::Always, TerminalPaste::Never] {
            paste_with_shift(setting, || panic!("{setting:?} asked for the window"));
        }
    }

    #[test]
    fn decide_honors_the_precedence() {
        let overrides: BTreeMap<String, TerminalPaste> = [
            ("herdr-app".to_owned(), TerminalPaste::Always),
            ("windowsterminal".to_owned(), TerminalPaste::Never),
        ]
        .into_iter()
        .collect();
        let herdr = || Some("herdr-app".to_owned());
        let terminal = || Some("windowsterminal".to_owned());
        let other = || Some("firefox".to_owned());
        // The explicit terminal-paste shortcut always shifts.
        assert!(decide(true, &overrides, TerminalPaste::Never, || panic!()));
        // An override outranks the global setting, both ways.
        assert!(decide(false, &overrides, TerminalPaste::Never, herdr));
        assert!(!decide(false, &overrides, TerminalPaste::Always, terminal));
        // Unmatched apps fall through to the global setting.
        assert!(decide(false, &overrides, TerminalPaste::Always, other));
        assert!(!decide(false, &overrides, TerminalPaste::Never, || Some(
            "kitty".to_owned()
        )));
        assert!(decide(false, &overrides, TerminalPaste::Auto, || Some(
            "kitty".to_owned()
        )));
        assert!(!decide(false, &overrides, TerminalPaste::Auto, other));
        // Case and X11 class parts match like is_terminal.
        assert!(decide(false, &overrides, TerminalPaste::Never, || Some(
            "Herdr-App".to_owned()
        )));
        assert!(decide(false, &overrides, TerminalPaste::Never, || Some(
            "x herdr-app".to_owned()
        )));
        // No focus report leaves the global setting alone.
        assert!(!decide(false, &overrides, TerminalPaste::Auto, || None));
        assert!(decide(false, &overrides, TerminalPaste::Always, || None));
        // An empty map behaves exactly like the pre-override path.
        let empty = BTreeMap::new();
        assert!(decide(false, &empty, TerminalPaste::Auto, || Some(
            "kitty".to_owned()
        )));
        assert!(decide(false, &empty, TerminalPaste::Auto, || Some(
            "herdr-app".to_owned()
        )));
    }

    #[test]
    fn the_shared_overrides_round_trip() {
        let shared = share_overrides(BTreeMap::new());
        let mut next = BTreeMap::new();
        next.insert("herdr-app".to_owned(), TerminalPaste::Always);
        store_overrides(&shared, next.clone());
        assert_eq!(*shared.read().unwrap(), next);
    }

    #[test]
    fn overrides_match_whole_id_and_auto_inherits_the_global_setting() {
        let overrides = BTreeMap::from([
            ("custom terminalclass".to_owned(), TerminalPaste::Always),
            ("firefox".to_owned(), TerminalPaste::Auto),
            ("kitty".to_owned(), TerminalPaste::Auto),
        ]);
        assert!(decide(false, &overrides, TerminalPaste::Never, || Some(
            "custom TerminalClass".into()
        )));
        assert!(decide(false, &overrides, TerminalPaste::Always, || Some(
            "firefox".into()
        )));
        assert!(!decide(false, &overrides, TerminalPaste::Never, || Some(
            "kitty".into()
        )));
    }

    #[test]
    fn live_overrides_normalize_app_ids() {
        let shared = share_overrides(BTreeMap::new());
        store_overrides(
            &shared,
            BTreeMap::from([("Herdr-App".into(), TerminalPaste::Always)]),
        );
        assert!(decide(
            false,
            &shared.read().unwrap(),
            TerminalPaste::Never,
            || Some("herdr-app".into())
        ));
    }

    #[test]
    fn a_failed_settings_read_keeps_the_stored_choice() {
        let shared = share(TerminalPaste::Always);
        store_if_known(&shared, None);
        assert_eq!(load(&shared), TerminalPaste::Always);
        store_if_known(&shared, Some(TerminalPaste::Auto));
        assert_eq!(load(&shared), TerminalPaste::Auto);
    }

    #[test]
    fn the_shared_setting_round_trips() {
        let shared = share(TerminalPaste::Never);
        assert_eq!(load(&shared), TerminalPaste::Never);
        for setting in [
            TerminalPaste::Always,
            TerminalPaste::Auto,
            TerminalPaste::Never,
        ] {
            store(&shared, setting);
            assert_eq!(load(&shared), setting);
        }
    }
}
