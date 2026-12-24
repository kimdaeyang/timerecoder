use std::{
    fs::File,
    io::{BufWriter, Read},
    path::Path,
    process::Stdio,
};

use anyhow::{Context, Result, ensure};
use hound::{Sample, SampleFormat, WavReader, WavWriter};

use crate::audio::ffmpeg;

const BINS: usize = 720;
// Measure MP3 selections in samples at the waveform's display rate.
const PREVIEW_RATE: u32 = 8_000;

pub struct Waveform {
    pub peaks: Vec<(f32, f32)>,
    pub frames: u32,
    pub rate: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Wav,
    Mp3,
}

impl Format {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Wav => "wav",
            Self::Mp3 => "mp3",
        }
    }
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
    let bins = BINS.min(frames as usize);
    let channels = usize::from(spec.channels);
    let mut peaks = vec![(0_f32, 0_f32); bins];
    let mut add = |index: usize, amplitude: f32| {
        let bin = index / channels * bins / frames as usize;
        let cell = &mut peaks[bin];
        cell.0 = cell.0.min(amplitude);
        cell.1 = cell.1.max(amplitude);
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
    Ok(Waveform {
        peaks,
        frames,
        rate: spec.sample_rate,
    })
}

fn is_mp3(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("mp3"))
}

fn mp3_waveform(path: &Path) -> Result<Waveform> {
    // Reduce to 100 ms peaks as we decode, so even a full day fits in memory.
    let mut decoder = ffmpeg()
        .arg("-i")
        .arg(path)
        .args([
            "-vn",
            "-ac",
            "1",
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
    let mut block = Vec::with_capacity(PREVIEW_RATE as usize / 5);
    let mut groups = Vec::new();
    let mut frames = 0_u32;
    let read = loop {
        block.clear();
        match (&mut stream)
            .take(u64::from(PREVIEW_RATE) / 5)
            .read_to_end(&mut block)
        {
            Ok(0) => break Ok(()),
            Err(err) => break Err(err),
            Ok(_) => {}
        }
        let mut peak = (0.0_f32, 0.0_f32);
        for pair in block.as_chunks::<2>().0 {
            let value = f32::from(i16::from_le_bytes(*pair)) / 32768.0;
            peak.0 = peak.0.min(value);
            peak.1 = peak.1.max(value);
        }
        frames += (block.len() / 2) as u32;
        groups.push(peak);
    };
    drop(stream);
    let status = decoder.wait()?;
    read?;
    ensure!(
        status.success() && frames > 0,
        "MP3 오디오를 읽을 수 없습니다."
    );
    let bins = BINS.min(groups.len());
    let mut peaks = vec![(0.0_f32, 0.0_f32); bins];
    for (index, &(low, high)) in groups.iter().enumerate() {
        let bin = &mut peaks[index * bins / groups.len()];
        bin.0 = bin.0.min(low);
        bin.1 = bin.1.max(high);
    }
    Ok(Waveform {
        peaks,
        frames,
        rate: PREVIEW_RATE,
    })
}

pub fn export(source: &Path, target: &Path, first: u32, last: u32, format: Format) -> Result<()> {
    ensure!(
        !target.try_exists()?,
        "같은 이름의 파일이 있습니다. 다른 이름으로 저장하세요."
    );
    let parent = target.parent().context("내보낼 폴더를 찾을 수 없습니다.")?;
    ensure!(first < last, "남길 구간을 확인하세요.");
    if is_mp3(source) {
        let mut command = ffmpeg();
        let seconds = |frames: u32| (f64::from(frames) / f64::from(PREVIEW_RATE)).to_string();
        command
            .arg("-ss")
            .arg(seconds(first))
            .arg("-i")
            .arg(source)
            .arg("-t")
            .arg(seconds(last - first));
        return transcode(command, target, format);
    }
    let mut wav = tempfile::Builder::new()
        .suffix(".wav")
        .tempfile_in(parent)?;
    let mut reader = WavReader::open(source).context("원본 WAV를 열 수 없습니다.")?;
    let spec = reader.spec();
    ensure!(last <= reader.duration(), "남길 구간을 확인하세요.");
    reader.seek(first)?;
    let mut writer = WavWriter::new(BufWriter::new(wav.as_file_mut()), spec)?;
    let count = (last - first) as usize * usize::from(spec.channels);
    match spec.sample_format {
        SampleFormat::Int => copy(reader.samples::<i32>(), &mut writer, count)?,
        SampleFormat::Float => copy(reader.samples::<f32>(), &mut writer, count)?,
    }
    writer.finalize()?;
    if format == Format::Wav {
        wav.as_file().sync_all()?;
        wav.persist_noclobber(target)?;
        return Ok(());
    }

    let mut command = ffmpeg();
    command.arg("-i").arg(wav.path());
    transcode(command, target, format)
}

fn transcode(mut command: std::process::Command, target: &Path, format: Format) -> Result<()> {
    let parent = target.parent().context("내보낼 폴더를 찾을 수 없습니다.")?;
    let encoded = tempfile::Builder::new()
        .suffix(&format!(".{}", format.extension()))
        .tempfile_in(parent)?
        .into_temp_path();
    command.args(["-vn", "-y"]);
    match format {
        Format::Mp3 => command.args(["-c:a", "libmp3lame", "-ar", "44100", "-b:a", "96k"]),
        Format::Wav => command.args(["-c:a", "pcm_s16le"]),
    };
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
        export(&source, &target, 1, 4, Format::Wav).unwrap();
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
        assert!(export(&source, &target, 0, 1, Format::Wav).is_err());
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
        export(&source, &target, 12_000, 36_000, Format::Mp3).unwrap();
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
}
