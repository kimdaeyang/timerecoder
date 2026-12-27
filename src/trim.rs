use std::{
    fs::File,
    io::{BufWriter, Read},
    path::Path,
    process::Stdio,
};

use anyhow::{Context, Result, ensure};
use hound::{Sample, SampleFormat, WavReader, WavWriter};

use crate::audio::ffmpeg;

const PEAK_LIMIT: usize = 4_000_000;
// Measure MP3 selections in samples at the waveform's display rate.
const PREVIEW_RATE: u32 = 8_000;

pub struct Waveform {
    pub peaks: Vec<(f32, f32)>,
    pub stride: u32,
    pub frames: u32,
    pub rate: u32,
    pub guides: Vec<f64>,
}

pub fn waveform(path: &Path) -> Result<Waveform> {
    if is_mp3(path) {
        return mp3_waveform(path);
    }
    let mut reader = WavReader::open(path).context("WAV 파일을 열 수 없습니다.")?;
    let spec = reader.spec();
    let frames = reader.duration();
    ensure!(
        frames > 0 && spec.sample_rate > 0,
        "편집할 오디오가 없습니다."
    );
    let stride = (spec.sample_rate / 500)
        .max(1)
        .max(frames.div_ceil(PEAK_LIMIT as u32));
    let bins = frames.div_ceil(stride) as usize;
    let channels = usize::from(spec.channels);
    let mut peaks = vec![(0_f32, 0_f32); bins];
    let mut tracker = (channels == 2).then(|| StereoTracker::new(spec.sample_rate));
    let mut left_sample = 0_f32;
    let mut add = |index: usize, amplitude: f32| {
        let bin = index / channels / stride as usize;
        let cell = &mut peaks[bin];
        cell.0 = cell.0.min(amplitude);
        cell.1 = cell.1.max(amplitude);
        if let Some(tracker) = tracker.as_mut() {
            if index % 2 == 0 {
                left_sample = amplitude;
            } else {
                tracker.push(left_sample, amplitude);
            }
        }
    };
    match spec.sample_format {
        SampleFormat::Int => {
            let scale = 2_f32.powi(i32::from(spec.bits_per_sample) - 1);
            for (index, sample) in reader.samples::<i32>().enumerate() {
                add(index, sample? as f32 / scale);
            }
        }
        SampleFormat::Float => {
            for (index, sample) in reader.samples::<f32>().enumerate() {
                add(index, sample?.clamp(-1.0, 1.0));
            }
        }
    }
    let duration = f64::from(frames) / f64::from(spec.sample_rate);
    let guides = tracker.map_or_else(Vec::new, |t| t.finish(duration));
    Ok(Waveform {
        peaks,
        frames,
        stride,
        rate: spec.sample_rate,
        guides,
    })
}

fn is_mp3(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("mp3"))
}

fn mp3_waveform(path: &Path) -> Result<Waveform> {
    let mut decoder = ffmpeg()
        .arg("-i")
        .arg(path)
        .args([
            "-vn",
            "-ac",
            "2",
            "-ar",
            &PREVIEW_RATE.to_string(),
            "-f",
            "s16le",
            "pipe:1",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("MP3를 열려면 PATH에 등록된 FFmpeg가 필요합니다.")?;
    let mut stream = decoder.stdout.take().unwrap();
    // A peak covers 2 ms initially. Merge adjacent bins only for very long files.
    let mut stride = PREVIEW_RATE / 500;
    let mut peaks: Vec<(f32, f32)> = Vec::new();
    let mut tracker = StereoTracker::new(PREVIEW_RATE);
    let mut frames = 0_u32;
    let mut block = Vec::with_capacity(32768);
    let read = loop {
        block.clear();
        match (&mut stream).take(32768).read_to_end(&mut block) {
            Ok(0) => break Ok(()),
            Err(err) => break Err(err),
            Ok(_) => {}
        }
        if block.len() % 4 != 0 {
            break Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof));
        }
        for frame in block.as_chunks::<4>().0 {
            if frames.is_multiple_of(stride) {
                if peaks.len() == PEAK_LIMIT {
                    for i in 0..PEAK_LIMIT / 2 {
                        let (a, b) = (peaks[i * 2], peaks[i * 2 + 1]);
                        peaks[i] = (a.0.min(b.0), a.1.max(b.1));
                    }
                    peaks.truncate(PEAK_LIMIT / 2);
                    stride *= 2;
                }
                peaks.push((0.0, 0.0));
            }
            let cell = peaks.last_mut().unwrap();
            let left = f32::from(i16::from_le_bytes([frame[0], frame[1]])) / 32768.0;
            let right = f32::from(i16::from_le_bytes([frame[2], frame[3]])) / 32768.0;
            cell.0 = cell.0.min(left).min(right);
            cell.1 = cell.1.max(left).max(right);
            tracker.push(left, right);
            frames += 1;
        }
    };
    drop(stream);
    let status = decoder.wait()?;
    read?;
    ensure!(
        status.success() && frames > 0,
        "MP3 오디오를 읽을 수 없습니다."
    );
    let duration = f64::from(frames) / f64::from(PREVIEW_RATE);
    Ok(Waveform {
        peaks,
        frames,
        stride,
        rate: PREVIEW_RATE,
        guides: tracker.finish(duration),
    })
}

#[cfg(test)]
pub fn export(source: &Path, target: &Path, first: u32, last: u32) -> Result<()> {
    export_segments(source, target, &[(first, last)])
}

pub fn export_segments(source: &Path, target: &Path, segments: &[(u32, u32)]) -> Result<()> {
    ensure!(
        !target.try_exists()?,
        "같은 이름의 파일이 있습니다. 다른 이름으로 저장하세요."
    );
    let parent = target.parent().context("내보낼 폴더를 찾을 수 없습니다.")?;
    let ranges = normalize_segments(segments);
    ensure!(!ranges.is_empty(), "남길 구간을 확인하세요.");
    if is_mp3(source) {
        let mut command = ffmpeg();
        let seconds = |frames: u32| (f64::from(frames) / f64::from(PREVIEW_RATE)).to_string();
        if ranges.len() == 1 {
            let (first, last) = ranges[0];
            command
                .arg("-ss")
                .arg(seconds(first))
                .arg("-i")
                .arg(source)
                .arg("-t")
                .arg(seconds(last - first));
            return transcode(command, target);
        }
        let mut filter = String::new();
        let mut labels = String::new();
        for (i, &(first, last)) in ranges.iter().enumerate() {
            filter.push_str(&format!(
                "[0:a]atrim=start={}:end={},asetpts=PTS-STARTPTS[a{i}];",
                seconds(first),
                seconds(last),
            ));
            labels.push_str(&format!("[a{i}]"));
        }
        filter.push_str(&format!("{labels}concat=n={}:v=0:a=1[out]", ranges.len()));
        command
            .arg("-i")
            .arg(source)
            .args(["-filter_complex", &filter, "-map", "[out]"]);
        return transcode(command, target);
    }
    let mut wav = tempfile::Builder::new()
        .suffix(".wav")
        .tempfile_in(parent)?;
    extract_wav_segments(source, wav.as_file_mut(), &ranges)?;

    let mut command = ffmpeg();
    command.arg("-i").arg(wav.path());
    transcode(command, target)
}

fn normalize_segments(segments: &[(u32, u32)]) -> Vec<(u32, u32)> {
    let mut valid: Vec<(u32, u32)> = segments
        .iter()
        .copied()
        .filter(|&(first, last)| first < last)
        .collect();
    valid.sort_by_key(|&(first, last)| (first, last));
    let mut merged: Vec<(u32, u32)> = Vec::with_capacity(valid.len());
    for (first, last) in valid {
        if let Some(prev) = merged.last_mut()
            && first <= prev.1
        {
            prev.1 = prev.1.max(last);
        } else {
            merged.push((first, last));
        }
    }
    merged
}

fn extract_wav_segments(
    source: &Path,
    output: &mut File,
    segments: &[(u32, u32)],
) -> Result<()> {
    let mut reader = WavReader::open(source).context("원본 WAV를 열 수 없습니다.")?;
    let spec = reader.spec();
    let duration = reader.duration();
    let mut writer = WavWriter::new(BufWriter::new(output), spec)?;
    for &(first, last) in segments {
        ensure!(first < last && last <= duration, "남길 구간을 확인하세요.");
        reader.seek(first)?;
        let count = (last - first) as usize * usize::from(spec.channels);
        match spec.sample_format {
            SampleFormat::Int => copy(reader.samples::<i32>(), &mut writer, count)?,
            SampleFormat::Float => copy(reader.samples::<f32>(), &mut writer, count)?,
        }
    }
    writer.finalize()?;
    Ok(())
}

fn transcode(mut command: std::process::Command, target: &Path) -> Result<()> {
    let parent = target.parent().context("내보낼 폴더를 찾을 수 없습니다.")?;
    let encoded = tempfile::Builder::new()
        .suffix(".mp3")
        .tempfile_in(parent)?
        .into_temp_path();
    command.args(["-vn", "-y", "-c:a", "libmp3lame", "-ar", "44100", "-b:a", "96k"]);
    let process = command
        .arg(&encoded)
        .output()
        .context("내보내기에는 PATH에 등록된 FFmpeg가 필요합니다.")?;
    ensure!(
        process.status.success(),
        "FFmpeg가 편집본을 만들지 못했습니다. {}",
        String::from_utf8_lossy(&process.stderr).trim()
    );
    File::options().write(true).open(&encoded)?.sync_all()?;
    encoded.persist_noclobber(target)?;
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BlockKind {
    Silence,
    Mono,
    Stereo,
    Neutral,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AudioMode {
    Mono,
    Stereo,
}

struct StereoTracker {
    window_frames: usize,
    window_sec: f64,
    mid_sq: f64,
    side_sq: f64,
    count: usize,
    blocks: Vec<BlockKind>,
}

impl StereoTracker {
    const WINDOW_SEC: f64 = 0.25;
    const MIN_RUN_BLOCKS: usize = 8; // 2.0 seconds minimum corner/music segment
    const NOISE_FLOOR: f64 = 0.004; // ~ -48 dBFS
    const STEREO_RATIO: f64 = 0.14;
    const MONO_RATIO: f64 = 0.08;

    fn new(sample_rate: u32) -> Self {
        let window_frames = ((f64::from(sample_rate) * Self::WINDOW_SEC).round() as usize).max(1);
        let window_sec = window_frames as f64 / f64::from(sample_rate);
        Self {
            window_frames,
            window_sec,
            mid_sq: 0.0,
            side_sq: 0.0,
            count: 0,
            blocks: Vec::new(),
        }
    }

    fn push(&mut self, left: f32, right: f32) {
        let l = f64::from(left);
        let r = f64::from(right);
        let mid = 0.5 * (l + r);
        let side = 0.5 * (l - r);
        self.mid_sq += mid * mid;
        self.side_sq += side * side;
        self.count += 1;
        if self.count == self.window_frames {
            self.flush_block();
        }
    }

    fn flush_block(&mut self) {
        if self.count == 0 {
            return;
        }
        let n = self.count as f64;
        let mid_rms = (self.mid_sq / n).sqrt();
        let side_rms = (self.side_sq / n).sqrt();
        let kind = if mid_rms.max(side_rms) < Self::NOISE_FLOOR {
            BlockKind::Silence
        } else {
            let ratio = side_rms / (mid_rms + 1e-6);
            if ratio >= Self::STEREO_RATIO {
                BlockKind::Stereo
            } else if ratio <= Self::MONO_RATIO {
                BlockKind::Mono
            } else {
                BlockKind::Neutral
            }
        };
        self.blocks.push(kind);
        self.mid_sq = 0.0;
        self.side_sq = 0.0;
        self.count = 0;
    }

    fn finish(mut self, duration: f64) -> Vec<f64> {
        if self.count >= self.window_frames / 2 {
            self.flush_block();
        }
        if duration < 6.0 || self.blocks.len() < Self::MIN_RUN_BLOCKS * 2 {
            return Vec::new();
        }
        let first_definite = self.blocks.iter().find_map(|&b| match b {
            BlockKind::Mono => Some(AudioMode::Mono),
            BlockKind::Stereo => Some(AudioMode::Stereo),
            _ => None,
        });
        let Some(mut mode) = first_definite else {
            return Vec::new();
        };
        let mut resolved = Vec::with_capacity(self.blocks.len());
        for &b in &self.blocks {
            match b {
                BlockKind::Mono => mode = AudioMode::Mono,
                BlockKind::Stereo => mode = AudioMode::Stereo,
                BlockKind::Silence | BlockKind::Neutral => {}
            }
            resolved.push(mode);
        }

        // Run-length encode (mode, start_block, len)
        let mut runs: Vec<(AudioMode, usize, usize)> = Vec::new();
        for (idx, &m) in resolved.iter().enumerate() {
            if let Some(last) = runs.last_mut()
                && last.0 == m
            {
                last.2 += 1;
            } else {
                runs.push((m, idx, 1));
            }
        }

        // Absorb transient segments shorter than MIN_RUN_BLOCKS into neighbors.
        while runs.len() > 1 {
            let Some((pos, &(_, _, len))) = runs
                .iter()
                .enumerate()
                .min_by_key(|(_, (_, _, len))| *len)
            else {
                break;
            };
            if len >= Self::MIN_RUN_BLOCKS {
                break;
            }
            if pos == 0 {
                runs[1].1 = runs[0].1;
                runs[1].2 += runs[0].2;
                runs.remove(0);
            } else {
                runs[pos - 1].2 += runs[pos].2;
                runs.remove(pos);
            }
            // Coalesce adjacent runs of identical mode.
            let mut merged: Vec<(AudioMode, usize, usize)> = Vec::with_capacity(runs.len());
            for run in runs {
                if let Some(last) = merged.last_mut()
                    && last.0 == run.0
                {
                    last.2 += run.2;
                } else {
                    merged.push(run);
                }
            }
            runs = merged;
        }

        runs.into_iter()
            .skip(1)
            .map(|(_, start_block, _)| start_block as f64 * self.window_sec)
            .filter(|&t| t > 0.0 && t < duration)
            .collect()
    }
}

fn copy<T: Sample>(
    mut samples: impl Iterator<Item = hound::Result<T>>,
    writer: &mut WavWriter<BufWriter<&mut File>>,
    count: usize,
) -> Result<()> {
    for _ in 0..count {
        let sample = samples
            .next()
            .context("선택 구간이 끝나기 전에 WAV 파일이 끊겼습니다.")??;
        writer.write_sample(sample)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn copies_only_the_selected_stereo_frames_and_preserves_the_source() {
        let folder = tempfile::tempdir().unwrap();
        let source = folder.path().join("source.wav");
        let target = folder.path().join("trim.wav");
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 48_000,
            bits_per_sample: 16,
            sample_format: SampleFormat::Int,
        };
        let mut input = WavWriter::create(&source, spec).unwrap();
        for sample in 0_i16..10 {
            input.write_sample(sample).unwrap();
        }
        input.finalize().unwrap();
        let original = std::fs::read(&source).unwrap();
        assert_eq!(waveform(&source).unwrap().frames, 5);
        let mut trimmed = File::create(&target).unwrap();
        extract_wav_segments(&source, &mut trimmed, &[(1, 4)]).unwrap();
        drop(trimmed);
        let mut output = WavReader::open(&target).unwrap();
        assert_eq!(output.duration(), 3);
        assert_eq!(
            output
                .samples::<i16>()
                .collect::<hound::Result<Vec<_>>>()
                .unwrap(),
            [2, 3, 4, 5, 6, 7]
        );
        assert_eq!(std::fs::read(&source).unwrap(), original);
        assert!(export(&source, &target, 0, 1).is_err());

        // Multi-clip concatenation: frames [0..1] + [3..5]
        let multi = folder.path().join("multi.wav");
        let mut out = File::create(&multi).unwrap();
        extract_wav_segments(&source, &mut out, &[(0, 1), (3, 5)]).unwrap();
        drop(out);
        let mut multi_reader = WavReader::open(&multi).unwrap();
        assert_eq!(
            multi_reader
                .samples::<i16>()
                .collect::<hound::Result<Vec<_>>>()
                .unwrap(),
            [0, 1, 6, 7, 8, 9]
        );
        assert_eq!(
            normalize_segments(&[(30, 40), (10, 20), (20, 30)]),
            vec![(10, 40)]
        );
    }

    #[test]
    #[ignore = "requires ffmpeg and ffprobe on PATH"]
    fn encodes_a_trimmed_mp3_at_the_upload_settings() {
        let folder = tempfile::tempdir().unwrap();
        let source = folder.path().join("원본.wav");
        let target = folder.path().join("episode01.mp3");
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 48_000,
            bits_per_sample: 16,
            sample_format: SampleFormat::Int,
        };
        let mut input = WavWriter::create(&source, spec).unwrap();
        for _ in 0..96_000 {
            input.write_sample(0_i16).unwrap();
        }
        input.finalize().unwrap();
        export(&source, &target, 12_000, 36_000).unwrap();
        let info = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-show_entries",
                "stream=codec_name,sample_rate,bit_rate",
                "-of",
                "json",
            ])
            .arg(&target)
            .output()
            .unwrap();
        assert!(info.status.success());
        let metadata: serde_json::Value = serde_json::from_slice(&info.stdout).unwrap();
        let stream = &metadata["streams"][0];
        assert_eq!(stream["codec_name"], "mp3");
        assert_eq!(stream["sample_rate"], "44100");
        assert_eq!(stream["bit_rate"], "96000");
    }

    #[test]
    fn detects_mono_talk_and_stereo_music_corner_boundaries_ignoring_short_blips() {
        let rate = 1_000_u32;
        let mut tracker = StereoTracker::new(rate);
        let push_mono = |tracker: &mut StereoTracker, secs: f64| {
            let n = (secs * f64::from(rate)) as usize;
            for i in 0..n {
                let s = 0.25 * (i as f32 * 0.1).sin();
                tracker.push(s, s);
            }
        };
        let push_stereo = |tracker: &mut StereoTracker, secs: f64| {
            let n = (secs * f64::from(rate)) as usize;
            for i in 0..n {
                let l = 0.25 * (i as f32 * 0.11).sin();
                let r = 0.25 * (i as f32 * 0.17).cos();
                tracker.push(l, r);
            }
        };
        // 6s mono talk (with a 0.5s stereo bump at 3s), then 4s stereo jingle, then 6s mono talk.
        push_mono(&mut tracker, 3.0);
        push_stereo(&mut tracker, 0.5);
        push_mono(&mut tracker, 2.5);
        push_stereo(&mut tracker, 4.0);
        push_mono(&mut tracker, 6.0);
        let guides = tracker.finish(16.0);
        assert_eq!(guides.len(), 2, "guides={guides:?}");
        assert!((guides[0] - 6.0).abs() <= 0.25, "first={}", guides[0]);
        assert!((guides[1] - 10.0).abs() <= 0.25, "second={}", guides[1]);
    }
}
