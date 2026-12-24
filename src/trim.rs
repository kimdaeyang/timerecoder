use std::{
    fs::File, io::BufWriter, os::windows::process::CommandExt, path::Path, process::Command,
};

use anyhow::{Context, Result, ensure};
use hound::{Sample, SampleFormat, WavReader, WavWriter};

const BINS: usize = 720;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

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

pub fn export(source: &Path, target: &Path, first: u32, last: u32, format: Format) -> Result<()> {
    ensure!(
        !target.try_exists()?,
        "같은 이름의 파일이 있습니다. 다른 이름으로 저장하세요."
    );
    let parent = target.parent().context("내보낼 폴더를 찾을 수 없습니다.")?;
    let mut wav = tempfile::Builder::new()
        .suffix(".wav")
        .tempfile_in(parent)?;
    let mut reader = WavReader::open(source).context("원본 WAV를 열 수 없습니다.")?;
    let spec = reader.spec();
    ensure!(
        first < last && last <= reader.duration(),
        "잘라낼 구간을 확인하세요."
    );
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

    let encoded = tempfile::Builder::new()
        .suffix(".mp3")
        .tempfile_in(parent)?
        .into_temp_path();
    let process = Command::new("ffmpeg")
        .creation_flags(CREATE_NO_WINDOW)
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y", "-i"])
        .arg(wav.path())
        .args([
            "-vn",
            "-c:a",
            "libmp3lame",
            "-ar",
            "44100",
            "-b:a",
            "96k",
            "-f",
            "mp3",
        ])
        .arg(&encoded)
        .output()
        .context("MP3 내보내기에는 PATH에 등록된 FFmpeg가 필요합니다.")?;
    ensure!(
        process.status.success(),
        "FFmpeg가 MP3를 만들지 못했습니다. {}",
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
