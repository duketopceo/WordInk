---
title: "fix: Clean up WordInk desktop release assets"
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-plan-bootstrap
execution: code
date: 2026-12-07
---

## Goal Capsule

- **Objective:** A person landing on the WordInk Releases page can pick their platform and download in one step, and the Releases list shows only meaningful entries.
- **Means:** Keep the single-release-per-tag pipeline; document and enforce the existing human-facing vs machine-asset split, and remove stale draft releases (KTD1, KTD2).
- **Authority:** this plan > repo conventions in `apps/desktop/AGENTS.md` and `apps/desktop/docs/releasing.md` > upstream Hex conventions.
- **Stop conditions:** any change that breaks the updater's asset URLs, the installers' `releases/latest/download/` fetches, `check-release-files.sh`'s exact-set check, or the draft-vs-SHA256SUMS verification in `.github/workflows/desktop-release.yml`.
- **Execution profile:** one PR, branch from `master` (not `sync/hex-v3.5.2`). `ce-work`/`lfg` ships it; the release-list deletions run via `gh` during execution, not in CI.

## Product Contract

### Summary

WordInk desktop `desktop-v1.0.3` (latest) already ships the clean naming scheme: `WordInk-for-*` human installers, `wordink-package-*` debs/rpms, versioned `wordink-<v>-*` updater payloads, installers, manifests, and SHA256SUMS — 28 assets total, with a "Download" table in the release notes that routes humans to the installer/package assets and explains the rest are for the updater. What remains is housekeeping: two stale draft releases clutter the Releases list, `docs/releasing.md` documents every asset name but not the human-vs-machine grouping a newcomer needs, and a few older published releases still carry the pre-1.0.3 messy naming.

### Problem Frame

The user installed WordInk on a friend's computer from `desktop-v1.0.2`, which had 24 assets in four naming styles (`wordink_amd64.deb`, bare `wordink-1.0.2-linux-x64` binaries, `WordInk-linux-x86_64.AppImage`, `.sig` files, zips, scripts, metadata). The complaint: no clean per-platform separation. Investigation shows v1.0.3 already fixed the naming and added the Download table — but the Releases list still shows 10 entries including two unpublished drafts, and while `docs/releasing.md` documents every asset name, it never spells out the human-facing vs machine-facing grouping a newcomer needs, so the next release can regress.

### Requirements

- **R1.** The Releases list contains no stale draft or superseded-unpublished releases; every listed release is a published final or prerelease.
- **R2.** `docs/releasing.md` (repo root — the WordInk desktop runbook, not the upstream `apps/desktop/docs/releasing.md`) extends its existing "What a release contains" section with the human-facing vs machine-facing grouping and the known platform-coverage gaps.
- **R3.** Published release history (1.0.0–1.0.3 finals and their RCs) is not deleted; only unpublished drafts are removed.
- **R4.** No asset required by the updater, installers, signing, or smoke jobs is renamed or removed.

### Success Criteria

- `gh release list` shows only published releases (no `Draft` entries).
- The latest release's assets remain exactly the set `check-release-files.sh` + `compat-asset-aliases.sh` + manifests define (28 files for a final, verified via `gh release view desktop-v1.0.3` at execution time).
- A reviewer can answer "which asset does a Linux ARM64 user download?" from `docs/releasing.md` alone.

### Scope Boundaries

**Deferred to Follow-Up Work:**

- Windows ARM64 and macOS Intel build legs — the release matrix has no `windows-arm64` or `macos-x64` target; adding them is a build-pipeline feature, tracked separately (Tallyline follow-up).
- In-app updater reaching production releases / config-through-updates — separate roadmap items (TLY-632, TLY-633).
- The 4 legacy compat aliases (`WordInk-macos-arm64.dmg`, `WordInk-Setup-windows-x64.exe`, `WordInk-linux-{x86_64,aarch64}.AppImage`) stay until installs on ≤1.0.2 age out; removal is a future decision, not this plan.

**Outside this product's identity:** restructuring the updater protocol or splitting machine assets into a second release — rejected: the updater, installers, and smoke jobs all resolve assets on the same tag, and GitHub Releases has no asset folders; the Download table is the human interface.

### Assumptions

- Deleting the two draft releases (`desktop-v1.0.2-rc.2`, `desktop-v1.0.3-rc.2`) is safe: drafts are unpublished, their assets never served `releases/latest/download/` or `releases/download/<tag>/` to users.
- Old published releases keep their messy 1.0.0–1.0.2 asset names; rewriting published release assets would break `releases/download/desktop-vX/` links and is out of scope.

## Planning Contract

### Key Technical Decisions

- **KTD1.** Single release per tag is kept; the human/machine split lives in the release-notes Download table (`apps/desktop/scripts/prepend-release-download-table.sh`) and is documented, not enforced by asset layout. (session-settled direction: user asked for "cleanly named and cleanly separated" — the existing `WordInk-for-*`/`wordink-package-*` naming plus the Download table is the separation GitHub Releases can express.)
- **KTD2.** Cleanup of the Releases list is a one-time `gh release delete` of draft entries executed during this work, not a workflow change — there is no CI path that creates drafts except the release pipeline itself, which already gates drafts behind smoke tests.
- **KTD3.** No asset renames: every current name is load-bearing — `wordink-<v>-linux-*` + `.sig` are updater download targets (`write-manifest.sh`), `.zip`s are the unsigned-platform updater payloads (`src/updater/macos.rs` unpacks the macOS zip), tarballs are fetched by `install.sh`, `install.*` scripts are the `releases/latest/download/` entry points, `SHA256SUMS(.sig)`/`stable.json`/`dev.json` are read by installers and the updater, and the 4 legacy aliases serve ≤1.0.2 updaters (`compat-asset-aliases.sh`).

### High-Level Technical Design

Not applicable — no new components; the work is docs plus two `gh` deletions.

### Assumptions (planning-time)

- `gh` is authenticated with delete access to `duketopceo/WordInk` releases (verified implicitly by `gh release list`/`view` working; delete permission confirmed at execution).
- Branch base is `master`; `ROADMAP.md`'s uncommitted local edits stay out of this PR.

## Implementation Units

### U1. Remove stale draft releases

**Goal:** The Releases list shows only published releases.
**Requirements:** R1, R3
**Dependencies:** none
**Files:** none (GitHub-side operation via `gh release delete`)
**Approach:**
1. `gh release list` to confirm current entries; delete `desktop-v1.0.2-rc.2` and `desktop-v1.0.3-rc.2` (both `Draft`).
2. Re-list and confirm zero `Draft` rows remain; published finals/RCs untouched.
**Test scenarios:**
- After deletion, `gh release list --limit 20` contains no `Draft` entries and still contains `desktop-v1.0.0` through `desktop-v1.0.3` plus their published RCs.
- `gh release view desktop-v1.0.3 --json assets` still returns the full asset set observed before deletion (28 assets at plan time; re-verify the count first).
**Verification:** `gh release list` output reviewed; latest release asset count unchanged.

### U2. Document the release asset taxonomy

**Goal:** `docs/releasing.md` tells a maintainer (or agent) which assets are human downloads vs machine payloads and which names are contractual.
**Requirements:** R2, R4
**Dependencies:** none
**Files:**
- `docs/releasing.md` (modify — extend the existing "What a release contains" section; this is the WordInk desktop runbook. Do NOT touch `apps/desktop/docs/releasing.md`, which is the inherited upstream Hex runbook.)
- `apps/desktop/packaging/linux/release-asset-names.sh` (reference only — source of truth for names)
**Approach:**
1. Extend the existing asset table's surrounding prose (after the naming-rationale paragraph, before the backward-compatibility note) with a short "which assets are for people vs machines" grouping: human downloads (`WordInk-for-*` ×4, `wordink-package-*` ×4), one-line installers (`install.*` ×3), updater/installer payloads (versioned `wordink-<v>-*` binaries, `.sig`s, `.zip`s, `.tar.gz`s), integrity/metadata (`SHA256SUMS`, `SHA256SUMS.sig`, `stable.json`, `dev.json`, SBOM), and the 4 compat aliases. Do not duplicate the per-file table — reference it.
2. Add a coverage-gaps note: no Windows ARM64 or macOS Intel build exists today; name it as a known limitation pointing to the follow-up item, not a defect.
3. Keep every existing name and rule in the section verbatim; this is additive prose only.
**Test scenarios:**
- `Test expectation: none -- documentation-only unit; verification is reviewer readability and name accuracy against `release-asset-names.sh`.`
**Verification:** Section renders correctly in markdown; every asset name mentioned matches `release-asset-names.sh` and `check-release-files.sh` exactly (diff the two lists mentally/programmatically during review).

## Verification Contract

- `gh release list` shows no drafts (U1 outcome).
- `gh release view desktop-v1.0.3 --json assets --jq '.assets | length'` still equals the pre-deletion count (28 at plan time; confirm before deleting).
- `cargo`/workflow untouched — no Rust or YAML changes, so no build/test gate beyond markdown lint if the repo has one (`pnpm`/docs checks are unaffected; `apps/desktop` shell scripts are unmodified).
- Docs accuracy check: every name in the new taxonomy section appears verbatim in `release-asset-names.sh` or `check-release-files.sh`.

## Definition of Done

- U1 and U2 complete; `gh release list` clean; `docs/releasing.md` documents the human-vs-machine grouping and coverage gaps.
- PR opened against `master` with a body explaining: naming scheme already shipped in 1.0.3, this PR removes stale drafts and documents the contract.
- No changes to `.github/workflows/`, `packaging/` scripts, `src/updater*`, or any asset names — diff contains only `docs/releasing.md` (plus this plan file if committed under `docs/plans/`).
- `ROADMAP.md` TLY-631 checkbox updated only if the repo convention calls for it in the same PR; otherwise noted in the PR body for the owner.
- Abandoned-attempt code: none expected; if any draft-edit experiments touch other files, revert them before commit.
