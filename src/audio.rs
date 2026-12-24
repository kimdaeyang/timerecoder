use std::{
    fs,
    io::BufWriter,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use hound::{SampleFormat, WavSpec, WavWriter};
use wasapi::{AudioClient, DeviceEnumerator, Direction, SampleType, StreamMode, WaveFormat};
use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

const SAMPLE_RATE: u32 = 48_000;
const CHANNELS: u16 = 2;
const BYTES_PER_FRAME: usize = CHANNELS as usize * 2;
const HNS_PER_SEC: i128 = 10_000_000;
const POLL: Duration = Duration::from_millis(8);
const DRAIN: Duration = Duration::from_millis(150);
pub const MAX_LATE: Duration = Duration::from_secs(1);
pub const MAX_WAV_SECONDS: i64 =
    (u32::MAX as i64 - 64) / (SAMPLE_RATE as i64 * BYTES_PER_FRAME as i64);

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
) -> Result<Option<Saved>> {
    if path.try_exists()? {
        return Ok(None);
    }
    if stop.load(Ordering::Relaxed) {
        return Ok(None);
    }
    let dir = path.parent().context("녹음 폴더를 찾을 수 없습니다.")?;
    fs::create_dir_all(dir)?;
    let mut file = tempfile::Builder::new()
        .prefix(".recording-")
        .suffix(".wav.part")
        .tempfile_in(dir)?;
    let mut output = WavWriter::new(
        BufWriter::new(file.as_file_mut()),
        WavSpec {
            channels: CHANNELS,
            sample_rate: SAMPLE_RATE,
            bits_per_sample: 16,
            sample_format: SampleFormat::Int,
        },
    )?;

    let mut captured = CaptureState::default();
    let result = capture(&mut output, start, duration, stop, &mut captured);
    let warning = match &result {
        Ok(true) if !captured.signal => {
            Some("기본 출력 장치에서 들리는 신호가 없어 무음으로 저장했습니다.".to_owned())
        }
        Ok(true) => None,
        Ok(false) | Err(_) if captured.frames == 0 => return result.map(|_| None),
        Ok(false) => Some("녹음이 중단되어 수집된 부분만 저장했습니다.".to_owned()),
        Err(error) => Some(format!("녹음 오류로 수집된 부분만 저장했습니다. {error:#}")),
    };
    let partial = !matches!(result, Ok(true));
    output.finalize()?;
    file.as_file().sync_all()?;
    let path = if partial {
        let stem = path
            .file_stem()
            .context("녹음 파일명을 확인하세요.")?
            .to_string_lossy();
        path.with_file_name(format!(
            "{stem}_partial_{}.wav",
            uuid::Uuid::new_v4().simple()
        ))
    } else {
        path.to_owned()
    };
    file.persist_noclobber(&path)?;
    Ok(Some(Saved { path, warning }))
}

#[derive(Default)]
struct CaptureState {
    frames: i64,
    packet_end: Option<i64>,
    signal: bool,
}

fn capture(
    output: &mut WavWriter<BufWriter<&mut fs::File>>,
    start: Instant,
    duration: Duration,
    stop: &AtomicBool,
    state: &mut CaptureState,
) -> Result<bool> {
    wasapi::initialize_mta().ok()?;
    let _com = Com;
    let client = prepare_loopback()?;
    let capture = client.get_audiocaptureclient()?;
    let start_hns = qpc_at(start)?;
    let end = start + duration;
    let limit = frames_at(duration.as_nanos() as i128 / 100);
    ensure!(
        limit > 0 && limit as u64 * BYTES_PER_FRAME as u64 <= u64::from(u32::MAX) - 64,
        "녹음 길이가 WAV 용량 제한을 벗어났습니다."
    );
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
            let mut writer = output.get_i16_writer((bytes.len() / 2) as u32);
            for pair in bytes.as_chunks::<2>().0 {
                writer.write_sample(i16::from_le_bytes(*pair));
            }
            writer.flush()?;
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

fn prepare_loopback() -> Result<AudioClient> {
    let device = DeviceEnumerator::new()?
        .get_default_device(Direction::Render)
        .context("Windows 기본 출력 장치를 찾을 수 없습니다.")?;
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

fn write_silence(output: &mut WavWriter<BufWriter<&mut fs::File>>, mut frames: i64) -> Result<()> {
    while frames > 0 {
        let block = frames.min(i64::from(SAMPLE_RATE));
        let count = block as u32 * u32::from(CHANNELS);
        let mut writer = output.get_i16_writer(count);
        for _ in 0..count {
            writer.write_sample(0);
        }
        writer.flush()?;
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
    #[ignore = "requires a Windows playback endpoint"]
    fn initializes_loopback_without_starting_the_stream() {
        wasapi::initialize_mta().ok().unwrap();
        let _com = Com;
        let client = prepare_loopback().unwrap();
        let _capture = client.get_audiocaptureclient().unwrap();
    }
}
