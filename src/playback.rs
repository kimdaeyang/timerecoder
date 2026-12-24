use std::{
    io::Read,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use cpal::{
    FromSample, SampleFormat, SizedSample, StreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};

const BLOCK: usize = 1024;
type Stereo = [f32; 2];

#[derive(Default)]
struct Progress {
    stop: AtomicBool,
    played: AtomicU64,
    drained: AtomicBool,
    failed: AtomicBool,
}

pub struct Playback {
    start: f64,
    progress: Arc<Progress>,
    rate: Arc<AtomicU64>,
    completion: mpsc::Receiver<Result<()>>,
}

impl Playback {
    pub fn start(path: &Path, start: f64, end: f64, gate: Arc<AtomicBool>) -> Result<Self> {
        ensure!(end > start, "미리 들을 구간이 없습니다.");
        ensure!(
            !gate.load(Ordering::Acquire),
            "예약 녹음 중에는 미리듣기가 중지됩니다."
        );
        let progress = Arc::new(Progress::default());
        let rate = Arc::new(AtomicU64::new(1));
        let (tx, completion) = mpsc::channel();
        let path = path.to_owned();
        let status = progress.clone();
        let output_rate = rate.clone();
        thread::Builder::new()
            .name("editor playback".into())
            .spawn(move || {
                let result = play_file(path, start, end, &status, &output_rate, &gate);
                let _ = tx.send(result);
            })?;
        Ok(Self {
            start,
            progress,
            rate,
            completion,
        })
    }

    pub fn position(&self) -> f64 {
        self.start
            + self.progress.played.load(Ordering::Acquire) as f64
                / self.rate.load(Ordering::Acquire) as f64
    }

    pub fn result(&self) -> Option<Result<()>> {
        match self.completion.try_recv() {
            Ok(result) => Some(result),
            Err(mpsc::TryRecvError::Disconnected) => {
                Some(Err(anyhow::anyhow!("미리듣기 작업이 중단되었습니다.")))
            }
            Err(mpsc::TryRecvError::Empty) => None,
        }
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        self.progress.stop.store(true, Ordering::Release);
    }
}

struct Output {
    chunks: mpsc::Receiver<Vec<Stereo>>,
    block: std::vec::IntoIter<Stereo>,
    channels: usize,
    progress: Arc<Progress>,
    gate: Arc<AtomicBool>,
}

impl Output {
    fn fill<T: SizedSample + FromSample<f32>>(&mut self, data: &mut [T]) {
        data.fill(T::EQUILIBRIUM);
        if self.progress.stop.load(Ordering::Acquire) || self.gate.load(Ordering::Acquire) {
            return;
        }
        let mut count = 0;
        for frame in data.chunks_exact_mut(self.channels) {
            if self.block.len() == 0 {
                match self.chunks.try_recv() {
                    Ok(block) => self.block = block.into_iter(),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        // Let the previous callback's final block reach the device.
                        if count == 0 {
                            self.progress.drained.store(true, Ordering::Release);
                        }
                        break;
                    }
                }
            }
            let Some([left, right]) = self.block.next() else {
                break;
            };
            if self.channels == 1 {
                frame[0] = T::from_sample((left + right) * 0.5);
            } else {
                frame[0] = T::from_sample(left);
                frame[1] = T::from_sample(right);
            }
            count += 1;
        }
        self.progress.played.fetch_add(count, Ordering::Release);
    }
}

fn stream<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: &StreamConfig,
    mut output: Output,
) -> Result<cpal::Stream> {
    let status = output.progress.clone();
    Ok(device.build_output_stream(
        config,
        move |data: &mut [T], _| output.fill(data),
        move |_| status.failed.store(true, Ordering::Release),
        None,
    )?)
}

// Only a short bounded queue is decoded, including for multi-hour archives.
// Start FFmpeg at the requested point so seeking never scans the entire prefix.
fn play_file(
    path: PathBuf,
    start: f64,
    end: f64,
    progress: &Arc<Progress>,
    rate: &AtomicU64,
    gate: &Arc<AtomicBool>,
) -> Result<()> {
    let device = cpal::default_host()
        .default_output_device()
        .context("기본 재생 장치가 없습니다.")?;
    let supported = device.default_output_config()?;
    let config = supported.config();
    let hz = config.sample_rate.0;
    rate.store(u64::from(hz), Ordering::Release);
    let (tx, rx) = mpsc::sync_channel(8);
    let output = Output {
        chunks: rx,
        block: Vec::new().into_iter(),
        channels: usize::from(config.channels),
        progress: progress.clone(),
        gate: gate.clone(),
    };
    let output_stream = match supported.sample_format() {
        SampleFormat::F32 => stream::<f32>(&device, &config, output),
        SampleFormat::I16 => stream::<i16>(&device, &config, output),
        SampleFormat::U16 => stream::<u16>(&device, &config, output),
        SampleFormat::I32 => stream::<i32>(&device, &config, output),
        other => bail!("지원하지 않는 재생 장치 형식 · {other}"),
    }?;
    let stopped = || progress.stop.load(Ordering::Acquire) || gate.load(Ordering::Acquire);
    if stopped() {
        return Ok(());
    }
    let mut child = crate::audio::ffmpeg()
        .arg("-ss")
        .arg(format!("{start:.9}"))
        .arg("-i")
        .arg(path)
        .arg("-t")
        .arg(format!("{:.9}", end - start))
        .args([
            "-vn",
            "-ac",
            "2",
            "-ar",
            &hz.to_string(),
            "-f",
            "f32le",
            "pipe:1",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("FFmpeg 미리듣기 실행 실패")?;
    let mut pipe = child.stdout.take().unwrap();
    let result = (|| -> Result<()> {
        output_stream.play()?;
        let mut bytes = Vec::with_capacity(BLOCK * 8);
        while !stopped() {
            ensure!(
                !progress.failed.load(Ordering::Acquire),
                "오디오 출력이 끊겼습니다."
            );
            bytes.clear();
            if (&mut pipe)
                .take((BLOCK * 8) as u64)
                .read_to_end(&mut bytes)?
                == 0
            {
                break;
            }
            ensure!(bytes.len().is_multiple_of(8), "오디오 데이터가 끊겼습니다.");
            let mut block: Vec<Stereo> = bytes
                .as_chunks::<8>()
                .0
                .iter()
                .map(|frame| {
                    let [left, right] = frame.as_chunks::<4>().0 else {
                        unreachable!()
                    };
                    [f32::from_le_bytes(*left), f32::from_le_bytes(*right)]
                })
                .collect();
            while !stopped() {
                ensure!(
                    !progress.failed.load(Ordering::Acquire),
                    "오디오 출력이 끊겼습니다."
                );
                match tx.try_send(block) {
                    Ok(()) => break,
                    Err(mpsc::TrySendError::Full(pending)) => {
                        block = pending;
                        thread::sleep(Duration::from_millis(4));
                    }
                    Err(mpsc::TrySendError::Disconnected(_)) => bail!("재생 장치 연결 끊김"),
                }
            }
        }
        drop(tx);
        while !stopped() && !progress.drained.load(Ordering::Acquire) {
            ensure!(
                !progress.failed.load(Ordering::Acquire),
                "오디오 출력이 끊겼습니다."
            );
            thread::sleep(Duration::from_millis(6));
        }
        Ok(())
    })();
    drop(output_stream);
    drop(pipe);
    if stopped() || result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    result?;
    if !stopped() {
        ensure!(
            status.success() && progress.played.load(Ordering::Acquire) > 0,
            "선택한 위치의 오디오를 재생하지 못했습니다."
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn clock_counts_output_frames_and_freezes_for_buffering_and_recording() {
        let (tx, rx) = mpsc::sync_channel(2);
        let mut out = Output {
            chunks: rx,
            block: vec![].into_iter(),
            channels: 2,
            progress: Arc::default(),
            gate: Arc::default(),
        };
        let mut data = [1.0_f32; 4];
        out.fill(&mut data);
        assert_eq!(out.progress.played.load(Ordering::Relaxed), 0);
        assert_eq!(data, [0.0; 4]);
        tx.send(vec![[0.5, -0.25]; 3]).unwrap();
        out.fill(&mut data);
        assert_eq!(data, [0.5, -0.25, 0.5, -0.25]);
        out.gate.store(true, Ordering::Release);
        out.fill(&mut data);
        assert_eq!(data, [0.; 4]);
        assert_eq!(out.progress.played.load(Ordering::Relaxed), 2);
    }
    #[test]
    #[ignore = "requires a Windows playback device and FFmpeg"]
    fn playback_uses_the_requested_interval_on_the_default_output() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let wav = dir.path().join("편집 미리듣기.wav");
        let mut writer = hound::WavWriter::create(
            &wav,
            hound::WavSpec {
                channels: 2,
                sample_rate: 48000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )?;
        for _ in 0..(48_000 * 2 * 6) {
            writer.write_sample(0_i16)?;
        }
        writer.finalize()?;
        let target = dir.path().join("archive.mp3");
        crate::trim::export(&wav, &target, 0, 6 * 48_000, crate::trim::Format::Mp3)?;
        for file in [&wav, &target] {
            let player = Playback::start(file, 3.0, 3.5, Arc::default())?;
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            loop {
                if let Some(result) = player.result() {
                    result?;
                    break;
                }
                ensure!(std::time::Instant::now() < deadline, "playback timeout");
                thread::sleep(Duration::from_millis(20));
            }
            assert!(
                (player.position() - 3.5).abs() < 0.003,
                "unexpected end: {}",
                player.position()
            );
        }
        Ok(())
    }
}
