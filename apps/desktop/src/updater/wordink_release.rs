//! WordInk release authenticity: Ed25519-signed `SHA256SUMS` with the pinned
//! release key (`wordink.sha256sums.v1`). Shared by Windows, Linux, and macOS
//! updaters before any release artifact is staged or executed.

use std::io::Read;
use std::path::Path;
use std::time::Duration;

use color_eyre::eyre::{Result, WrapErr, bail, eyre};
use ed25519_dalek::{Signature, VerifyingKey};
use sha2::{Digest, Sha256};

use super::protocol::{Target, is_version_name};

/// Raw public key from `packaging/linux/wordink-signing.pub`.
pub const RELEASE_KEY: [u8; 32] = [
    0xba, 0x92, 0x2b, 0x68, 0x3b, 0x90, 0x15, 0x9b, 0xa7, 0xf5, 0xbe, 0x19, 0x1a, 0x52, 0xf9, 0x3f,
    0xa8, 0xfd, 0x92, 0x55, 0x4e, 0x38, 0x59, 0x97, 0x4f, 0x36, 0x8f, 0x36, 0xec, 0x64, 0x28, 0x07,
];

pub const SUMS_MESSAGE_PREFIX: &str = "wordink.sha256sums.v1\n";
pub const MAX_SUMS_BYTES: u64 = 256 * 1024;

const REPO: &str = "https://github.com/duketopceo/WordInk/releases/download";

/// Lowercase hex SHA-256 of `data`.
pub fn digest(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub fn verify_sums(sums: &[u8], signature: &[u8], key: &[u8; 32]) -> Result<()> {
    let signature =
        Signature::from_slice(signature).wrap_err("invalid release checksum signature")?;
    let message = format!("{SUMS_MESSAGE_PREFIX}{}\n", digest(sums));
    VerifyingKey::from_bytes(key)
        .wrap_err("invalid WordInk release key")?
        .verify_strict(message.as_bytes(), &signature)
        .wrap_err("release checksum signature did not verify")
}

/// One SHA-256 line from `SHA256SUMS` for a release file basename.
pub fn entry(sums: &str, name: &str) -> Result<String> {
    let mut found = None;
    for line in sums.lines() {
        let Some((sha, filename)) = line.split_once("  ") else {
            continue;
        };
        if filename.trim_start_matches('*') != name {
            continue;
        }
        if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) || found.is_some() {
            bail!("invalid or duplicate checksum for {name}");
        }
        found = Some(sha.to_ascii_lowercase());
    }
    found.ok_or_else(|| eyre!("release has no checksum for {name}"))
}

pub fn release_tag(version: &str) -> Result<String> {
    if !is_version_name(version) {
        bail!("automatic updates require a versioned WordInk release");
    }
    Ok(if version.contains("dev") {
        "desktop-dev".into()
    } else {
        format!("desktop-v{version}")
    })
}

pub fn release_base(version: &str) -> Result<String> {
    Ok(format!("{REPO}/{}", release_tag(version)?))
}

/// The GitHub asset basename in an absolute release URL, when the URL is under
/// `releases/download/`.
pub fn asset_name(url: &str) -> Option<&str> {
    url.rsplit_once('/').map(|(_, name)| name)
}

/// Fetches and authenticates `SHA256SUMS` for `version`.
pub fn fetch_authenticated_sums(version: &str, user_agent: &str) -> Result<String> {
    let base = release_base(version)?;
    let sums = fetch_bytes(&format!("{base}/SHA256SUMS"), user_agent, MAX_SUMS_BYTES)?;
    let signature = fetch_bytes(&format!("{base}/SHA256SUMS.sig"), user_agent, 64)?;
    verify_sums(&sums, &signature, &RELEASE_KEY)?;
    std::str::from_utf8(&sums)
        .map(str::to_owned)
        .wrap_err("release checksums are not UTF-8")
}

/// Confirms the manifest target's SHA-256 appears in the signed list for its file.
pub fn verify_target_in_release(version: &str, target: &Target, user_agent: &str) -> Result<()> {
    if target.sha256.len() != 64 || !target.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("invalid update checksum");
    }
    let name = asset_name(&target.url)
        .ok_or_else(|| eyre!("the update URL {} is not usable", target.url))?;
    let base = release_base(version)?;
    if !target.url.starts_with(&format!("{base}/")) {
        bail!("the release target is not the expected versioned WordInk asset");
    }
    let sums = fetch_authenticated_sums(version, user_agent)?;
    if entry(&sums, name)? != target.sha256.to_ascii_lowercase() {
        bail!("manifest and signed release disagree");
    }
    Ok(())
}

pub(crate) fn fetch_bytes(url: &str, agent_name: &str, max: u64) -> Result<Vec<u8>> {
    let agent = crate::net::agent(url, |c| {
        c.https_only(true)
            .max_redirects(10)
            .timeout_global(Some(Duration::from_secs(180)))
    });
    let mut response = agent
        .get(url)
        .header("User-Agent", agent_name)
        .call()
        .map_err(|e| eyre!("{}", crate::net::unreachable(url, &e)))?;
    let mut bytes = Vec::new();
    response
        .body_mut()
        .with_config()
        .limit(max + 1)
        .reader()
        .take(max + 1)
        .read_to_end(&mut bytes)
        .wrap_err("could not read the update")?;
    if bytes.len() as u64 > max {
        bail!("release file exceeds the size limit");
    }
    Ok(bytes)
}

/// Re-reads `path` and confirms it still matches a signed checksum before install.
pub fn verify_file_against_sums(path: &Path, sums: &str, name: &str) -> Result<()> {
    let bytes = std::fs::read(path)?;
    let sha = digest(&bytes);
    if entry(sums, name)? != sha {
        bail!("{name} failed its signed checksum right before install");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    #[test]
    fn digest_matches_lowercase_sha256_hex() {
        assert_eq!(
            digest(b"wordink"),
            "f8b8784cbb3bdf1d959c560957b6646d6ad968b398ce75a5971f6978f739e216"
        );
    }

    #[test]
    fn checksum_list_must_be_signed_by_the_expected_key() {
        let key = SigningKey::from_bytes(&[7; 32]);
        let sums = b"abc  WordInk-for-Windows-Setup.exe\n";
        let message = format!("{SUMS_MESSAGE_PREFIX}{}\n", digest(sums));
        let signature = key.sign(message.as_bytes()).to_bytes();
        assert!(verify_sums(sums, &signature, &key.verifying_key().to_bytes()).is_ok());
        assert!(verify_sums(b"modified", &signature, &key.verifying_key().to_bytes()).is_err());
        assert!(verify_sums(sums, &signature, &RELEASE_KEY).is_err());
    }

    #[test]
    fn checksum_entries_reject_missing_duplicates_and_bad_hashes() {
        let sha = "a".repeat(64);
        let line = format!("{sha}  WordInk-for-Windows-Setup.exe\n");
        assert_eq!(entry(&line, "WordInk-for-Windows-Setup.exe").unwrap(), sha);
        assert!(entry(&(line.clone() + &line), "WordInk-for-Windows-Setup.exe").is_err());
        assert!(entry("bad  x\n", "x").is_err());
        assert!(entry(&line, "other").is_err());
    }

    #[test]
    fn release_tags_and_asset_names_are_derived_safely() {
        assert_eq!(release_tag("1.2.3").unwrap(), "desktop-v1.2.3");
        assert_eq!(release_tag("0.0.0-dev-9").unwrap(), "desktop-dev");
        assert!(release_tag("../elsewhere").is_err());
        let url = format!("{REPO}/desktop-v1.2.3/wordink-1.2.3-linux-x64");
        assert_eq!(asset_name(&url), Some("wordink-1.2.3-linux-x64"));
    }
}