use std::{
    fs,
    io::{BufWriter, Read, Seek, Write},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use wasapi::{
    AudioClient, Device, DeviceEnumerator, DeviceState, Direction, SampleType, StreamMode,
    WaveFormat,
};
use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

const SAMPLE_RATE: u32 = 48_000;
const CHANNELS: u16 = 2;
const BYTES_PER_FRAME: usize = CHANNELS as usize * 2;
const HNS_PER_SEC: i128 = 10_000_000;
const POLL: Duration = Duration::from_millis(8);
const DRAIN: Duration = Duration::from_millis(150);
pub const MAX_LATE: Duration = Duration::from_secs(1);

#[derive(Default)]
pub struct Peak([AtomicU32; 2]);

impl Peak {
    fn observe(&self, values: &[f32]) {
        let Some(&left) = values.first() else { return };
        let right = values.get(1).copied().unwrap_or(left);
        for (slot, value) in self.0.iter().zip([left, right]) {
            slot.fetch_max(value.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
        }
    }

    fn observe_pcm(&self, bytes: &[u8]) {
        let mut peaks = [0u16; 2];
        for &[a, b, c, d] in bytes.as_chunks::<4>().0 {
            peaks[0] = peaks[0].max(i16::from_le_bytes([a, b]).unsigned_abs());
            peaks[1] = peaks[1].max(i16::from_le_bytes([c, d]).unsigned_abs());
        }
        self.observe(&peaks.map(|v| f32::from(v) / 32768.0));
    }

    pub fn take(&self) -> [f32; 2] {
        self.0
            .each_ref()
            .map(|slot| f32::from_bits(slot.swap(0, Ordering::Relaxed)))
    }
}

pub struct Source {
    pub device_id: Option<String>,
    pub peak: Arc<Peak>,
}

#[derive(Default, Clone)]
pub struct Endpoints {
    pub devices: Vec<(String, String)>,
    pub selected: String,
    pub error: Option<String>,
}

pub struct Monitor {
    commands: mpsc::Sender<Option<String>>,
    pub endpoints: Arc<RwLock<Endpoints>>,
    pub peak: Arc<Peak>,
}

impl Monitor {
    pub fn start(selected: Option<String>) -> Result<Self> {
        let (commands, changes) = mpsc::channel();
        let endpoints = Arc::new(RwLock::new(Endpoints::default()));
        let peak = Arc::new(Peak::default());
        let shared = endpoints.clone();
        let meter = peak.clone();
        thread::Builder::new()
            .name("endpoint meter".into())
            .spawn(move || {
                if let Err(error) = monitor(selected, changes, &shared, &meter) {
                    shared.write().unwrap().error = Some(format!("{error:#}"));
                }
            })?;
        Ok(Self {
            commands,
            endpoints,
            peak,
        })
    }

    pub fn select(&self, id: Option<String>) {
        let _ = self.commands.send(id);
    }
}

fn endpoint(enumerator: &DeviceEnumerator, id: Option<&str>) -> Result<Device> {
    let device = match id {
        Some(id) => enumerator
            .get_device(id)
            .context("선택한 장치를 찾을 수 없습니다.")?,
        None => enumerator
            .get_default_device(Direction::Render)
            .context("Windows 기본 출력 장치를 찾을 수 없습니다.")?,
    };
    ensure!(
        device.get_state()? == DeviceState::Active,
        "선택한 장치가 연결되지 않았습니다."
    );
    Ok(device)
}

// Read channel peaks from the endpoint meter. No capture stream is opened while idle.
fn monitor(
    mut selected: Option<String>,
    changes: mpsc::Receiver<Option<String>>,
    shared: &RwLock<Endpoints>,
    peak: &Peak,
) -> Result<()> {
    wasapi::initialize_mta().ok()?;
    let _com = Com;
    let enumerator = DeviceEnumerator::new()?;
    loop {
        let mut list = Endpoints::default();
        for (direction, label) in [(Direction::Render, "출력"), (Direction::Capture, "입력")] {
            if let Ok(collection) = enumerator.get_device_collection(direction) {
                for index in 0..collection.get_nbr_devices().unwrap_or(0) {
                    if let Ok(device) = collection.get_device_at_index(index)
                        && let (Ok(id), Ok(name)) = (device.get_id(), device.get_friendlyname())
                    {
                        list.devices.push((id, format!("{label} · {name}")));
                    }
                }
            }
        }
        let mut meter = endpoint(&enumerator, selected.as_deref()).and_then(|device| {
            list.selected = device.get_friendlyname()?;
            Ok(device.get_audiometerinformation()?)
        });
        if let Err(error) = &meter {
            list.error = Some(format!("{error:#}"));
        }
        *shared.write().unwrap() = list;
        // Re-resolve the Windows default and hot-plugged devices periodically.
        for _ in 0..100 {
            if let Ok(current) = &meter {
                match current.get_channels_peak_values() {
                    Ok(values) => peak.observe(&values),
                    Err(error) => {
                        shared.write().unwrap().error = Some(error.to_string());
                        // Keep polling for device changes without spinning on an invalid endpoint.
                        meter = Err(error.into());
                    }
                }
            }
            match changes.recv_timeout(Duration::from_millis(25)) {
                Ok(id) => {
                    selected = id;
                    peak.take();
                    break;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
    }
}

pub struct Saved {
    pub path: PathBuf,
    pub warning: Option<String>,
}

struct Com;

impl Drop for Com {
    fn drop(&mut self) {
        // The capture thread initialized COM and dropped its audio clients first.
        unsafe { wasapi::deinitialize() };
    }
}

pub fn record(
    path: &Path,
    start: Instant,
    duration: Duration,
    stop: &AtomicBool,
    source: &Source,
) -> Result<Option<Saved>> {
    if stop.load(Ordering::Relaxed) {
        return Ok(None);
    }
    let dir = path.parent().context("녹음 폴더를 찾을 수 없습니다.")?;
    fs::create_dir_all(dir)?;
    encode(path, |output, state| {
        capture(output, start, duration, stop, state, source)
    })
}

pub fn copy_numeric_backup(source: &Path, target: &Path) -> Result<PathBuf> {
    let dir = target.parent().context("바탕화면 경로를 찾을 수 없습니다.")?;
    fs::create_dir_all(dir)?;
    let stem = target
        .file_stem()
        .and_then(|s| s.to_str())
        .context("바탕화면 파일 이름이 올바르지 않습니다.")?;
    let ext = target
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("mp3");

    let mut temp = tempfile::Builder::new()
        .prefix(&format!("{stem}_"))
        .suffix(".mp3.part")
        .tempfile_in(dir)?;
    let mut input = fs::File::open(source)?;
    std::io::copy(&mut input, temp.as_file_mut())?;
    temp.as_file_mut().sync_all()?;
    let temp_path = temp.into_temp_path();

    for index in 1..1000_u32 {
        let candidate = if index == 1 {
            dir.join(format!("{stem}.{ext}"))
        } else {
            dir.join(format!("{stem}{index}.{ext}"))
        };
        if !candidate.exists() && fs::rename(&temp_path, &candidate).is_ok() {
            return Ok(candidate);
        }
    }
    let _ = fs::remove_file(&temp_path);
    anyhow::bail!("바탕화면에 저장할 파일 이름을 만들지 못했습니다.")
}

pub fn ffmpeg() -> Command {
    let binary = std::env::current_exe()
        .ok()
        .map(|exe| exe.with_file_name("ffmpeg.exe"))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from("ffmpeg"));
    let mut command = Command::new(binary);
    command
        .creation_flags(0x0800_0000)
        .args(["-nostdin", "-hide_banner", "-loglevel", "error"]);
    command
}

const FFMPEG_URLS: &[&str] = &[
    "https://www.gyan.dev/ffmpeg/builds/ffmpeg-release-essentials.zip",
    "https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-win64-gpl.zip",
];
const MIN_FFMPEG_BYTES: u64 = 1_000_000;

pub fn encoder_available() -> bool {
    ffmpeg().arg("-encoders").output().is_ok_and(|output| {
        output.status.success()
            && String::from_utf8_lossy(&output.stdout)
                .split_whitespace()
                .any(|name| name == "libmp3lame")
    })
}

pub fn download_ffmpeg_in_background() -> std::sync::mpsc::Receiver<Result<PathBuf>> {
    let (send, recv) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let _ = send.send(download_and_install_ffmpeg());
    });
    recv
}

fn download_and_install_ffmpeg() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("실행 파일 경로를 찾을 수 없습니다.")?;
    let install_dir = exe
        .parent()
        .context("설치 폴더 경로를 찾을 수 없습니다.")?;
    let target = install_dir.join("ffmpeg.exe");
    let staged = install_dir.join("ffmpeg.exe.part");

    // Fail fast if the installation directory is not writable before downloading ~100MB.
    fs::File::create(&staged)
        .context("설치 폴더에 ffmpeg.exe를 저장할 권한이 없습니다.")?;
    let _ = fs::remove_file(&staged);

    let agent = ureq::Agent::config_builder()
        .https_only(true)
        .timeout_global(Some(Duration::from_secs(300)))
        .build()
        .new_agent();

    let mut zip_file = tempfile::Builder::new()
        .prefix("ffmpeg-download-")
        .suffix(".zip")
        .tempfile()
        .context("임시 다운로드 파일을 만들지 못했습니다.")?;

    let mut last_error = None;
    let mut downloaded = false;
    for url in FFMPEG_URLS {
        zip_file.as_file_mut().set_len(0)?;
        zip_file.as_file_mut().seek(std::io::SeekFrom::Start(0))?;
        match agent
            .get(*url)
            .header("User-Agent", format!("timerecoder/{}", env!("CARGO_PKG_VERSION")))
            .call()
        {
            Ok(mut response) => {
                let mut reader = response.body_mut().as_reader();
                match std::io::copy(&mut reader, zip_file.as_file_mut()) {
                    Ok(bytes) if bytes >= MIN_FFMPEG_BYTES => {
                        zip_file.as_file_mut().flush()?;
                        downloaded = true;
                        break;
                    }
                    Ok(_) => {
                        last_error = Some(anyhow::anyhow!(
                            "다운로드한 FFmpeg 압축 파일 크기가 올바르지 않습니다."
                        ));
                    }
                    Err(err) => {
                        last_error = Some(
                            anyhow::Error::from(err)
                                .context("FFmpeg 압축 파일을 내려받는 중 오류가 발생했습니다."),
                        );
                    }
                }
            }
            Err(err) => {
                last_error = Some(
                    anyhow::Error::from(err).context("FFmpeg 다운로드 서버에 연결하지 못했습니다."),
                );
            }
        }
    }
    if !downloaded {
        return Err(last_error
            .unwrap_or_else(|| anyhow::anyhow!("FFmpeg 다운로드에 실패했습니다.")));
    }

    let zip_path = zip_file.into_temp_path();
    let extract_result = extract_ffmpeg_from_zip(&zip_path, &staged);
    drop(zip_path);
    if let Err(err) = extract_result {
        let _ = fs::remove_file(&staged);
        return Err(err);
    }

    let meta = fs::metadata(&staged).context("추출된 ffmpeg.exe를 확인하지 못했습니다.")?;
    let mut header = [0_u8; 2];
    {
        let mut f = fs::File::open(&staged)?;
        f.read_exact(&mut header)?;
    }
    if meta.len() < MIN_FFMPEG_BYTES || &header != b"MZ" {
        let _ = fs::remove_file(&staged);
        anyhow::bail!("추출된 ffmpeg.exe 파일이 올바르지 않습니다.");
    }

    let _ = fs::remove_file(&target);
    if let Err(err) = fs::rename(&staged, &target) {
        let _ = fs::remove_file(&staged);
        return Err(err).context("ffmpeg.exe를 설치 폴더로 옮기지 못했습니다.");
    }
    ensure!(
        encoder_available(),
        "설치된 FFmpeg에서 libmp3lame 인코더를 확인하지 못했습니다."
    );
    Ok(target)
}

fn extract_ffmpeg_from_zip(zip_path: &Path, dest: &Path) -> Result<()> {
    let script = r#"
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression.FileSystem
$zip = [IO.Compression.ZipFile]::OpenRead($env:FFMPEG_ZIP_PATH)
try {
    $entry = $zip.Entries | Where-Object { $_.Name -ieq 'ffmpeg.exe' } | Select-Object -First 1
    if (-not $entry) { throw 'ZIP 파일에서 ffmpeg.exe를 찾지 못했습니다.' }
    [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $env:FFMPEG_OUT_PATH, $true)
} finally {
    $zip.Dispose()
}
"#;
    let output = Command::new("powershell.exe")
        .creation_flags(0x0800_0000)
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("FFMPEG_ZIP_PATH", zip_path)
        .env("FFMPEG_OUT_PATH", dest)
        .output()
        .context("PowerShell로 FFmpeg 압축을 풀지 못했습니다.")?;
    ensure!(
        output.status.success(),
        "FFmpeg 압축 해제 실패: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

fn encode(
    path: &Path,
    collect: impl FnOnce(&mut dyn Write, &mut CaptureState) -> Result<bool>,
) -> Result<Option<Saved>> {
    let dir = path.parent().context("녹음 폴더를 찾을 수 없습니다.")?;
    let part = tempfile::Builder::new()
        .prefix(&format!(
            "{}_",
            path.file_stem().unwrap_or_default().to_string_lossy()
        ))
        .suffix(".mp3.part")
        .tempfile_in(dir)?
        .into_temp_path();
    let mut child = ffmpeg()
        .args([
            "-y",
            "-f",
            "s16le",
            "-ar",
            "48000",
            "-ac",
            "2",
            "-i",
            "pipe:0",
            "-c:a",
            "libmp3lame",
            "-b:a",
            "128k",
            "-f",
            "mp3",
        ])
        .arg(&part)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("MP3 녹음에 필요한 FFmpeg를 실행할 수 없습니다. PATH를 확인하세요.")?;
    let mut state = CaptureState::default();
    let mut output = BufWriter::with_capacity(32 * 1024, child.stdin.take().unwrap());
    let result = collect(&mut output, &mut state);
    let flush = output.flush();
    drop(output); // EOF lets the encoder finish its last frame and update the MP3 header.
    let status = child.wait();
    if state.frames == 0 {
        result?;
        return Ok(None);
    }
    let finalized = || -> Result<()> {
        flush?;
        let status = status?;
        ensure!(
            status.success(),
            "FFmpeg 종료 코드 {status} · 디스크 여유 공간과 libmp3lame을 확인하세요."
        );
        let file = fs::File::options().write(true).open(&part)?;
        ensure!(file.metadata()?.len() > 0, "MP3 파일이 비어 있습니다.");
        file.sync_all()?;
        Ok(())
    };
    if let Err(error) = finalized() {
        let path = part.keep()?;
        return Err(error.context(format!(
            "MP3 마무리 실패 · 임시 파일 확인 필요 · {}",
            path.display()
        )));
    }
    let warning = match &result {
        Ok(true) if !state.signal => {
            Some("선택 장치에서 신호가 없어 무음으로 저장했습니다.".to_owned())
        }
        Ok(true) => None,
        Ok(false) => Some("녹음이 중단되어 수집된 부분만 저장했습니다.".to_owned()),
        Err(error) => Some(format!("녹음 오류로 수집된 부분만 저장했습니다. {error:#}")),
    };
    let target = if matches!(result, Ok(true)) {
        path.to_owned()
    } else {
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        path.with_file_name(format!(
            "{stem}_partial_{}.mp3",
            uuid::Uuid::new_v4().simple()
        ))
    };
    let target = publish(part, &target)?;
    Ok(Some(Saved {
        path: target,
        warning,
    }))
}

// Distinct reservations can share an hour. Claim each name atomically at completion.
fn publish(mut part: tempfile::TempPath, target: &Path) -> Result<PathBuf> {
    let stem = target.file_stem().unwrap_or_default().to_string_lossy();
    let mut candidate = target.to_owned();
    let mut number = 1_u64;
    loop {
        match part.persist_noclobber(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
                part = error.path;
                number += 1;
                candidate = target.with_file_name(format!("{stem}_{number}.mp3"));
            }
            Err(error) => {
                let path = error.path.keep()?;
                return Err(error.error)
                    .with_context(|| format!("MP3 저장 실패 · 임시 파일 {}", path.display()));
            }
        }
    }
}

#[derive(Default)]
struct CaptureState {
    frames: i64,
    packet_end: Option<i64>,
    signal: bool,
}

fn capture(
    output: &mut dyn Write,
    start: Instant,
    duration: Duration,
    stop: &AtomicBool,
    state: &mut CaptureState,
    source: &Source,
) -> Result<bool> {
    wasapi::initialize_mta().ok()?;
    let _com = Com;
    let client = prepare_capture(source.device_id.as_deref())?;
    let capture = client.get_audiocaptureclient()?;
    let start_hns = qpc_at(start)?;
    let end = start + duration;
    let limit = frames_at(duration.as_nanos() as i128 / 100);
    ensure!(limit > 0, "녹음 길이를 확인하세요.");
    if stop.load(Ordering::Relaxed) {
        return Ok(false);
    }
    ensure!(
        Instant::now().saturating_duration_since(start) <= MAX_LATE,
        "출력 장치 준비가 늦어 예약을 건너뛰었습니다."
    );
    client.start_stream()?;
    let mut packet = Vec::new();
    let mut last_poll = Instant::now();
    let mut discontinuity = false;
    while !stop.load(Ordering::Relaxed) {
        let now = Instant::now();
        ensure!(
            now.duration_since(last_poll) <= Duration::from_secs(2),
            "절전 또는 시스템 지연으로 오디오 수집이 끊겼습니다."
        );
        last_poll = now;
        while let Some(frames) = capture.get_next_packet_size()?.filter(|frames| *frames > 0) {
            packet.resize(frames as usize * BYTES_PER_FRAME, 0);
            let (frames, info) = capture.read_from_device(&mut packet)?;
            if frames == 0 {
                break;
            }
            let timestamp = if info.timestamp == 0 || info.flags.timestamp_error {
                state.packet_end.unwrap_or_else(|| {
                    frames_at(qpc_at(Instant::now()).unwrap_or(start_hns) - start_hns)
                        - i64::from(frames)
                })
            } else {
                frames_at(i128::from(info.timestamp) - start_hns)
            };
            // Keep contiguous packets contiguous when the driver timestamps jitter slightly.
            let packet_start = state
                .packet_end
                .filter(|previous| {
                    !info.flags.data_discontinuity
                        && (timestamp - previous).abs() < i64::from(SAMPLE_RATE) / 100
                })
                .unwrap_or(timestamp);
            discontinuity |= info.flags.data_discontinuity && packet_start > 0 && state.frames > 0;
            let packet_end = packet_start + i64::from(frames);
            state.packet_end = Some(packet_end);
            let first = state.frames.max(packet_start);
            let last = limit.min(packet_end);
            if first >= last {
                continue;
            }
            write_silence(output, first - state.frames)?;
            state.frames = first;
            let from = (first - packet_start) as usize * BYTES_PER_FRAME;
            let to = (last - packet_start) as usize * BYTES_PER_FRAME;
            let bytes = &packet[from..to];
            state.signal |= bytes.iter().any(|byte| *byte != 0);
            output.write_all(bytes)?;
            source.peak.observe_pcm(bytes);
            state.frames = last;
        }
        if now >= end + DRAIN || state.frames == limit {
            client.stop_stream()?;
            ensure!(
                !discontinuity,
                "Windows가 녹음 중 오디오 패킷 손실을 보고했습니다."
            );
            write_silence(output, limit - state.frames)?;
            state.frames = limit;
            return Ok(true);
        }
        thread::sleep(POLL);
    }
    client.stop_stream()?;
    Ok(false)
}

fn prepare_capture(device_id: Option<&str>) -> Result<AudioClient> {
    let device = endpoint(&DeviceEnumerator::new()?, device_id)?;
    let mut client = device.get_iaudioclient()?;
    let format = WaveFormat::new(
        16,
        16,
        SampleType::Int,
        SAMPLE_RATE as usize,
        CHANNELS as usize,
        None,
    );
    client.initialize_client(
        &format,
        Direction::Capture,
        StreamMode::PollingShared {
            autoconvert: true,
            buffer_duration_hns: 2_000_000,
        },
        None,
    )?;
    Ok(client)
}

fn write_silence(output: &mut dyn Write, mut frames: i64) -> Result<()> {
    const EMPTY: [u8; 16_384] = [0; 16_384];
    while frames > 0 {
        let block = frames.min((EMPTY.len() / BYTES_PER_FRAME) as i64);
        output.write_all(&EMPTY[..block as usize * BYTES_PER_FRAME])?;
        frames -= block;
    }
    Ok(())
}

fn frames_at(relative_hns: i128) -> i64 {
    (relative_hns * i128::from(SAMPLE_RATE)).div_euclid(HNS_PER_SEC) as i64
}

fn qpc_at(target: Instant) -> Result<i128> {
    let mut ticks = 0;
    let mut frequency = 0;
    // Both Win32 calls write one signed 64-bit value to the provided pointer.
    let ok = unsafe {
        QueryPerformanceFrequency(&mut frequency) != 0 && QueryPerformanceCounter(&mut ticks) != 0
    };
    let now = Instant::now();
    ensure!(
        ok && frequency > 0,
        "Windows 성능 카운터를 읽을 수 없습니다."
    );
    let offset = if target >= now {
        target.duration_since(now).as_nanos() as i128 / 100
    } else {
        -(now.duration_since(target).as_nanos() as i128 / 100)
    };
    Ok(i128::from(ticks) * HNS_PER_SEC / i128::from(frequency) + offset)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_hour_archives_keep_both_files() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("2026122408_아침방송.mp3");
        fs::write(&target, b"original")?;
        let part = tempfile::NamedTempFile::new_in(dir.path())?.into_temp_path();
        fs::write(&part, b"second")?;
        let saved = publish(part, &target)?;
        assert!(saved.ends_with("2026122408_아침방송_2.mp3"));
        assert_eq!(fs::read(target)?, b"original");
        assert_eq!(fs::read(saved)?, b"second");
        Ok(())
    }

    #[test]
    #[ignore = "requires ffmpeg and ffprobe on PATH"]
    fn archives_stereo_mp3_and_edits_a_copy_without_replacing_the_original() -> Result<()> {
        use crate::trim;
        assert!(encoder_available());
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("아침 방송.mp3");
        let saved = encode(&target, |output, state| {
            write_silence(output, i64::from(SAMPLE_RATE) * 2)?;
            state.frames = i64::from(SAMPLE_RATE) * 2;
            Ok(true)
        })?
        .unwrap();
        assert_eq!(saved.path, target);
        assert!(saved.warning.is_some());
        assert_eq!(dir.path().read_dir()?.count(), 1);
        let info = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-show_entries",
                "stream=codec_name,sample_rate,bit_rate,channels",
                "-of",
                "json",
            ])
            .arg(&target)
            .output()?;
        ensure!(
            info.status.success(),
            "{}",
            String::from_utf8_lossy(&info.stderr)
        );
        let metadata: serde_json::Value = serde_json::from_slice(&info.stdout)?;
        let stream = &metadata["streams"][0];
        assert_eq!(stream["codec_name"], "mp3");
        assert_eq!(stream["sample_rate"], "48000");
        assert_eq!(stream["channels"], 2);
        assert_eq!(stream["bit_rate"], "128000");

        let original = fs::read(&target)?;
        let waveform = trim::waveform(&target)?;
        assert_eq!(waveform.frames, 2 * waveform.rate);
        let copy = dir.path().join("편집본.mp3");
        trim::export(&target, &copy, waveform.rate / 2, waveform.rate * 3 / 2)?;
        let trimmed = trim::waveform(&copy)?;
        assert_eq!(trimmed.frames, trimmed.rate);
        assert_eq!(fs::read(&target)?, original);
        Ok(())
    }

    #[test]
    #[ignore = "requires ffmpeg on PATH"]
    fn interrupted_broadcast_is_marked_partial() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let target = folder.path().join("broadcast.mp3");
        let saved = encode(&target, |output, state| {
            write_silence(output, 48_000)?;
            state.frames = 48_000;
            Ok(false)
        })?
        .unwrap();
        assert!(!target.exists());
        assert!(saved.path.exists() && saved.path.to_string_lossy().contains("_partial_"));
        assert_eq!(saved.path.extension().unwrap(), "mp3");
        assert!(saved.warning.is_some());
        Ok(())
    }

    #[test]
    #[ignore = "requires a Windows playback endpoint"]
    fn default_endpoint_and_explicit_selection_have_the_same_idle_meter() -> Result<()> {
        wasapi::initialize_mta().ok()?;
        let _com = Com;
        let enumerator = DeviceEnumerator::new()?;
        let default = endpoint(&enumerator, None)?;
        let id = default.get_id()?;
        let selected = endpoint(&enumerator, Some(&id))?;
        assert_eq!(selected.get_direction(), Direction::Render);
        assert_eq!(selected.get_id()?, id);
        let meter = selected.get_audiometerinformation()?;
        assert!((0.0..=1.0).contains(&meter.get_peak_value()?));
        assert!(endpoint(&enumerator, Some("missing-timerecoder-endpoint")).is_err());
        Ok(())
    }

    #[test]
    #[ignore = "requires a Windows playback endpoint"]
    fn initializes_loopback_without_starting_the_stream() {
        wasapi::initialize_mta().ok().unwrap();
        let _com = Com;
        let client = prepare_capture(None).unwrap();
        let _capture = client.get_audiocaptureclient().unwrap();
    }

    #[test]
    fn peak_retains_loudest_signed_sample_until_ui_reads_it() {
        let peak = Peak::default();
        peak.observe_pcm(&[0, 0, 0, 128]);
        peak.observe_pcm(&[0, 64, 0, 0]);
        assert_eq!(peak.take(), [0.5, 1.0]);
        assert_eq!(peak.take(), [0.0, 0.0]);
        peak.observe_pcm(&[0, 64, 0, 0]);
        assert_eq!(peak.take(), [0.5, 0.0]);
        peak.observe(&[0.25]);
        assert_eq!(peak.take(), [0.25, 0.25]);
    }

    #[test]
    fn extracts_ffmpeg_exe_from_nested_zip_with_korean_path() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let nested = dir.path().join("녹음톡_테스트").join("ffmpeg-test").join("bin");
        fs::create_dir_all(&nested)?;
        let fake_ffmpeg = nested.join("ffmpeg.exe");
        fs::write(&fake_ffmpeg, b"MZfake-ffmpeg-binary")?;

        let zip_path = dir.path().join("녹음톡_테스트").join("ffmpeg.zip");
        let status = Command::new("powershell.exe")
            .creation_flags(0x0800_0000)
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "Compress-Archive -Path $env:TEST_SRC -DestinationPath $env:TEST_ZIP -Force",
            ])
            .env("TEST_SRC", dir.path().join("녹음톡_테스트").join("ffmpeg-test"))
            .env("TEST_ZIP", &zip_path)
            .status()?;
        assert!(status.success());

        let out_path = dir.path().join("녹음톡_테스트").join("extracted_ffmpeg.exe");
        extract_ffmpeg_from_zip(&zip_path, &out_path)?;
        assert_eq!(fs::read(&out_path)?, b"MZfake-ffmpeg-binary");
        Ok(())
    }

    #[test]
    fn copy_numeric_backup_copies_and_keeps_digits_only_on_collision() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let src = dir.path().join("2026122908_영동포커스.mp3");
        fs::write(&src, b"mp3-data-1")?;
        let target = dir.path().join("2026122908.mp3");

        let first = copy_numeric_backup(&src, &target)?;
        assert_eq!(first, target);
        assert_eq!(fs::read(&first)?, b"mp3-data-1");

        fs::write(&src, b"mp3-data-2")?;
        let second = copy_numeric_backup(&src, &target)?;
        assert_eq!(second, dir.path().join("20261229082.mp3"));
        assert_eq!(fs::read(&second)?, b"mp3-data-2");
        assert!(
            second
                .file_stem()
                .unwrap()
                .to_str()
                .unwrap()
                .chars()
                .all(|c| c.is_ascii_digit())
        );
        Ok(())
    }
}
