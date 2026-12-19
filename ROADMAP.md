# WordInk Roadmap

WordInk is one desktop app (`apps/desktop`, based on [Hex](https://github.com/anomalyco/hex) by Anomaly, MIT) for Linux, Windows and macOS. Version 1.0.0 is released (`desktop-v1.0.0`, 2026-11-03) for Linux x86_64 and aarch64, macOS arm64 and Windows x64, with subsequent updates through the 1.0.4 Hex v3.5.2 sync (#187, #201). The 1.0 release plan, [`docs/plans/2026-11-02-1907-feat-wordink-1-0-release-plan.md`](docs/plans/2026-11-02-1907-feat-wordink-1-0-release-plan.md), is `status: done`. Earlier plans are in [`docs/archive/`](docs/archive/) or marked `status: done`.

This page lists themes, not tickets. "Done" means merged to `master`.

## Direction

- **Groq by default.** Bring your own Groq key and dictation works. A local Parakeet model needs no key.
- **Open source, no telemetry, no WordInk servers.** MIT licensed. The only opt-in is "Copy diagnostics"; download counts come from GitHub.
- **Linux on any Wayland desktop**, **Windows**, and **macOS on Apple silicon**.
- **`wordink-dictd` stays** (Python, `sdks/python`) until the desktop app is verified as its replacement on each OS.
- **Separate products, not merged into the app:** the web SDK (`packages/*`) and the gateway (`packages/server`).

## Next

- [ ] Find the roughly 9 s of app overhead on Groq requests.
- [ ] Pick the top three OpenRouter engines per use: dictation (Groq turbo, MAI-Transcribe 2, hosted Parakeet v3) and meetings (Nemotron 3.5, Voxtral Small 3, MAI-Transcribe 2).
- [ ] Show Groq quota in the app.
- [ ] Larger chunks for cloud meeting transcription.
- [ ] A Compare engines screen, building on `wordink compare`.
- [ ] Publish the `@wordink/*` packages to npm — code ready (#177); blocked on the owner's npmjs.com setup (`@wordink` org, trusted publishing for `release.yml`, then `NPM_PUBLISH_ENABLED=true`). Plan: [`docs/plans/2026-11-03-1800-feat-sdk-and-omarchy-plugin-plan.md`](docs/plans/2026-11-03-1800-feat-sdk-and-omarchy-plugin-plan.md).
- [ ] Apple Neural Engine Parakeet engine for Apple Silicon Linux. Plan: [`docs/plans/2026-11-04-1230-feat-ane-parakeet-engine-plan.md`](docs/plans/2026-11-04-1230-feat-ane-parakeet-engine-plan.md).

## Later

- [ ] Signed macOS (notarization) and Windows (Authenticode) builds. Both need paid accounts.
- [ ] Self-hosted release runners.
- [ ] Vocabulary generation during onboarding.
- [ ] Live-API hardening for OpenAI and Deepgram in the web SDK; stronger local engines in the browser SDK.

## Platform support

| Item | Status | Notes |
|---|---|---|
| Linux x86_64, aarch64 (Wayland; glibc 2.39+, OpenSSL 3) | Shipped (1.0.x) | `install.sh` one-liner; ed25519-verified; in-place self-updating with signed SHA256SUMS (#186) |
| macOS, Apple silicon | Shipped (1.0.x) | `install-macos.sh` one-liner (`WordInk.app` in `~/Applications`); unsigned, not notarized; in-place updates with signed SHA256SUMS (#186) |
| Windows x64 | Shipped (1.0.x) | `install.ps1` one-liner (per-user); unsigned (SmartScreen warns); authenticated in-place updates (#183) |
| iOS | External (Hex) | Use [Hex on the App Store](https://apps.apple.com/us/app/hex-voice-dictation-keyboard/id6836837368) (separate app by Anomaly); WordInk's earlier app is preserved on `archive/ios-2026-11-03` (#174) |
| Web (`packages/*`) | Planned | Separate product; `<wordink-mic>` and React; packaged for npm (#177), not published yet |
| `wordink-dictd` (`sdks/python`) | Shipped (legacy) | Still works on Linux, Windows and macOS (`examples/*-dictation`) |

## Engines

| Item | Status | Notes |
|---|---|---|
| Groq `whisper-large-v3-turbo` | Done | Desktop app, `wordink-dictd`, gateway, web relay. Default when a Groq key is set |
| OpenRouter | Done | Desktop app. Audio-chat models and the transcription endpoint (29 models, including MAI-Transcribe 2 and Nemotron 3.5), Connect OpenRouter (#171), with p50/p95 latency in Usage |
| Parakeet (local, no key) | Done | Desktop app. v3 is the installed default (#179); Parakeet Unified stays offered as the fastest English model. GPU through Vulkan on Linux |
| OpenAI transcription, Deepgram | Done | Gateway, web relay; live-API check still to do |
| Moonshine (in the browser, offline) | Done | `@wordink/local` |

## Plans

| Item | Status | Notes |
|---|---|---|
| [WordInk one app](docs/plans/2026-11-02-0136-feat-wordink-one-app-plan.md) | Done | Hex base, Voxtype parity, open-source ready (PR #111) |
| [Desktop settings bug fixes](docs/plans/2026-11-02-1240-fix-desktop-settings-bugs-plan.md) | Done | GUI test report fixes (PRs #119, #121) |
| [WordInk desktop 1.0.0 release](docs/plans/2026-11-02-1907-feat-wordink-1-0-release-plan.md) | Done | Released `desktop-v1.0.0` (2026-11-03) |
| [SDK and Omarchy bar plugin](docs/plans/2026-11-03-1800-feat-sdk-and-omarchy-plugin-plan.md) | In progress | Packaging and plugin landed (#177, #178); awaiting owner npmjs.com org setup |
| [Apple Neural Engine Parakeet engine](docs/plans/2026-11-04-1230-feat-ane-parakeet-engine-plan.md) | Planned | Resident worker for Apple Silicon Linux (`mlx-omarchy-parakeet`) |
| [Open work, onboarding auto-detect and release readiness](docs/plans/2026-11-05-2134-feat-wordink-open-work-and-onboarding-autodetect-plan.md) | In progress | Release readiness (#166), cancel parity (#167), onboarding auto-detect (#168) merged; remaining owner-gated items open |
| [Restore cloud dictation dispatch](docs/plans/2026-11-26-001-fix-cloud-dictation-dispatch-plan.md) | Landed | Restored cloud dictation dispatch lost in the Hex v3.4.0 sync (#181) |
| [Per-app paste chord overrides](docs/plans/2026-11-29-001-feat-per-app-paste-plan.md) | Landed | Per-app paste chord overrides and Linux Auto terminal detection (#188) |

## Done so far

- [x] **Desktop app 1.0 line.** App merged (#111), terminal auto-paste (#126), usage stats (#123), vocabulary suggestions (#125), copy diagnostics and download counts (#132), Bluetooth earbuds and clean mic names (#134), shorter first run (#138), FLAC uploads and `wordink compare` (#143), developer-mode debug logs, coded errors and earbud reliability (#139), OpenRouter transcription engine and p50/p95 latency (#142), cross-OS installers and release workflow.
- [x] **Foundation.** Monorepo tooling, CI, docs site with live demo, open-source basics.
- [x] **Web SDK.** `@wordink/core`, `<wordink-mic>`, `useDictation`, the credential relay. Packaged for npm (LICENSE, install lines, changeset in #177).
- [x] **Local API and desktop client.** `local-api.md` documents the app's owner-only loopback API; `@wordink/desktop` is a typed Node client for it (`packages/desktop`).
- [x] **Omarchy bar plugin.** `io.github.duketopceo.wordink` in omarchy-plugins (state icon, click to dictate, engine/mic/usage panel); standalone repo `duketopceo/omarchy-wordink`.
- [x] **Gateway.** `wordink-gateway`: OpenAI-compatible endpoint, provider fallback, per-device tokens, runtime vocabulary.
- [x] **Python tooling.** `wordink` CLI and `wordink-mcp`; `wordink-dictd`.
- [x] **Post-1.0 desktop polish and Hex syncs.** Release readiness (#166), cancel parity and translations (#167), onboarding auto-detect (#168), Pen and Signal web UI alignment (#170), Meeting button / hardware-smart defaults / Connect OpenRouter (#171), 1.0.2 changelog (#172), `wordink` logging target (#173), one download per platform and Hex iOS pointer (#174), clearer release asset naming (#175), Hex v3.4.0 sync (#176), Parakeet v3 installed local default (#179), cloud dictation dispatch restored (#181), Gemma 4 text-cleanup Track 1 (#182), authenticated in-place Windows updates (#183), Linux idle dictation loop fix (#185), in-place Linux and macOS signed SHA256SUMS updates (#186), Hex v3.5.2 sync (#187) and 1.0.4 changelog (#201), per-app paste chord overrides and Linux Auto terminal detection (#188), Windows `--version` CI check (#197) and signed release checks (#198).

Background: [`docs/research/2026-10-10-landscape.md`](docs/research/2026-10-10-landscape.md), [`DESIGN.md`](DESIGN.md).
