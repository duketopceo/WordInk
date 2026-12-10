#!/usr/bin/env bash
set -euo pipefail

root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
. "$root/scripts/macos-signing.sh"
# HEX_TEST_BUILD=1 builds the CI test app: ad-hoc signed, under its own
# name and bundle ID so it installs beside the released WordInk and never
# touches its permissions; it never checks for updates.
# HEX_LOCAL_BUILD=1 marks a build made from a checkout for its owner's own
# machine (Developer ID signed as usual): it shows "Local build · updates off"
# with its commit and never checks for or offers updates.
# HEX_RELEASE_UNSIGNED=1 builds the release app (WordInk, io.github.duketopceo.wordink)
# ad-hoc signed. It needs only HEX_VERSION (the release version, from the tag)
# and no credentials or other repository files; the release workflow zips the
# result as wordink-<version>-macos-arm64.zip for install-macos.sh.
if [ "${HEX_RELEASE_UNSIGNED:-}" = 1 ]; then
  : "${HEX_VERSION:?Set HEX_VERSION to the release version}"
  team_id=
  identity=-
  app_name=WordInk
  bundle_id=io.github.duketopceo.wordink
elif [ "${HEX_TEST_BUILD:-}" = 1 ]; then
  team_id=
  identity=-
  app_name="WordInk Test"
  bundle_id=io.github.duketopceo.wordink.test
else
  team_id=${HEX_TEAM_ID:?Set HEX_TEAM_ID to the Apple Developer signing team}
  identity=$(hex_codesign_identity "$team_id")
  app_name=WordInk
  bundle_id=io.github.duketopceo.wordink
fi
entitlements="$root/packaging/macos/wordink.entitlements"
# Every build carries the `capture` experiment (dormant until enabled), with
# Scrawl's `scrawl-helper` beside `wordink`, where the engine looks for it.
# crates/capture/build.rs compiles the helper from crates/capture/helper into
# <target dir>/release.
# Where cargo puts its output: CARGO_TARGET_DIR, else the workspace target.
if [ -n "${CARGO_TARGET_DIR:-}" ]; then
  case "$CARGO_TARGET_DIR" in
    /*) target_dir=$CARGO_TARGET_DIR ;;
    *) target_dir=$PWD/$CARGO_TARGET_DIR ;;
  esac
else
  target_dir=$(cargo metadata --no-deps --format-version 1 --manifest-path "$root/Cargo.toml" | jq -r .target_directory)
fi
[ -n "$target_dir" ] && [ "$target_dir" != null ] || { echo "Could not find cargo's target directory." >&2; exit 1; }
icon_output="$target_dir/AppIcon.assets"
icon_info="$target_dir/AppIcon-info.plist"
version=$(hex_version "$root")
build_number=$(hex_build_number "$version")
bundle_name="$app_name.app"
executable_name=wordink

bundle="$target_dir/app/$bundle_name"
executable="$bundle/Contents/MacOS/$executable_name"

sign() {
  if [ "$identity" = - ]; then
    codesign --force --sign - "$@"
  else
    codesign --force --timestamp --options runtime --sign "$identity" "$@"
  fi
}

export MACOSX_DEPLOYMENT_TARGET=15.0
# Cargo may run through a wrapper that does not forward the environment, so build-time variables also travel as --config.
env_args=()
if [ "${HEX_LOCAL_BUILD:-}" = 1 ]; then
  HEX_COMMIT=$(git -C "$root" rev-parse HEAD 2>/dev/null || printf '%s' "${HEX_COMMIT:-}")
elif [ -z "${HEX_COMMIT:-}" ] && [ "${HEX_TEST_BUILD:-}" = 1 ]; then
  HEX_COMMIT=$(git -C "$root" rev-parse --short=7 HEAD 2>/dev/null || true)
fi
for name in HEX_LOCAL_BUILD HEX_TEST_BUILD HEX_COMMIT HEX_BUILD_CHANNEL; do
  value=${!name:-}
  if [ -n "$value" ]; then
    case "$value" in
      *\'*) echo "$name must not contain a single quote" >&2; exit 1 ;;
    esac
    env_args+=(--config "env.$name='$value'")
  fi
done
# The helper's embedded Info.plist names the app, not Scrawl.
SCRAWL_HELPER_PLIST="$root/packaging/macos/scrawl-helper-Info.plist" \
  cargo build --locked --release ${env_args[@]+"${env_args[@]}"} --manifest-path "$root/Cargo.toml"
helper="$target_dir/release/scrawl-helper"
ensure_scrawl_helper() {
  if [ -f "$helper" ]; then
    return 0
  fi
  while IFS= read -r candidate; do
    [ -n "$candidate" ] || continue
    if [ "$candidate" = "$helper" ]; then
      return 0
    fi
    install -m 755 "$candidate" "$helper"
    return 0
  done < <(find "$target_dir" -name scrawl-helper -type f ! -path '*/app/*' 2>/dev/null)
  return 1
}
if ! ensure_scrawl_helper; then
  cargo clean -p scrawl-capture --manifest-path "$root/Cargo.toml"
  SCRAWL_HELPER_PLIST="$root/packaging/macos/scrawl-helper-Info.plist" \
    cargo build --locked --release -p scrawl-capture --features helper,screen --manifest-path "$root/Cargo.toml"
  ensure_scrawl_helper
fi
[ -f "$helper" ] || { echo "::error::scrawl-helper is missing at $helper (built by scrawl-capture build.rs, not a cargo bin)" >&2; exit 1; }
rm -rf "$bundle"
mkdir -p "$bundle/Contents/MacOS" "$bundle/Contents/Resources" "$bundle/Contents/Library"
cp "$target_dir/release/wordink" "$executable"
cp "$helper" "$bundle/Contents/MacOS/scrawl-helper"
cp "$root/app/Info.plist" "$bundle/Contents/Info.plist"
cp "$root/LICENSE" "$root/THIRD_PARTY_NOTICES.md" "$bundle/Contents/Resources/"
HEX_VERSION="$version" HEX_BUILD_NUMBER="$build_number" HEX_TEAM_ID="$team_id" HEX_CODESIGN_IDENTITY="${identity#-}" HEX_SKIP_INSTALL_SCRIPT=1 \
  "$root/scripts/build-hex-microphone-driver.sh" "$bundle/Contents/Library" >&2
/usr/libexec/PlistBuddy -c "Set :CFBundleShortVersionString $version" "$bundle/Contents/Info.plist"
/usr/libexec/PlistBuddy -c "Set :CFBundleVersion $build_number" "$bundle/Contents/Info.plist"
/usr/libexec/PlistBuddy -c "Set :CFBundleIdentifier $bundle_id" "$bundle/Contents/Info.plist"
/usr/libexec/PlistBuddy -c "Set :CFBundleExecutable $executable_name" "$bundle/Contents/Info.plist"
plutil -replace CFBundleName -string "$app_name" "$bundle/Contents/Info.plist"
plutil -replace CFBundleDisplayName -string "$app_name" "$bundle/Contents/Info.plist"
# Links into the playground (src/rune_ui/story_link.rs registers `hex`, or
# `hex-test` for a test build, so the scheme names stay as the code has them).
url_scheme=hex
[ "${HEX_TEST_BUILD:-}" = 1 ] && url_scheme=hex-test
/usr/libexec/PlistBuddy -c "Set :CFBundleURLTypes:0:CFBundleURLName $bundle_id" "$bundle/Contents/Info.plist"
/usr/libexec/PlistBuddy -c "Set :CFBundleURLTypes:0:CFBundleURLSchemes:0 $url_scheme" "$bundle/Contents/Info.plist"
# The helper mirrors a cabled iPhone as a camera; macOS asks on the app's behalf.
plutil -replace NSCameraUsageDescription -string "WordInk mirrors and records a cabled iPhone's screen for a capture." "$bundle/Contents/Info.plist"
# No user-visible string may still name the upstream app.
"$root/scripts/check-info-plist-strings.sh" "$bundle/Contents/Info.plist"
rm -rf "$icon_output"
mkdir -p "$icon_output"
xcrun actool "$root/app/AppIcon.icon" \
  --compile "$icon_output" \
  --platform macosx \
  --minimum-deployment-target 15.0 \
  --app-icon AppIcon \
  --standalone-icon-behavior all \
  --output-partial-info-plist "$icon_info" \
  --output-format human-readable-text \
  --warnings \
  --notices >&2
cp "$icon_output/AppIcon.icns" "$icon_output/Assets.car" "$bundle/Contents/Resources/"

sign "$bundle/Contents/Library/HexMicrophone.driver"
# WordInk runs it only to decode the capture's movie, which needs no
# entitlement; anything it touches is attributed to WordInk, its responsible
# process.
sign --identifier "$bundle_id.scrawl-helper" "$bundle/Contents/MacOS/scrawl-helper"
sign --entitlements "$entitlements" "$bundle"
codesign --verify --deep --strict --verbose=2 "$bundle"
echo "$bundle"
