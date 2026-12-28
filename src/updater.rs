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
const LATEST_RELEASE_WEB_URL: &str = "https://github.com/kimdaeyang/timerecoder/releases/latest";
const RELEASE_TAG_API_PREFIX: &str = "https://api.github.com/repos/kimdaeyang/timerecoder/releases/tags/";
const RELEASE_DOWNLOAD_PREFIX: &str = "https://github.com/kimdaeyang/timerecoder/releases/download/";
const ASSET_NAME: &str = "녹음톡.exe";
const ASSET_NAME_ENCODED: &str = "%EB%85%B9%EC%9D%8C%ED%86%A1.exe";
const LEGACY_ASSET_NAME: &str = "timerecoder.exe";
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
    #[serde(default)]
    label: Option<String>,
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
    let user_agent = format!("timerecoder/{CURRENT_VERSION}");
    let tag = fetch_latest_tag(&user_agent)?;
    let Some(latest) = parse_version(&tag) else {
        return Ok(None);
    };
    let Some(current) = parse_version(CURRENT_VERSION) else {
        return Ok(None);
    };
    if latest <= current {
        return Ok(None);
    }

    let download_agent = ureq::Agent::config_builder()
        .https_only(true)
        .timeout_global(Some(Duration::from_secs(120)))
        .build()
        .new_agent();

    let mut urls = Vec::new();
    if let Some(api_url) = fetch_release_asset_url(&download_agent, &tag, &user_agent) {
        urls.push(api_url);
    }
    for candidate in [
        format!("{RELEASE_DOWNLOAD_PREFIX}{tag}/{ASSET_NAME_ENCODED}"),
        format!("{RELEASE_DOWNLOAD_PREFIX}{tag}/{LEGACY_ASSET_NAME}"),
    ] {
        if !urls.contains(&candidate) {
            urls.push(candidate);
        }
    }

    let binary = download_first_valid(&download_agent, &urls, &user_agent)?;
    swap_executable(&exe, &binary)?;
    let version = format!("v{}.{}.{}", latest.0, latest.1, latest.2);
    Ok(Some((version, exe)))
}

fn fetch_latest_tag(user_agent: &str) -> Result<String> {
    let agent = ureq::Agent::config_builder()
        .https_only(true)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(30)))
        .build()
        .new_agent();
    let response = agent
        .head(LATEST_RELEASE_WEB_URL)
        .header("User-Agent", user_agent)
        .call()
        .context("업데이트 서버에 연결하지 못했습니다.")?;
    let status = response.status().as_u16();
    ensure!(
        matches!(status, 301 | 302 | 303 | 307 | 308),
        "업데이트 서버에 연결하지 못했습니다. (HTTP {status})"
    );
    let location = response
        .headers()
        .get("location")
        .and_then(|value| value.to_str().ok())
        .context("업데이트 주소 정보를 읽지 못했습니다.")?;
    extract_tag_from_location(location).context("최신 버전 태그를 해석하지 못했습니다.")
}

fn extract_tag_from_location(location: &str) -> Option<String> {
    let (_, after_tag) = location.split_once("/releases/tag/")?;
    let tag = after_tag
        .split(['?', '#', '/'])
        .next()?
        .trim();
    if tag.is_empty() {
        None
    } else {
        Some(tag.to_owned())
    }
}

fn fetch_release_asset_url(agent: &ureq::Agent, tag: &str, user_agent: &str) -> Option<String> {
    let url = format!("{RELEASE_TAG_API_PREFIX}{tag}");
    let mut response = agent
        .get(&url)
        .header("User-Agent", user_agent)
        .header("Accept", "application/vnd.github+json")
        .call()
        .ok()?;
    let bytes = response
        .body_mut()
        .with_config()
        .limit(512 * 1024)
        .read_to_vec()
        .ok()?;
    let release: Release = serde_json::from_slice(&bytes).ok()?;
    if release.draft || release.prerelease || release.tag_name != tag {
        return None;
    }
    find_release_asset(&release.assets).map(|asset| asset.browser_download_url.clone())
}

fn download_first_valid(
    agent: &ureq::Agent,
    urls: &[String],
    user_agent: &str,
) -> Result<Vec<u8>> {
    let mut last_error = None;
    for url in urls {
        match download_binary(agent, url, user_agent) {
            Ok(binary) => return Ok(binary),
            Err(err) => last_error = Some(err),
        }
    }
    Err(last_error.unwrap_or_else(|| anyhow::anyhow!("다운로드할 업데이트 파일을 찾지 못했습니다.")))
}

fn download_binary(agent: &ureq::Agent, url: &str, user_agent: &str) -> Result<Vec<u8>> {
    let mut download = agent
        .get(url)
        .header("User-Agent", user_agent)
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
    Ok(binary)
}

fn find_release_asset(assets: &[Asset]) -> Option<&Asset> {
    assets
        .iter()
        .find(|asset| {
            asset.name.eq_ignore_ascii_case(ASSET_NAME)
                || asset
                    .label
                    .as_deref()
                    .is_some_and(|label| label.eq_ignore_ascii_case(ASSET_NAME))
        })
        .or_else(|| {
            assets
                .iter()
                .find(|asset| asset.name.eq_ignore_ascii_case(LEGACY_ASSET_NAME))
        })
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
        let exe = dir.path().join("녹음톡.exe");
        fs::write(&exe, b"MZold-version")?;
        swap_executable(&exe, b"MZnew-version")?;
        assert_eq!(fs::read(&exe)?, b"MZnew-version");
        assert_eq!(fs::read(old_exe_path(&exe))?, b"MZold-version");
        assert!(!staged_exe_path(&exe).exists());
        Ok(())
    }

    #[test]
    fn prefers_korean_release_asset_by_name_or_label_with_legacy_fallback() {
        let by_name = vec![
            Asset {
                name: "timerecoder.exe".into(),
                label: None,
                browser_download_url: "https://example.invalid/legacy".into(),
            },
            Asset {
                name: "녹음톡.exe".into(),
                label: None,
                browser_download_url: "https://example.invalid/korean".into(),
            },
        ];
        assert_eq!(
            find_release_asset(&by_name).map(|a| a.browser_download_url.as_str()),
            Some("https://example.invalid/korean")
        );

        let by_label = vec![Asset {
            name: "default.exe".into(),
            label: Some("녹음톡.exe".into()),
            browser_download_url: "https://example.invalid/labeled".into(),
        }];
        assert_eq!(
            find_release_asset(&by_label).map(|a| a.browser_download_url.as_str()),
            Some("https://example.invalid/labeled")
        );

        let legacy_only = vec![Asset {
            name: "timerecoder.exe".into(),
            label: None,
            browser_download_url: "https://example.invalid/legacy".into(),
        }];
        assert_eq!(
            find_release_asset(&legacy_only).map(|a| a.browser_download_url.as_str()),
            Some("https://example.invalid/legacy")
        );
    }

    #[test]
    fn extracts_tag_from_github_latest_redirect_location() {
        assert_eq!(
            extract_tag_from_location(
                "https://github.com/kimdaeyang/timerecoder/releases/tag/v0.4.7"
            ),
            Some("v0.4.7".into())
        );
        assert_eq!(
            extract_tag_from_location("/kimdaeyang/timerecoder/releases/tag/v0.5.0?foo=bar"),
            Some("v0.5.0".into())
        );
        assert_eq!(
            extract_tag_from_location("https://github.com/kimdaeyang/timerecoder/releases"),
            None
        );
    }
}
