//! Blocking GitHub Release checker, SHA-256 verified downloader, and atomic x86-64 Linux
//! installer for Hadal VPN (`/usr/local/bin` / `install.sh` installs).
//!
//! Security properties:
//! - Only talks to the hardcoded GitHub Releases endpoints over HTTPS with bundled WebPKI roots.
//! - Rejects drafts, prereleases, version downgrades, missing SHA-256 digests, and unexpected redirects.
//! - Never unpacks arbitrary archive files or executes scripts from downloaded archives.
//! - When applying an update as root (`hadald apply-update` via `pkexec`), copies the staged archive
//!   into a root-owned temp file while recomputing SHA-256 to eliminate TOCTOU races, extracts only
//!   the 3 exact ELF64 x86-64 binaries (`hadal-cli`, `hadal-gui`, `hadald`), preserves `.previous`
//!   backups, and rolls back automatically if a swap fails partway through.

use std::fs::{self, File};
use std::io::{self, Read, Seek, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{ensure, Context, Result};
use flate2::read::GzDecoder;
use reqwest::{blocking::Client, redirect::Policy};
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

pub const RELEASES_URL: &str = "https://github.com/soulis-1256/hadal-vpn/releases/latest";
const LATEST_API_URL: &str = "https://api.github.com/repos/soulis-1256/hadal-vpn/releases/latest";
const DOWNLOAD_BASE_URL: &str = "https://github.com/soulis-1256/hadal-vpn/releases/download";

const MAX_METADATA_BYTES: u64 = 1024 * 1024;
const MAX_DOWNLOAD_BYTES: u64 = 256 * 1024 * 1024;
const MAX_BINARY_BYTES: u64 = 256 * 1024 * 1024;
const MAX_TAR_STREAM_BYTES: u64 = 512 * 1024 * 1024;

/// Exact ordered binary names replaced on self-update (`hadald` last so any early failure
/// leaves the running VPN daemon untouched).
pub const MANAGED_BINARIES: [&str; 3] = ["hadal-cli", "hadal-gui", "hadald"];

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    prerelease: bool,
    draft: bool,
    assets: Vec<Asset>,
}

#[derive(Debug, Deserialize, Clone)]
struct Asset {
    name: String,
    size: u64,
    digest: Option<String>,
}

/// Pins the selected release metadata and expected SHA-256 digest from the initial check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Update {
    tag: String,
    name: String,
    size: u64,
    sha256: [u8; 32],
}

fn http_client() -> Result<Client> {
    Ok(Client::builder()
        .user_agent("Hadal-VPN-Updater")
        .https_only(true)
        .redirect(Policy::custom(|attempt| {
            let url = attempt.url();
            if attempt.previous().len() < 4
                && attempt.previous().first().and_then(reqwest::Url::host_str) == Some("github.com")
                && url.scheme() == "https"
                && matches!(
                    url.host_str(),
                    Some("release-assets.githubusercontent.com" | "objects.githubusercontent.com")
                )
            {
                attempt.follow()
            } else {
                attempt.error("unexpected update redirect")
            }
        }))
        .connect_timeout(Duration::from_secs(8))
        .build()?)
}

/// Validate a stable `vMAJOR.MINOR.PATCH` release tag (rejecting prereleases, build metadata,
/// and path traversal characters).
pub fn validate_release_tag(tag: &str) -> Result<Version> {
    let raw = tag
        .strip_prefix('v')
        .context("Release tag must start with 'v'")?;
    ensure!(
        !raw.contains('/') && !raw.contains('\\') && !raw.contains(".."),
        "Invalid release tag characters"
    );
    let version = Version::parse(raw).context("Invalid semver release tag")?;
    ensure!(
        version.pre.is_empty() && version.build.is_empty(),
        "Expected a stable release tag"
    );
    Ok(version)
}

pub fn decode_sha256_hex(hex: &str) -> Result<[u8; 32]> {
    let clean = hex.trim().strip_prefix("sha256:").unwrap_or(hex.trim());
    ensure!(clean.len() == 64, "Invalid SHA-256 digest length");
    let mut sha256 = [0u8; 32];
    data_encoding::HEXLOWER_PERMISSIVE
        .decode_mut(clean.as_bytes(), &mut sha256)
        .map_err(|e| anyhow::anyhow!("Invalid SHA-256 hex: {}", e.error))?;
    Ok(sha256)
}

pub fn encode_sha256_hex(bytes: &[u8; 32]) -> String {
    data_encoding::HEXLOWER.encode(bytes)
}

impl Update {
    pub fn check(current: &str) -> Result<Option<Self>> {
        let response = http_client()?
            .get(LATEST_API_URL)
            .timeout(Duration::from_secs(15))
            .send()?
            .error_for_status()?;
        let mut bytes = Vec::new();
        response
            .take(MAX_METADATA_BYTES + 1)
            .read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 <= MAX_METADATA_BYTES,
            "Release metadata is too large"
        );
        Self::select(serde_json::from_slice(&bytes)?, current)
    }

    fn select(release: Release, current: &str) -> Result<Option<Self>> {
        let tag = release.tag_name;
        let version = validate_release_tag(&tag)?;
        ensure!(
            !release.draft && !release.prerelease,
            "Expected a stable release"
        );
        let current_ver = Version::parse(current).context("Invalid current version")?;
        if !version.cmp_precedence(&current_ver).is_gt() {
            return Ok(None);
        }

        let name = format!("hadal-vpn-{tag}-linux-x86_64.tar.gz");
        let mut matching = release.assets.into_iter().filter(|a| a.name == name);
        let asset = matching
            .next()
            .context("No Linux x86_64 release asset found yet")?;
        ensure!(matching.next().is_none(), "Duplicate release asset");
        ensure!(
            (1..=MAX_DOWNLOAD_BYTES).contains(&asset.size),
            "Invalid release asset size"
        );
        let digest_raw = asset
            .digest
            .as_deref()
            .and_then(|d| d.strip_prefix("sha256:"))
            .context("Missing SHA-256 digest on release asset")?;
        let sha256 = decode_sha256_hex(digest_raw)?;

        Ok(Some(Self {
            tag,
            name,
            size: asset.size,
            sha256,
        }))
    }

    #[must_use]
    pub fn tag(&self) -> &str {
        &self.tag
    }

    #[must_use]
    pub fn asset_name(&self) -> &str {
        &self.name
    }

    #[must_use]
    pub fn size(&self) -> u64 {
        self.size
    }

    #[must_use]
    pub fn sha256_hex(&self) -> String {
        encode_sha256_hex(&self.sha256)
    }

    /// Downloads the pinned release tarball into `dir`, returning the temporary file only
    /// after its exact byte length and SHA-256 digest match.
    pub fn download(&self, dir: &Path) -> Result<NamedTempFile> {
        let url = format!("{DOWNLOAD_BASE_URL}/{}/{}", self.tag, self.name);
        let response = http_client()?
            .get(url)
            .timeout(Duration::from_secs(180))
            .send()?
            .error_for_status()?;
        self.stage(response, dir)
    }

    fn stage(&self, input: impl Read, dir: &Path) -> Result<NamedTempFile> {
        let mut output = NamedTempFile::new_in(dir)?;
        let mut reader = input.take(self.size + 1);
        let mut hash = Sha256::new();
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            let n = reader.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            hash.update(&buffer[..n]);
            output.write_all(&buffer[..n])?;
        }
        ensure!(
            reader.limit() == 1 && hash.finalize().as_slice() == self.sha256,
            "Update download failed SHA-256 verification"
        );
        output.as_file().sync_all()?;
        output.rewind()?;
        Ok(output)
    }
}

/// Returns `true` when `dir` is a system package-manager binary directory (`/usr/bin`, `/bin`,
/// `/sbin`, `/usr/sbin`) that must never be overwritten by an in-place self-updater.
pub fn is_system_package_bin_dir(dir: &Path) -> bool {
    let canonical = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    matches!(
        canonical.to_str(),
        Some("/usr/bin" | "/bin" | "/sbin" | "/usr/sbin")
    )
}

/// Determine whether a running `hadal-gui` executable path is eligible for in-place `pkexec`
/// self-updating (e.g., `/usr/local/bin/hadal-gui` installed via `install.sh`).
///
/// Rejects system package paths (`/usr/bin`), cargo build outputs (`target/debug`, `target/release`),
/// and directories missing sibling `hadald` or `hadal-cli` binaries.
pub fn eligible_install_dir(gui_exe_path: &Path) -> Option<PathBuf> {
    if !cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        return None;
    }
    let file_name = gui_exe_path.file_name()?.to_str()?;
    if file_name != "hadal-gui" {
        return None;
    }
    let path_str = gui_exe_path.to_string_lossy();
    if path_str.contains("/target/debug/") || path_str.contains("/target/release/") {
        return None;
    }
    let bin_dir = gui_exe_path.parent()?;
    if is_system_package_bin_dir(bin_dir) {
        return None;
    }
    for bin in MANAGED_BINARIES {
        let p = bin_dir.join(bin);
        let meta = fs::symlink_metadata(&p).ok()?;
        if !meta.is_file() {
            return None;
        }
    }
    Some(bin_dir.to_path_buf())
}

fn validate_x86_64_elf_header(header: &[u8; 64]) -> Result<()> {
    ensure!(
        header.starts_with(b"\x7fELF\x02\x01") && header[18..20] == [0x3e, 0x00],
        "Expected an x86-64 ELF executable"
    );
    Ok(())
}

fn copy_verified_elf(input: impl Read, size: u64, output: &mut File) -> Result<()> {
    ensure!(
        (64..=MAX_BINARY_BYTES).contains(&size),
        "Invalid executable size ({size} bytes)"
    );
    let copied = io::copy(&mut input.take(size + 1), output)?;
    ensure!(copied == size, "Incomplete executable entry in archive");
    output.rewind()?;
    let mut header = [0u8; 64];
    output.read_exact(&mut header)?;
    validate_x86_64_elf_header(&header)?;
    output.sync_all()?;
    Ok(())
}

/// Verify that an already-downloaded archive matches `expected_sha256_hex` and contains all 3
/// valid x86-64 ELF binaries (`hadal-cli`, `hadal-gui`, `hadald`).
///
/// Called unprivileged in `hadal-gui` before invoking `pkexec` so the user is never prompted
/// for an administrator password if the download or archive is invalid.
pub fn verify_archive_contents(
    archive_path: &Path,
    tag: &str,
    expected_sha256_hex: &str,
) -> Result<()> {
    validate_release_tag(tag)?;
    let expected = decode_sha256_hex(expected_sha256_hex)?;

    let mut f = File::open(archive_path).context("Failed to open downloaded archive")?;
    let mut hasher = Sha256::new();
    let mut total = 0u64;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        ensure!(total <= MAX_DOWNLOAD_BYTES, "Archive exceeds maximum size");
        hasher.update(&buf[..n]);
    }
    ensure!(
        hasher.finalize().as_slice() == expected,
        "Archive SHA-256 mismatch"
    );
    f.rewind()?;

    let scratch = tempfile::tempdir()?;
    let _ = extract_three_binaries(f, tag, scratch.path())?;
    Ok(())
}

fn extract_three_binaries(
    input: impl Read,
    tag: &str,
    dest_dir: &Path,
) -> Result<[(String, NamedTempFile); 3]> {
    let expected_paths: Vec<(&str, String)> = MANAGED_BINARIES
        .iter()
        .map(|name| (*name, format!("hadal-vpn-{tag}-linux-x86_64/bin/{name}")))
        .collect();

    let mut staged: [Option<NamedTempFile>; 3] = [None, None, None];
    let mut archive = tar::Archive::new(GzDecoder::new(input).take(MAX_TAR_STREAM_BYTES));

    for entry in archive.entries()? {
        let entry = entry?;
        let path_bytes = entry.path_bytes();
        let Some((idx, _)) = expected_paths
            .iter()
            .enumerate()
            .find(|(_, (_, exp))| path_bytes.as_ref() == exp.as_bytes())
        else {
            continue;
        };
        ensure!(
            staged[idx].is_none(),
            "Duplicate {} entry in update archive",
            MANAGED_BINARIES[idx]
        );
        ensure!(
            entry.header().entry_type().is_file(),
            "Expected {} to be a regular file",
            MANAGED_BINARIES[idx]
        );
        let size = entry.size();
        let mut tmp = NamedTempFile::new_in(dest_dir)?;
        copy_verified_elf(entry, size, tmp.as_file_mut())?;
        tmp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o755))?;
        staged[idx] = Some(tmp);
    }

    let [cli, gui, daemon] = staged;
    Ok([
        (
            MANAGED_BINARIES[0].to_string(),
            cli.context("Update archive missing bin/hadal-cli")?,
        ),
        (
            MANAGED_BINARIES[1].to_string(),
            gui.context("Update archive missing bin/hadal-gui")?,
        ),
        (
            MANAGED_BINARIES[2].to_string(),
            daemon.context("Update archive missing bin/hadald")?,
        ),
    ])
}

fn replace_with_backup(staged: NamedTempFile, target: &Path, bin_dir: &Path) -> Result<()> {
    let old = fs::symlink_metadata(target)
        .with_context(|| format!("Missing installed binary {}", target.display()))?;
    ensure!(
        old.is_file(),
        "Expected {} to be a regular file",
        target.display()
    );
    staged
        .as_file()
        .set_permissions(fs::Permissions::from_mode(old.permissions().mode() & 0o755))?;
    staged.as_file().sync_all()?;

    // Atomically hard-link the current binary to `<name>.previous` without disturbing the live path.
    let backup_dir = tempfile::tempdir_in(bin_dir)?;
    let backup_tmp = backup_dir.path().join("previous");
    fs::hard_link(target, &backup_tmp)?;
    let backup_path = target.with_extension("previous");
    fs::rename(&backup_tmp, &backup_path)?;

    staged
        .persist(target)
        .map_err(|e| anyhow::anyhow!("Failed to persist {}: {}", target.display(), e.error))?;
    Ok(())
}

/// Secure privileged installer invoked via `pkexec hadald apply-update ...`.
///
/// Copies `archive_path` into a private root-owned temporary file inside `bin_dir` while
/// recomputing SHA-256 (eliminating TOCTOU attacks against user-writable source files), extracts
/// only the 3 verified x86-64 ELF binaries, and atomically swaps them with `.previous` backups
/// and rollback on partial failure.
pub fn apply_staged_update(
    archive_path: &Path,
    tag: &str,
    expected_sha256_hex: &str,
    bin_dir: &Path,
) -> Result<()> {
    validate_release_tag(tag)?;
    let expected = decode_sha256_hex(expected_sha256_hex)?;

    let canonical_dir = fs::canonicalize(bin_dir)
        .with_context(|| format!("Invalid install directory {}", bin_dir.display()))?;
    ensure!(
        canonical_dir.is_dir(),
        "Install path is not a directory: {}",
        canonical_dir.display()
    );
    ensure!(
        !is_system_package_bin_dir(&canonical_dir),
        "Refusing to overwrite package-manager directory {}",
        canonical_dir.display()
    );
    for name in MANAGED_BINARIES {
        let p = canonical_dir.join(name);
        let meta = fs::symlink_metadata(&p)
            .with_context(|| format!("Expected existing binary {}", p.display()))?;
        ensure!(meta.is_file(), "{} is not a regular file", p.display());
    }

    // Copy archive into a private temp file inside the root-owned target directory while hashing
    // so an unprivileged caller cannot mutate the archive between hash check and extraction.
    let mut src = File::open(archive_path)
        .with_context(|| format!("Failed to open archive {}", archive_path.display()))?;
    let mut owned_archive = NamedTempFile::new_in(&canonical_dir)?;
    owned_archive
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    let mut hasher = Sha256::new();
    let mut total = 0u64;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = src.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        ensure!(total <= MAX_DOWNLOAD_BYTES, "Archive exceeds maximum size");
        hasher.update(&buf[..n]);
        owned_archive.write_all(&buf[..n])?;
    }
    ensure!(
        hasher.finalize().as_slice() == expected,
        "Staged archive failed SHA-256 verification"
    );
    owned_archive.as_file().sync_all()?;
    owned_archive.rewind()?;

    let staged_bins = extract_three_binaries(owned_archive.as_file_mut(), tag, &canonical_dir)?;
    drop(owned_archive);

    let mut replaced: Vec<PathBuf> = Vec::new();
    for (name, tmp_bin) in staged_bins {
        let target = canonical_dir.join(&name);
        if let Err(err) = replace_with_backup(tmp_bin, &target, &canonical_dir) {
            // Roll back any binaries already swapped in this transaction from their `.previous` backup.
            for prev_target in replaced.into_iter().rev() {
                let backup = prev_target.with_extension("previous");
                if backup.is_file() {
                    let _ = fs::rename(&backup, &prev_target);
                }
            }
            return Err(err);
        }
        replaced.push(target);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{write::GzEncoder, Compression};

    fn fake_elf(tag_byte: u8) -> Vec<u8> {
        let mut buf = vec![0u8; 128];
        buf[..6].copy_from_slice(b"\x7fELF\x02\x01");
        buf[18] = 0x3e;
        buf[19] = 0x00;
        buf[64] = tag_byte;
        buf
    }

    fn build_tarball(entries: &[(&str, &[u8])]) -> Result<(Vec<u8>, String)> {
        let mut builder = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        for (path, data) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o755);
            builder.append_data(&mut header, path, *data)?;
        }
        let gz = builder.into_inner()?.finish()?;
        let digest: [u8; 32] = Sha256::digest(&gz).into();
        Ok((gz, encode_sha256_hex(&digest)))
    }

    fn sample_release() -> Release {
        Release {
            tag_name: "v0.7.0".into(),
            draft: false,
            prerelease: false,
            assets: vec![Asset {
                name: "hadal-vpn-v0.7.0-linux-x86_64.tar.gz".into(),
                size: 3,
                digest: Some(
                    "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
                        .into(),
                ),
            }],
        }
    }

    #[test]
    fn select_offers_only_newer_stable_releases_with_valid_digest() -> Result<()> {
        let upd = Update::select(sample_release(), "0.6.0")?.expect("newer release");
        assert_eq!(upd.tag(), "v0.7.0");
        assert_eq!(upd.asset_name(), "hadal-vpn-v0.7.0-linux-x86_64.tar.gz");
        assert!(Update::select(sample_release(), "0.7.0")?.is_none());
        assert!(Update::select(sample_release(), "0.8.0")?.is_none());

        for bad_tag in ["v0.7.0-rc.1", "v0.7.0+meta", "../v0.7.0", "0.7.0", "v0.7"] {
            assert!(Update::select(
                Release {
                    tag_name: bad_tag.into(),
                    ..sample_release()
                },
                "0.6.0"
            )
            .is_err());
        }
        assert!(Update::select(
            Release {
                draft: true,
                ..sample_release()
            },
            "0.6.0"
        )
        .is_err());
        assert!(Update::select(
            Release {
                prerelease: true,
                ..sample_release()
            },
            "0.6.0"
        )
        .is_err());

        let mut missing_digest = sample_release();
        missing_digest.assets[0].digest = None;
        assert!(Update::select(missing_digest, "0.6.0").is_err());
        Ok(())
    }

    #[test]
    fn stage_rejects_corrupt_truncated_and_oversized_streams() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let upd = Update::select(sample_release(), "0.6.0")?.expect("update");
        for bad in [b"abd".as_slice(), b"ab", b"abcd"] {
            assert!(upd.stage(bad, dir.path()).is_err());
            assert_eq!(dir.path().read_dir()?.count(), 0);
        }
        let mut ok = upd.stage(b"abc".as_slice(), dir.path())?;
        let mut out = Vec::new();
        ok.read_to_end(&mut out)?;
        assert_eq!(out, b"abc");
        Ok(())
    }

    #[test]
    fn apply_staged_update_verifies_sha_elf_and_keeps_previous_backups() -> Result<()> {
        let install_dir = tempfile::tempdir()?;
        for (i, bin) in MANAGED_BINARIES.iter().enumerate() {
            let p = install_dir.path().join(bin);
            fs::write(&p, fake_elf(i as u8 + 1))?;
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755))?;
        }

        let tag = "v0.7.0";
        let cli_new = fake_elf(0xA1);
        let gui_new = fake_elf(0xB2);
        let daemon_new = fake_elf(0xC3);
        let (gz, sha) = build_tarball(&[
            (&format!("hadal-vpn-{tag}-linux-x86_64/bin/hadal-cli"), &cli_new),
            (&format!("hadal-vpn-{tag}-linux-x86_64/bin/hadal-gui"), &gui_new),
            (&format!("hadal-vpn-{tag}-linux-x86_64/bin/hadald"), &daemon_new),
            (&format!("hadal-vpn-{tag}-linux-x86_64/scripts/install.sh"), b"#!/bin/sh\necho nope"),
        ])?;

        let dl_dir = tempfile::tempdir()?;
        let archive_path = dl_dir.path().join("release.tar.gz");
        fs::write(&archive_path, &gz)?;

        // Pre-pkexec inspection succeeds for valid archive, fails for bad digest.
        verify_archive_contents(&archive_path, tag, &sha)?;
        assert!(verify_archive_contents(&archive_path, tag, &"0".repeat(64)).is_err());

        // Apply atomic update.
        apply_staged_update(&archive_path, tag, &sha, install_dir.path())?;
        assert_eq!(fs::read(install_dir.path().join("hadal-cli"))?, cli_new);
        assert_eq!(fs::read(install_dir.path().join("hadal-gui"))?, gui_new);
        assert_eq!(fs::read(install_dir.path().join("hadald"))?, daemon_new);
        assert_eq!(fs::read(install_dir.path().join("hadal-cli.previous"))?, fake_elf(1));
        assert_eq!(fs::read(install_dir.path().join("hadal-gui.previous"))?, fake_elf(2));
        assert_eq!(fs::read(install_dir.path().join("hadald.previous"))?, fake_elf(3));
        // Never unpacks scripts or extra files into bin_dir.
        assert!(!install_dir.path().join("install.sh").exists());
        Ok(())
    }

    #[test]
    fn rejects_non_elf_or_missing_binary_and_system_usr_bin() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (bad_gz, bad_sha) = build_tarball(&[
            ("hadal-vpn-v0.7.0-linux-x86_64/bin/hadal-cli", &[0u8; 128]),
            ("hadal-vpn-v0.7.0-linux-x86_64/bin/hadal-gui", &fake_elf(2)),
            ("hadal-vpn-v0.7.0-linux-x86_64/bin/hadald", &fake_elf(3)),
        ])?;
        let p = dir.path().join("bad.tar.gz");
        fs::write(&p, &bad_gz)?;
        assert!(verify_archive_contents(&p, "v0.7.0", &bad_sha).is_err());

        assert!(is_system_package_bin_dir(Path::new("/usr/bin")));
        assert!(!is_system_package_bin_dir(Path::new("/usr/local/bin")));
        assert!(eligible_install_dir(Path::new("/usr/bin/hadal-gui")).is_none());
        assert!(eligible_install_dir(Path::new("/home/u/repo/target/release/hadal-gui")).is_none());
        Ok(())
    }
}
