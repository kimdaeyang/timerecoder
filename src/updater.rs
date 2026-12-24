use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc,
    thread,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const LATEST_RELEASE_URL: &str =
    "https://api.github.com/repos/kimdaeyang/timerecoder/releases/latest";
const ASSET_NAME: &str = "timerecoder.exe";
const MIN_BINARY_BYTES: usize = 1_000_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateStatus {
    Idle,
    Checking,
    UpToDate,
    ReadyToRestart { version: String, exe: PathBuf },
    Failed(String),
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
}

pub fn cleanup_old() {
    if let Ok(exe) = std::env::current_exe() {
        let old = old_exe_path(&exe);
        let _ = fs::remove_file(old);
        let staged = staged_exe_path(&exe);
        let _ = fs::remove_file(staged);
    }
}

pub fn check_in_background() -> mpsc::Receiver<UpdateStatus> {
    let (send, recv) = mpsc::channel();
    thread::spawn(move || {
        let status = match check_and_stage() {
            Ok(Some((version, exe))) => UpdateStatus::ReadyToRestart { version, exe },
            Ok(None) => UpdateStatus::UpToDate,
            Err(error) => UpdateStatus::Failed(format!("{error:#}")),
        };
        let _ = send.send(status);
    });
    recv
}

pub fn launch_updated(exe: &Path) -> Result<()> {
    Command::new(exe)
        .spawn()
        .context("새 버전을 실행하지 못했습니다.")?;
    Ok(())
}

fn check_and_stage() -> Result<Option<(String, PathBuf)>> {
    let exe = std::env::current_exe().context("실행 파일 경로를 찾을 수 없습니다.")?;
    let agent = ureq::Agent::config_builder()
        .https_only(true)
        .timeout_global(Some(Duration::from_secs(60)))
        .build()
        .new_agent();
    let mut response = agent
        .get(LATEST_RELEASE_URL)
        .header("User-Agent", format!("timerecoder/{CURRENT_VERSION}"))
        .header("Accept", "application/vnd.github+json")
        .call()
        .context("업데이트 서버에 연결하지 못했습니다.")?;
    let bytes = response
        .body_mut()
        .with_config()
        .limit(512 * 1024)
        .read_to_vec()
        .context("업데이트 정보를 읽지 못했습니다.")?;
    let release: Release =
        serde_json::from_slice(&bytes).context("업데이트 정보를 해석하지 못했습니다.")?;
    if release.draft || release.prerelease {
        return Ok(None);
    }
    let Some(latest) = parse_version(&release.tag_name) else {
        return Ok(None);
    };
    let Some(current) = parse_version(CURRENT_VERSION) else {
        return Ok(None);
    };
    if latest <= current {
        return Ok(None);
    }
    let Some(asset) = release
        .assets
        .iter()
        .find(|asset| asset.name.eq_ignore_ascii_case(ASSET_NAME))
    else {
        return Ok(None);
    };

    let mut download = agent
        .get(&asset.browser_download_url)
        .header("User-Agent", format!("timerecoder/{CURRENT_VERSION}"))
        .call()
        .context("새 버전을 다운로드하지 못했습니다.")?;
    let binary = download
        .body_mut()
        .with_config()
        .limit(64 * 1024 * 1024)
        .read_to_vec()
        .context("새 버전 파일을 읽지 못했습니다.")?;
    ensure!(
        binary.len() >= MIN_BINARY_BYTES && binary.starts_with(b"MZ"),
        "다운로드한 업데이트 파일이 올바르지 않습니다."
    );

    swap_executable(&exe, &binary)?;
    let version = format!("v{}.{}.{}", latest.0, latest.1, latest.2);
    Ok(Some((version, exe)))
}

fn swap_executable(current_exe: &Path, new_binary: &[u8]) -> Result<()> {
    let staged = staged_exe_path(current_exe);
    let old = old_exe_path(current_exe);
    let _ = fs::remove_file(&staged);
    let _ = fs::remove_file(&old);

    let mut file = fs::File::create(&staged).context("업데이트 임시 파일을 만들지 못했습니다.")?;
    file.write_all(new_binary)?;
    file.sync_all()?;
    drop(file);

    fs::rename(current_exe, &old).context("기존 실행 파일을 교체 준비하지 못했습니다.")?;
    if let Err(err) = fs::rename(&staged, current_exe) {
        let _ = fs::rename(&old, current_exe);
        let _ = fs::remove_file(&staged);
        return Err(err).context("새 실행 파일로 교체하지 못했습니다.");
    }
    Ok(())
}

fn old_exe_path(exe: &Path) -> PathBuf {
    let mut os = exe.as_os_str().to_os_string();
    os.push(".old");
    PathBuf::from(os)
}

fn staged_exe_path(exe: &Path) -> PathBuf {
    let mut os = exe.as_os_str().to_os_string();
    os.push(".new");
    PathBuf::from(os)
}

pub fn parse_version(text: &str) -> Option<(u32, u32, u32)> {
    let clean = text.trim().trim_start_matches(['v', 'V']);
    let core = clean.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    Some((major, minor, patch))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_compares_semver_tags() {
        assert_eq!(parse_version("v0.3.0"), Some((0, 3, 0)));
        assert_eq!(parse_version("0.3.1"), Some((0, 3, 1)));
        assert_eq!(parse_version("v1.2.3-beta.1"), Some((1, 2, 3)));
        assert!(parse_version("v0.3.1") > parse_version("0.3.0"));
        assert!(parse_version("v0.3.0") <= parse_version("0.3.0"));
        assert_eq!(parse_version("invalid"), None);
    }

    #[test]
    fn swaps_executable_atomically_and_leaves_backup_for_cleanup() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let exe = dir.path().join("timerecoder.exe");
        fs::write(&exe, b"MZold-version")?;
        swap_executable(&exe, b"MZnew-version")?;
        assert_eq!(fs::read(&exe)?, b"MZnew-version");
        assert_eq!(fs::read(old_exe_path(&exe))?, b"MZold-version");
        assert!(!staged_exe_path(&exe).exists());
        Ok(())
    }
}
