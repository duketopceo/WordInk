# Per-App Paste Chord Overrides + Linux Auto Terminal Detection

## Problem Frame

Dictating into a terminal on omarchy-max (Hyprland, Wayland) transcribes correctly but never pastes: the text lands on the clipboard (CopyQ item 1 captured it) and the focused window ignores the injected chord. Live evidence from the running `wordink service` (1.0.2, `~/.local/share/wordink/logs/debug.log`):

```
INFO output.paste pasted method=wtype terminal_setting=Auto bytes=65 ok=true
```

Two distinct gaps, one user-visible failure:

1. **Linux `Auto` never sees the focused app.** `linux/paste.rs` resolves the terminal-paste decision with `|| None` in both call sites (`pastes_with_shift()` ~line 459, `send_paste`'s `resolve` ~line 557). `context::focused_app_id()` exists, documented as "for choosing the paste shortcut" (`linux/context.rs:75-83`), but is dead code — nothing calls it. Under Auto the resolver always returns `false` → Ctrl+V is sent → terminals (and TUI apps like `herdr-app`, `org.omarchy.agent`) ignore it. Windows already does this correctly: `windows/paste.rs:206-216` feeds `foreground_process_stem()` into `terminal_paste::paste_with_shift`.
2. **No per-app escape hatch.** `is_terminal()` matches a hardcoded `TERMINALS` list (`terminal_paste.rs`). Apps that need Ctrl+Shift+V but aren't terminal emulators (Luke's `herdr-app`, `org.omarchy.agent`, future agent TUIs) have no way to opt in except global `Always`, which then breaks apps that treat Ctrl+Shift+V as paste-plain-text or something else.

User requirement (verbatim intent): keep SUPER+V-style paste as the universal default; per-app special config where an app needs a different chord — "a whole function for dictating per app when special config needed; in herdr it realizes you need shift."

## Non-Goals

- macOS (Cmd+V is universal there; `terminal_paste` is a Linux/Windows surface).
- Changing the `DictationFlavour::TerminalPaste` hotkey semantics — the explicit hotkey keeps forcing shift and outranks every setting.
- Per-app settings beyond the paste chord (transformations already live in `dictation_processing.modes`; a general per-app dictation profile is deferred — this plan builds the paste leg only).
- `PLAIN_PASTE_STEMS` behavior changes on Windows.
- Retro-fitting the migration onto installed 1.0.2 builds (deployment note below covers the free upgrade fix).

## Assumptions & Observed Facts

- `context::focused_app_id()` works under Hyprland: omarchy-max dictation history records `application: "herdr-app"` / `"org.omarchy.agent"` / `"grok-bot"`, so the app_id plumbing (`context::capture` → `wayland_focused_window`) is proven on the target machine.
- `terminal_paste` is already a registered setting (`control/settings/registry.rs:740`, Kind::Choice auto/always/never, "Linux and Windows").
- `Kind::Json` exists in the registry — a map-shaped setting needs no new kind.
- Omarchy's `settings.json` has legacy `paste_with_shift: true` and no `terminal_paste` key; master's `migrate_legacy_terminal_paste` (`app_settings/persistence.rs:172`, unconditional at load) upgrades that to `Always` — so any master build installed there becomes "Ctrl+Shift+V everywhere" immediately. That's a blunt-but-working stopgap until overrides land; noted, not relied on.
- The paste path is `linux/dictation.rs:249` → `paster.paste(&text, flavour.terminal_paste())` → `paste_as` → `send_paste(mime, bytes, shift)`; `send_paste` computes `shift || resolve()` where `resolve()` reads the shared `paste_with_shift` atomic. Settings updates flow through `terminal_paste::store_if_known` at `linux/dictation.rs:621` (Linux) and `store` at `windows/dictation.rs:371`.
- `pastes_with_shift()` (paste.rs:458) is consulted by `typed_text` job admission (typed-text refuses to run while shift-paste is on because it can't drive Ctrl+Shift+V replacement). Its `|| None` must get the same focused-app fix or typed-text gating stays inconsistent with actual paste behavior.

## Design

### Shared resolution point

All chord decisions collapse into one pure function in `terminal_paste.rs`:

```rust
fn decide(
    flavour_shift: bool,           // explicit TerminalPaste dictation hotkey
    overrides: &BTreeMap<String, TerminalPaste>,
    setting: TerminalPaste,
    focused_app: Option<&str>,     // lowercased app_id/stem
) -> bool {
    if flavour_shift { return true; }              // explicit per-capture intent wins
    let app = focused_app.map(str::to_lowercase);
    let mode = app.as_deref()
        .and_then(|a| lookup(overrides, a))
        .copied()
        .unwrap_or(setting);
    match mode {
        TerminalPaste::Always => true,
        TerminalPaste::Never => false,
        TerminalPaste::Auto => app.is_some_and(|a| is_terminal(&a)),
    }
}
```

`lookup` matches the app_id's full string plus its space-separated parts (X11 `WM_CLASS` "class instance" form), same convention as `is_terminal`. An override of `auto` deletes the entry's effect — recorded only because `hex settings` round-trips it; harmless to keep.

### Settings shape

```json
"terminal_paste_overrides": { "herdr-app": "always", "org.omarchy.agent": "always" }
```

- `app_settings.rs`: `pub terminal_paste_overrides: BTreeMap<String, TerminalPaste>` (serde default, skip-if-empty). Lowercase keys normalized at write (registry setter) and at load (defensive `BTreeMap` rebuild).
- Registry: new `key("terminal_paste_overrides", Kind::Json, "...")` so `hex settings set terminal_paste_overrides '{"herdr-app":"always"}'` works; JSON body also accepts a string list `["herdr-app"]` → `always` shorthand (one-line desugar, keeps the common case ergonomic). Reject unknown values.
- Live sharing: `Arc<RwLock<BTreeMap<String, TerminalPaste>>>` beside the existing `Arc<AtomicU8>` — `terminal_paste::share_overrides`/`store_overrides`/`load_overrides`. Updated at the same propagation sites as the atomic (Linux `dictation.rs:621`, Windows `dictation.rs:371`, app reconfigure paths).

### Wiring

- Linux `send_paste`'s `resolve()` and `pastes_with_shift()`: replace `|| None` with `crate::linux::context::focused_app_id` and consult the shared override map via `decide`. `send_paste` signature grows the `flavour_shift` it already receives; `pastes_with_shift()` calls `decide(false, ...)`.
- Linux `LinuxPaster::new` gains the overrides handle; `windows::paste` gains the same map and calls `decide` with `stem` (keeping `paste_with_shift_into`'s `PLAIN_PASTE_STEMS` guardrail ahead of/over the override? — No: explicit user override outranks the compiled guardrail; `PLAIN_PASTE_STEMS` stays consulted only when no override names the stem. Document this precedence.)
- `terminal_paste::paste_with_shift` (existing 2-arg fn) is retained as `decide`'s Auto leg — or folded in; pick whichever minimizes churn at review.

## Units

### U1 — Linux Auto focused-app wiring (bug fix)

- `paste.rs`: `send_paste` resolve → `focused_app_id()`; `pastes_with_shift()` → same.
- Tests: unit-test `decide`/resolver with a fake focused-app source (the call sites take a closure today — keep it, inject `focused_app_id`); verify Auto + `"ghostty"` → true, Auto + `"herdr-app"` → false, Auto + `None` → false.
- DoD: on Wayland, dictating into a real terminal emulator with `terminal_paste=auto` sends Ctrl+Shift+V (code-verified via chord path; live verify is device-dependent, recorded as such).

### U2 — `terminal_paste_overrides` setting + Linux enforcement

- `app_settings.rs` field + normalization at load; `registry.rs` `Kind::Json` key + validation; `terminal_paste` shared map; Linux propagation + `decide` integration.
- Tests: settings round-trip (map field serde), registry set/get with the list shorthand, `decide` precedence table (flavour > override > global auto > global always/never; override `never` suppresses `Always`).
- DoD: `hex settings set terminal_paste_overrides '{"herdr-app":"always"}'` persists, and a dictation whose focused app is `herdr-app` resolves shift under a recorded/test resolver.

### U3 — Windows parity

- `WindowsPaster` gains the map; `decide` used with `foreground_process_stem()`; `PLAIN_PASTE_STEMS` applies only absent an override.
- Tests: extend existing `paste_with_shift_into`/`shift_paste` test surface for override precedence.
- DoD: `windows/dictation.rs` propagation compiles under the Windows leg; unit tests pass on macOS (logic is non-cfg).

### U4 — Docs, feature map, migration note

- `docs/features/dictation.md` (or the output/paste feature file if one exists — check `docs/features/README.md`): Auto detection per OS, override map syntax + precedence, the TerminalPaste hotkey's continued supremacy, note that `Always`/`Never` live outside Labs while the hotkey is Labs-gated (Linux).
- AGENTS.md architecture section: one line on `terminal_paste` shared state + `decide` if the file's module map names these surfaces (check `docs/features/` index first per the map rule).
- Record: upgrading omarchy-max past the `migrate_legacy_terminal_paste` boundary flips its `paste_with_shift:true` file to `Always` — expected, and the override map is the intended replacement for per-app granularity.
- DoD: map entry updated in the same PR (repo rule).

## Verification

- `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test -p hex` (engine + settings + paste tests). Linux/Windows cfg surfaces verified by CI `desktop.yml` legs, as before.
- Live verification on omarchy-max is out of band: after install, `hex settings set terminal_paste_overrides '{"herdr-app":"always"}'` + a dictation into herdr should paste; debug.log should show `terminal_setting` resolving shift for that app.

## Deferred

- General per-app dictation profiles (mic gain, model, mode per app) — this plan adds only the paste-chord leg; the `decide` signature and settings namespace leave room.
- UI surface for overrides (settings file/`hex settings` only this pass; a Settings › Output row can follow if wanted).
- `PLAIN_PASTE_STEMS`/`TERMINALS` list refresh (e.g., whether `herdr-app`-class agent TUIs deserve compiled entries) — overrides cover it without a release.
