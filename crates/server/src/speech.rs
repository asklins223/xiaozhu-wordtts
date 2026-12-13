use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use hound::{SampleFormat, WavSpec, WavWriter};
use rusty_mp3::{Error as Mp3Error, Mp3Encoder, Mp3EncoderConfig};
use sha2::{Digest, Sha256};
use wordtts_protocol::{AudioClip, AudioFormat, Voice, VoiceAssetKind, VoiceCatalogStatus};

const WAVEFORM_BINS: usize = 60;

mod catalog;
pub(crate) mod composite;
mod xunfei;

pub(crate) use xunfei::login;

pub(crate) fn close_browser() {
    xunfei::close();
}

pub fn voices(root: &Path) -> Vec<Voice> {
    catalog::cached(root)
}

pub fn refresh_voices(root: &Path) -> Result<Vec<Voice>> {
    catalog::refresh(root)
}

pub fn voice_catalog_status(root: &Path) -> VoiceCatalogStatus {
    catalog::status(root)
}

pub fn voice_asset(
    root: &Path,
    voice: &Voice,
    kind: VoiceAssetKind,
) -> Result<(PathBuf, &'static str)> {
    catalog::download_asset(root, voice, kind)
}

pub fn read_mono_wav(path: &Path) -> Result<(Vec<f32>, u32)> {
    let mut reader = hound::WavReader::open(path)?;
    let spec = reader.spec();
    ensure!(spec.sample_rate > 0 && spec.channels > 0, "音频参数异常");
    let channels = usize::from(spec.channels);
    let mut mono = Vec::new();
    let mut frame = 0.0_f32;
    let mut count = 0_usize;
    for sample in reader.samples::<i16>() {
        frame += f32::from(sample?) / 32768.0;
        count += 1;
        if count == channels {
            mono.push(frame / channels as f32);
            frame = 0.0;
            count = 0;
        }
    }
    ensure!(!mono.is_empty(), "音频没有采样");
    Ok((mono, spec.sample_rate))
}

pub fn write_mono_wav(path: &Path, rate: u32, samples: &[f32]) -> Result<()> {
    let mut writer = WavWriter::create(
        path,
        WavSpec {
            channels: 1,
            sample_rate: rate,
            bits_per_sample: 16,
            sample_format: SampleFormat::Int,
        },
    )?;
    for sample in samples {
        writer.write_sample((sample.clamp(-1.0, 1.0) * 32767.0) as i16)?;
    }
    writer.finalize()?;
    Ok(())
}

pub fn verify_audio(path: &Path, segment_id: u32) -> Result<AudioClip> {
    verify_generated_audio(path, segment_id, false)
}

pub fn verify_generated_audio(
    path: &Path,
    segment_id: u32,
    intentional_silence: bool,
) -> Result<AudioClip> {
    let mut wave = hound::WavReader::open(path)?;
    let info = wave.spec();
    let frames = wave.duration();
    ensure!(
        info.channels == 1 && info.bits_per_sample == 16 && info.sample_rate > 0 && frames > 0,
        "朗读音频格式错误"
    );
    let mut peaks = vec![0_u16; WAVEFORM_BINS];
    for (index, sample) in wave.samples::<i16>().enumerate() {
        let bin = index * WAVEFORM_BINS / frames as usize;
        let peak = &mut peaks[bin.min(WAVEFORM_BINS - 1)];
        *peak = (*peak).max(sample?.unsigned_abs());
    }
    let loudest = f32::from(*peaks.iter().max().unwrap_or(&0));
    ensure!(
        loudest > 0.0 || intentional_silence,
        "语音引擎返回了空白音频"
    );
    let bytes = path.metadata()?.len();
    Ok(AudioClip {
        origin: wordtts_protocol::ClipOrigin::Synthesized,
        segment_id,
        duration_ms: u64::from(frames) * 1000 / u64::from(info.sample_rate),
        bytes,
        peaks: peaks
            .into_iter()
            .map(|peak| ((f32::from(peak) / loudest.max(1.)).sqrt() * 100.0) as u8)
            .collect(),
        format: AudioFormat::Wav,
        sha256: Some(sha256_file(path)?),
        voices: Vec::new(),
    })
}

pub fn decode_to_wav(input: &Path, output: &Path) -> Result<()> {
    use symphonia::core::codecs::{CODEC_TYPE_NULL, DecoderOptions};
    use symphonia::core::errors::Error as SymphoniaError;
    use symphonia::core::formats::FormatOptions;
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;
    use symphonia::core::probe::Hint;
    use symphonia::default::{get_codecs, get_probe};

    let source = File::open(input).context("无法读取已有音频")?;
    let source = MediaSourceStream::new(Box::new(source), Default::default());
    let probed = get_probe()
        .format(
            &Hint::new(),
            source,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .context("无法识别音频格式")?;
    let mut format = probed.format;
    let track = format
        .default_track()
        .or_else(|| {
            format
                .tracks()
                .iter()
                .find(|track| track.codec_params.codec != CODEC_TYPE_NULL)
        })
        .context("音频里没有可读取的音轨")?;
    let track_id = track.id;
    let mut decoder = get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .context("音频编码格式暂不支持")?;
    let mut writer: Option<WavWriter<BufWriter<File>>> = None;
    let mut output_rate = None;
    let mut total_frames = 0_u64;
    loop {
        let packet = match format.next_packet() {
            Ok(packet) => packet,
            Err(SymphoniaError::IoError(error))
                if error.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(error) => return Err(error.into()),
        };
        if packet.track_id() != track_id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(decoded) => decoded,
            Err(SymphoniaError::DecodeError(_)) => continue,
            Err(error) => return Err(error.into()),
        };
        let spec = decoded.spec();
        let sample_rate = spec.rate;
        let channels = spec.channels.count();
        ensure!(
            (8_000..=96_000).contains(&sample_rate) && channels > 0,
            "音频采样格式不受支持"
        );
        ensure!(
            *output_rate.get_or_insert(sample_rate) == sample_rate,
            "同一音轨的采样率发生变化"
        );
        if writer.is_none() {
            writer = Some(WavWriter::create(
                output,
                WavSpec {
                    channels: 1,
                    sample_rate,
                    bits_per_sample: 16,
                    sample_format: SampleFormat::Int,
                },
            )?);
        }
        total_frames += decoded.frames() as u64;
        ensure!(
            total_frames <= u64::from(sample_rate) * 3_600,
            "单个音频超过一小时"
        );
        write_decoded(&decoded, writer.as_mut().context("音频文件未打开")?)?;
    }
    writer.context("音频没有可读取的内容")?.finalize()?;
    ensure!(total_frames > 0, "音频内容为空");
    Ok(())
}

fn write_decoded(
    decoded: &symphonia::core::audio::AudioBufferRef<'_>,
    writer: &mut WavWriter<BufWriter<File>>,
) -> Result<()> {
    use symphonia::core::audio::{AudioBufferRef, Signal};

    macro_rules! write_buffer {
        ($buffer:expr, $convert:expr) => {{
            let frames = $buffer.frames();
            let channels = $buffer.spec().channels.count();
            for frame in 0..frames {
                let total = (0..channels)
                    .map(|channel| i32::from($convert($buffer.chan(channel)[frame])))
                    .sum::<i32>();
                writer.write_sample((total / channels as i32) as i16)?;
            }
        }};
    }

    match decoded {
        AudioBufferRef::U8(buffer) => {
            write_buffer!(buffer, |sample: u8| (i16::from(sample) - 128) * 256)
        }
        AudioBufferRef::U16(buffer) => write_buffer!(buffer, |sample: u16| {
            (i32::from(sample) - 32_768) as i16
        }),
        AudioBufferRef::U32(buffer) => write_buffer!(buffer, |sample: u32| {
            ((sample >> 16) as i32 - 32_768) as i16
        }),
        AudioBufferRef::S8(buffer) => write_buffer!(buffer, |sample: i8| i16::from(sample) * 256),
        AudioBufferRef::S16(buffer) => write_buffer!(buffer, |sample: i16| sample),
        AudioBufferRef::S32(buffer) => write_buffer!(buffer, |sample: i32| (sample >> 16) as i16),
        AudioBufferRef::F32(buffer) => write_buffer!(buffer, |sample: f32| {
            (sample.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16
        }),
        AudioBufferRef::F64(buffer) => write_buffer!(buffer, |sample: f64| {
            (sample.clamp(-1.0, 1.0) * f64::from(i16::MAX)) as i16
        }),
        _ => anyhow::bail!("音频采样类型暂不支持"),
    }
    Ok(())
}

pub fn encode_mp3(input: &Path, output: &Path) -> Result<()> {
    let mut wave = hound::WavReader::open(input)?;
    let spec = wave.spec();
    ensure!(
        spec.channels == 1 && spec.bits_per_sample == 16,
        "MP3 编码需要单声道 16 位音频"
    );
    let mut encoder = Mp3Encoder::new(Mp3EncoderConfig {
        bitrate_kbps: 128,
        vbr_quality: None,
    });
    let mut target = BufWriter::new(File::create(output)?);
    let mut samples = Vec::with_capacity(4096);
    loop {
        samples.clear();
        for sample in wave.samples::<i16>().take(4096) {
            samples.push(sample?);
        }
        if samples.is_empty() {
            break;
        }
        encoder
            .push_pcm_s16(&samples, 1, spec.sample_rate)
            .map_err(|error| anyhow::anyhow!("MP3 编码失败：{error:?}"))?;
        drain_mp3(&mut encoder, &mut target)?;
    }
    encoder.finish();
    loop {
        match encoder.next_packet() {
            Ok(packet) => target.write_all(&packet)?,
            Err(Mp3Error::Again) => continue,
            Err(Mp3Error::Eof) => break,
            Err(error) => return Err(anyhow::anyhow!("MP3 编码失败：{error:?}")),
        }
    }
    let tag = encoder.lame_tag_frame().context("MP3 缺少音频帧")?;
    target.seek(SeekFrom::Start(0))?;
    target.write_all(tag)?;
    target.flush()?;
    target.get_ref().sync_all()?;
    Ok(())
}

pub fn mp3_preview_offset(path: &Path) -> Result<u64> {
    let mut file = File::open(path)?;
    let length = file.metadata()?.len();
    if length < 4 {
        return Ok(0);
    }
    let mut bytes = [0; 4];
    file.read_exact(&mut bytes)?;
    let Ok(header) = rusty_mp3::header::FrameHeader::parse(bytes) else {
        return Ok(0);
    };
    let frame_size = header.frame_size();
    let tag_offset = 4 + 2 * usize::from(header.crc_protected) + header.side_info_len();
    if tag_offset + 12 > frame_size || frame_size as u64 + 4 > length {
        return Ok(0);
    }
    file.seek(SeekFrom::Start(tag_offset as u64))?;
    let mut tag = [0; 12];
    file.read_exact(&mut tag)?;
    let flags = u32::from_be_bytes([tag[4], tag[5], tag[6], tag[7]]);
    // Older releases left the encoder's first Info frame with a zero frame count.
    // Skipping that metadata packet keeps the original audio frames intact.
    if matches!(&tag[..4], b"Info" | b"Xing") && flags & 1 != 0 && tag[8..] == [0; 4] {
        file.seek(SeekFrom::Start(frame_size as u64))?;
        file.read_exact(&mut bytes)?;
        if rusty_mp3::header::FrameHeader::parse(bytes).is_ok() {
            return Ok(frame_size as u64);
        }
    }
    Ok(0)
}

fn drain_mp3(encoder: &mut Mp3Encoder, target: &mut impl Write) -> Result<()> {
    loop {
        match encoder.next_packet() {
            Ok(packet) => target.write_all(&packet)?,
            Err(Mp3Error::Again) => return Ok(()),
            Err(Mp3Error::Eof) => return Ok(()),
            Err(error) => return Err(anyhow::anyhow!("MP3 编码失败：{error:?}")),
        }
    }
}

pub fn sha256_file(path: &Path) -> Result<String> {
    use std::io::Read;
    let mut file = File::open(path)?;
    let mut digest = Sha256::new();
    let mut buffer = vec![0_u8; 256 * 1024];
    loop {
        let bytes = file.read(&mut buffer)?;
        if bytes == 0 {
            break;
        }
        digest.update(&buffer[..bytes]);
    }
    Ok(digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mp3_is_seekable_and_can_preview_a_legacy_tag() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let joined = directory.path().join("dialogue.wav");
        let mp3 = directory.path().join("dialogue.mp3");
        let rate = 22_050;
        let mut writer = WavWriter::create(
            &joined,
            WavSpec {
                channels: 1,
                sample_rate: rate,
                bits_per_sample: 16,
                sample_format: SampleFormat::Int,
            },
        )?;
        for frame in 0..rate * 2 / 5 {
            let tone = (std::f64::consts::TAU * 440. * f64::from(frame) / f64::from(rate)).sin();
            writer.write_sample((tone * 4096.) as i16)?;
        }
        writer.finalize()?;
        assert_eq!(verify_audio(&joined, 1)?.duration_ms, 400);
        encode_mp3(&joined, &mp3)?;
        assert_eq!(mp3_preview_offset(&mp3)?, 0);

        let mut bytes = std::fs::read(&mp3)?;
        let header = rusty_mp3::header::FrameHeader::parse(bytes[..4].try_into()?).unwrap();
        let offset = 4 + 2 * usize::from(header.crc_protected) + header.side_info_len();
        assert!(matches!(&bytes[offset..offset + 4], b"Info" | b"Xing"));
        assert_ne!(&bytes[offset + 8..offset + 12], &[0; 4]);
        bytes[offset + 8..offset + 12].fill(0);
        let legacy = directory.path().join("legacy.mp3");
        std::fs::write(&legacy, &bytes)?;
        assert_eq!(mp3_preview_offset(&legacy)?, header.frame_size() as u64);
        assert_eq!(std::fs::read(legacy)?, bytes);
        Ok(())
    }
}
