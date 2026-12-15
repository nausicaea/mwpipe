//! Audio for the reference clips: decode MP3 and WAV, make mono, change the sample rate, and write WAV.

use std::io::Cursor;

use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::errors::Error as DecodeError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;

use crate::bail;
use crate::util::Result;

/// The sample rate of the reference clips. Qwen3-TTS and LocalAI use 24 kHz.
pub const RATE: u32 = 24_000;
/// The longest audio that `decode` decodes, in seconds.
const MAX_SECONDS: usize = 120;

/// Mono audio, with samples from -1.0 to 1.0.
#[derive(Debug, Clone, PartialEq)]
pub struct Pcm {
    pub rate: u32,
    pub samples: Vec<f32>,
}

impl Pcm {
    pub fn seconds(&self) -> f32 {
        self.samples.len() as f32 / self.rate as f32
    }
}

/// Decode an MP3 file to mono audio (the mean of the channels).
pub fn decode_mp3(data: &[u8]) -> Result<Pcm> {
    decode(data, "mp3")
}

/// Decode a WAV file (integer or floating-point PCM) to mono audio (the mean of the channels).
pub fn decode_wav(data: &[u8]) -> Result<Pcm> {
    decode(data, "wav")
}

/// Decode an audio file of the type `ext` ("mp3" or "wav") to mono audio.
fn decode(data: &[u8], ext: &str) -> Result<Pcm> {
    let kind = ext.to_uppercase();
    let source = MediaSourceStream::new(Box::new(Cursor::new(data.to_vec())), Default::default());
    let mut hint = Hint::new();
    hint.with_extension(ext);
    let fail = |err: DecodeError| crate::util::Error::new(format!("cannot decode the {kind} file: {err}"));
    let mut format = symphonia::default::get_probe()
        .probe(&hint, source, FormatOptions::default(), MetadataOptions::default())
        .map_err(fail)?;
    let Some(track) = format.default_track(TrackType::Audio) else { bail!("the {kind} file has no audio") };
    let track_id = track.id;
    let Some(params) = track.codec_params.as_ref().and_then(|p| p.audio()) else {
        bail!("the {kind} file has no audio")
    };
    let mut decoder =
        symphonia::default::get_codecs().make_audio_decoder(params, &AudioDecoderOptions::default()).map_err(fail)?;
    let (mut rate, mut samples) = (0u32, Vec::new());
    let mut frame: Vec<f32> = Vec::new();
    while let Some(packet) = format.next_packet().map_err(fail)? {
        if packet.track_id != track_id {
            continue;
        }
        let buffer = match decoder.decode(&packet) {
            Ok(buffer) => buffer,
            Err(DecodeError::DecodeError(_)) => continue, // a damaged frame: skip it
            Err(err) => return Err(fail(err)),
        };
        let channels = buffer.spec().channels().count().max(1);
        rate = buffer.spec().rate();
        buffer.copy_to_vec_interleaved(&mut frame);
        samples.extend(frame.chunks(channels).map(|c| c.iter().sum::<f32>() / channels as f32));
        if rate > 0 && samples.len() > MAX_SECONDS * rate as usize {
            bail!("the {kind} file is longer than {MAX_SECONDS} seconds");
        }
    }
    if rate == 0 || samples.is_empty() {
        bail!("the {kind} file has no audio");
    }
    Ok(Pcm { rate, samples })
}

/// Change the sample rate (linear interpolation; good enough for speech references).
pub fn resample(pcm: &Pcm, rate: u32) -> Pcm {
    if pcm.rate == rate || pcm.samples.is_empty() {
        return Pcm { rate, samples: pcm.samples.clone() };
    }
    let step = pcm.rate as f64 / rate as f64;
    let count = (pcm.samples.len() as f64 / step).floor() as usize;
    let last = pcm.samples.len() - 1;
    let samples = (0..count)
        .map(|i| {
            let at = i as f64 * step;
            let (index, part) = (at.floor() as usize, (at - at.floor()) as f32);
            let (a, b) = (pcm.samples[index.min(last)], pcm.samples[(index + 1).min(last)]);
            a + (b - a) * part
        })
        .collect();
    Pcm { rate, samples }
}

/// A 16-bit PCM mono WAV file.
pub fn wav(pcm: &Pcm) -> Vec<u8> {
    let data_len = (pcm.samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend(b"RIFF");
    out.extend((36 + data_len).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes()); // size of the fmt chunk
    out.extend(1u16.to_le_bytes()); // PCM
    out.extend(1u16.to_le_bytes()); // mono
    out.extend(pcm.rate.to_le_bytes());
    out.extend((pcm.rate * 2).to_le_bytes()); // bytes per second
    out.extend(2u16.to_le_bytes()); // bytes per frame
    out.extend(16u16.to_le_bytes()); // bits per sample
    out.extend(b"data");
    out.extend(data_len.to_le_bytes());
    for sample in &pcm.samples {
        out.extend(((sample.clamp(-1.0, 1.0) * i16::MAX as f32).round() as i16).to_le_bytes());
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use rstest::rstest;

    /// One second of a 440 Hz tone, 22050 Hz mono MP3 (made with ffmpeg).
    pub const TONE: &[u8] = include_bytes!("testdata/tone.mp3");

    #[test]
    fn decodes_the_tone() {
        let pcm = decode_mp3(TONE).unwrap();
        assert_eq!(pcm.rate, 22_050);
        assert!((0.9..1.2).contains(&pcm.seconds()), "{}", pcm.seconds());
        let peak = pcm.samples.iter().fold(0f32, |m, s| m.max(s.abs()));
        assert!((0.1..0.15).contains(&peak), "{peak}"); // the ffmpeg tone has an amplitude of 1/8
    }

    #[rstest]
    #[case::empty(b"")]
    #[case::text(b"not audio at all, only some text")]
    fn other_data_is_an_error(#[case] data: &[u8]) {
        assert!(decode_mp3(data).is_err());
        assert!(decode_wav(data).is_err());
    }

    /// A WAV file of `wav` gives the same samples again (16-bit precision), also at another rate.
    #[rstest]
    #[case::rate_24k(RATE)]
    #[case::rate_44k(44_100)]
    fn decodes_a_wav_file(#[case] rate: u32) {
        let pcm = Pcm { rate, samples: (0..rate / 2).map(|i| (i as f32 / 50.0).sin() * 0.5).collect() };
        let out = decode_wav(&wav(&pcm)).unwrap();
        assert_eq!((out.rate, out.samples.len()), (rate, pcm.samples.len()));
        assert!(out.samples.iter().zip(&pcm.samples).all(|(a, b)| (a - b).abs() < 1e-3));
    }

    #[rstest]
    #[case::down(48_000, 24_000, 480, 240)]
    #[case::up(22_050, 24_000, 2205, 2400)]
    #[case::same(24_000, 24_000, 100, 100)]
    fn resample_keeps_the_length(#[case] from: u32, #[case] to: u32, #[case] len: usize, #[case] expected: usize) {
        let pcm = Pcm { rate: from, samples: vec![0.5; len] };
        let out = resample(&pcm, to);
        assert_eq!((out.rate, out.samples.len()), (to, expected));
        assert!(out.samples.iter().all(|s| (s - 0.5).abs() < 1e-6));
    }

    #[test]
    fn wav_header_and_samples() {
        let out = wav(&Pcm { rate: RATE, samples: vec![0.0, 1.0, -1.0, 2.0] });
        assert_eq!(&out[..4], b"RIFF");
        assert_eq!(&out[8..16], b"WAVEfmt ");
        assert_eq!(u32::from_le_bytes(out[24..28].try_into().unwrap()), RATE);
        assert_eq!(u32::from_le_bytes(out[40..44].try_into().unwrap()), 8);
        let samples: Vec<i16> = out[44..].chunks(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
        assert_eq!(samples, [0, i16::MAX, -i16::MAX, i16::MAX]);
    }
}
