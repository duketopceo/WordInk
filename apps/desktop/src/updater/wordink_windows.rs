//! Per-user WordInk Setup updates, authenticated by the signed release checksum list.

use std::path::{Path, PathBuf};
use std::time::Duration;

use color_eyre::eyre::{Result, WrapErr, bail, eyre};
use sha2::{Digest, Sha256};

use super::protocol::{Target, is_version_name};
use super::wordink_release::{self, RELEASE_KEY};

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

/// Authenticate both the manifest's zip and the Setup executable against the
/// same signed list. Only immutable, versioned official release URLs are used.
pub fn prepare(
    target: &Target,
    version: &str,
    agent_name: &str,
    updates: &Path,
) -> Result<(PathBuf, String)> {
    wordink_release::verify_target_in_release(version, target, agent_name)?;
    let sums = wordink_release::fetch_authenticated_sums(version, agent_name)?;
    let (base, _) = release_asset(target, version)?;
    let name = [
        "WordInk-for-Windows-Setup.exe",
        "WordInk-Setup-windows-x64.exe",
    ]
    .into_iter()
    .find(|name| wordink_release::entry(&sums, name).is_ok())
    .ok_or_else(|| eyre!("the release has no signed Windows installer"))?;
    let expected = wordink_release::entry(&sums, name)?;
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

fn digest(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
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

fn release_asset(target: &Target, version: &str) -> Result<(String, String)> {
    let tag = wordink_release::release_tag(version)?;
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

    #[test]
    fn the_compiled_release_key_matches_packaging() {
        let pem = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("packaging/linux/wordink-signing.pub"),
        )
        .unwrap();
        let mut der = vec![
            0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
        ];
        der.extend_from_slice(&RELEASE_KEY);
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