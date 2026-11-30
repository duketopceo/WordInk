//! Per-user WordInk Setup updates, authenticated by the signed release checksum list.
//!
//! The Windows executable is not Authenticode-signed. Never execute a file just
//! because an unsigned update manifest names its hash: verify the release's
//! SHA256SUMS.sig with WordInk's pinned Ed25519 key first.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use color_eyre::eyre::{Result, WrapErr, bail, eyre};
use ed25519_dalek::{Signature, VerifyingKey};
use sha2::{Digest, Sha256};

use super::protocol::{Target, is_version_name};

// Raw public key in packaging/linux/wordink-signing.pub, shared by release sums.
const RELEASE_KEY: [u8; 32] = [
    0xba, 0x92, 0x2b, 0x68, 0x3b, 0x90, 0x15, 0x9b, 0xa7, 0xf5, 0xbe, 0x19, 0x1a, 0x52, 0xf9, 0x3f,
    0xa8, 0xfd, 0x92, 0x55, 0x4e, 0x38, 0x59, 0x97, 0x4f, 0x36, 0x8f, 0x36, 0xec, 0x64, 0x28, 0x07,
];
const MAX_SUMS: u64 = 256 * 1024;
const MAX_SETUP: u64 = 128 * 1024 * 1024;
const REPO: &str = "https://github.com/duketopceo/WordInk/releases/download";

/// Only the installed per-user executable with a valid installer receipt is eligible.
pub fn is_managed_install() -> bool {
    if !cfg!(target_arch = "x86_64") {
        return false;
    }
    let Some(local) = std::env::var_os("LOCALAPPDATA") else {
        return false;
    };
    let dir = PathBuf::from(local).join("Programs").join("WordInk");
    let expected = dir.join("wordink.exe").canonicalize().ok();
    let actual = std::env::current_exe().and_then(|p| p.canonicalize()).ok();
    let receipt = std::fs::read_to_string(dir.join("install-receipt.txt")).ok();
    expected.is_some() && expected == actual && receipt.is_some_and(|v| is_version_name(v.trim()))
}

fn digest(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn verify_sums(sums: &[u8], signature: &[u8], key: &[u8; 32]) -> Result<()> {
    let signature =
        Signature::from_slice(signature).wrap_err("invalid release checksum signature")?;
    let message = format!("wordink.sha256sums.v1\n{}\n", digest(sums));
    VerifyingKey::from_bytes(key)
        .wrap_err("invalid WordInk release key")?
        .verify_strict(message.as_bytes(), &signature)
        .wrap_err("release checksum signature did not verify")
}

fn entry(sums: &str, name: &str) -> Result<String> {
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

fn fetch(url: &str, agent_name: &str, max: u64) -> Result<Vec<u8>> {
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

/// Authenticate both the manifest's zip and the Setup executable against the
/// same signed list. Only immutable, versioned official release URLs are used.
pub fn prepare(
    target: &Target,
    version: &str,
    agent_name: &str,
    updates: &Path,
) -> Result<(PathBuf, String)> {
    if target.sha256.len() != 64 || !target.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("invalid update checksum");
    }
    let (base, zip_name) = release_asset(target, version)?;
    let sums = fetch(&format!("{base}/SHA256SUMS"), agent_name, MAX_SUMS)?;
    let signature = fetch(&format!("{base}/SHA256SUMS.sig"), agent_name, 64)?;
    verify_sums(&sums, &signature, &RELEASE_KEY)?;
    let sums = std::str::from_utf8(&sums).wrap_err("release checksums are not UTF-8")?;
    if entry(sums, &zip_name)? != target.sha256.to_ascii_lowercase() {
        bail!("manifest and signed release disagree");
    }
    let name = [
        "WordInk-for-Windows-Setup.exe",
        "WordInk-Setup-windows-x64.exe",
    ]
    .into_iter()
    .find(|name| entry(sums, name).is_ok())
    .ok_or_else(|| eyre!("the release has no signed Windows installer"))?;
    let expected = entry(sums, name)?;
    let installer = fetch(&format!("{base}/{name}"), agent_name, MAX_SETUP)?;
    if digest(&installer) != expected {
        bail!("the Windows installer failed its signed checksum");
    }
    let dir = updates.join(&target.sha256);
    std::fs::create_dir_all(&dir)?;
    let partial = dir.join("wordink-setup.partial");
    let final_path = dir.join("wordink-setup.exe");
    std::fs::write(&partial, installer).wrap_err("could not stage the Windows installer")?;
    if final_path.exists() {
        std::fs::remove_file(&final_path)?;
    }
    std::fs::rename(&partial, &final_path)?;
    Ok((final_path, expected))
}

fn release_asset(target: &Target, version: &str) -> Result<(String, String)> {
    if !is_version_name(version) {
        bail!("automatic Windows updates require a versioned WordInk release");
    }
    let tag = if version.contains("dev") {
        "desktop-dev".to_owned()
    } else {
        format!("desktop-v{version}")
    };
    let base = format!("{REPO}/{tag}");
    let zip_name = format!("wordink-{version}-windows-x64.zip");
    if target.url != format!("{base}/{zip_name}") {
        bail!("the Windows release target is not the expected versioned WordInk asset");
    }
    Ok((base, zip_name))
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
        let message = format!("wordink.sha256sums.v1\n{}\n", digest(sums));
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
    fn only_the_expected_official_release_asset_is_accepted() {
        let mut target = Target {
            url: format!("{REPO}/desktop-v1.2.3/wordink-1.2.3-windows-x64.zip"),
            size: 1,
            sha256: "a".repeat(64),
        };
        assert!(release_asset(&target, "1.2.3").is_ok());
        assert!(release_asset(&target, "../elsewhere").is_err());
        target.url = "https://example.com/wordink-1.2.3-windows-x64.zip".into();
        assert!(release_asset(&target, "1.2.3").is_err());
    }
}
