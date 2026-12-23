//! Audio: decode MP3 and WAV, make mono, change the sample rate, and write WAV (the reference clips). Remove
//! the breaths, set the peak and encode MP3 with LAME (the generated lines, ADR-0019 and ADR-0025).

use std::io::Cursor;

use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::errors::Error as DecodeError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;

use mp3lame_encoder::{Bitrate, Builder, FlushGap, Mode, MonoPcm, Quality, VbrMode, max_required_buffer_size};

use crate::bail;
use crate::util::Result;

/// The sample rate of the reference clips. Qwen3-TTS and LocalAI use 24 kHz.
pub const RATE: u32 = 24_000;
/// The longest reference audio that `decode_mp3` and `decode_wav` decode, in seconds.
const MAX_SECONDS: usize = 120;
/// The longest generated line that `encode_line` decodes, in seconds.
const MAX_LINE_SECONDS: usize = 600;
/// The peak of a generated line: −1 dBFS, as the files of Voices of Vvardenfell (ADR-0019).
pub const PEAK_DBFS: f32 = -1.0;
/// Below this peak (−60 dBFS), a line is silence: `normalize` does not change it.
const SILENCE: f32 = 0.001;
/// A peak this near to `PEAK_DBFS` (in dB) needs no new gain: see `needs_gain`.
const TOLERANCE_DB: f32 = 0.5;
/// `remove_breaths` measures the level in windows of 10 ms.
const WINDOWS_PER_SECOND: usize = 100;
/// Below this level (−60 dBFS), a window is silence.
const QUIET: f32 = 0.001;
/// The sounds of a breath have at most this many windows (0.3 s).
const MAX_BREATH: usize = 30;
/// The sounds of a breath are this much quieter than the loudest window of the line, in dB.
const BREATH_BELOW_DB: f32 = 20.0;
/// Before a breath, there are at least this many windows of silence (0.1 s). Shorter silence does not divide a sound.
const PAUSE_BEFORE: usize = 10;
/// audio.cpp puts exact silence (samples of 0) between two parts of a text. Before a breath inside a line, there are at
/// least this many windows of it (0.04 s; the MP3 encoding makes the 0.1 s of audio.cpp shorter). The quiet end of a
/// word, for example the "s" of "drakes", has only quiet noise before it.
const EXACT_SILENCE: usize = 4;
/// The largest sample of exact silence: it is 0 with 16 bits.
const ZERO: f32 = 0.5 / 32_768.0;
/// After a breath, there are at least this many windows of silence (0.15 s).
const PAUSE_AFTER: usize = 15;
/// The silence that stays before the speech, in windows (0.1 s).
const KEPT_PAUSE: usize = 10;
/// LAME multiplies all samples by this factor at 64 kbps (`abr_switch_map` in its `presets.c`), and the crate has no
/// function to change it. `encode_mp3` divides the samples by it, thus the encoding keeps the level.
const LAME_SCALE: f32 = 0.95;
/// The maximum number of encodings of one line: see `encode_at_peak`.
const MAX_ENCODINGS: usize = 10;
/// The sample rates of MP3 (MPEG-1, MPEG-2 and MPEG-2.5), from high to low.
const MP3_RATES: [u32; 9] = [48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000];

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
    decode(data, "mp3", MAX_SECONDS)
}

/// Decode a WAV file (integer or floating-point PCM) to mono audio (the mean of the channels).
pub fn decode_wav(data: &[u8]) -> Result<Pcm> {
    decode(data, "wav", MAX_SECONDS)
}

/// Return true if the data starts as a WAV file: a RIFF header of the type WAVE.
pub fn is_wav(data: &[u8]) -> bool {
    data.len() >= 12 && data.starts_with(b"RIFF") && &data[8..12] == b"WAVE"
}

/// Decode an audio file of the type `ext` ("mp3" or "wav") to mono audio, with a maximum of `max_seconds`.
fn decode(data: &[u8], ext: &str, max_seconds: usize) -> Result<Pcm> {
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
        if rate > 0 && samples.len() > max_seconds * rate as usize {
            bail!("the {kind} file is longer than {max_seconds} seconds");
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

/// The largest absolute sample.
pub fn peak(samples: &[f32]) -> f32 {
    samples.iter().fold(0f32, |m, s| m.max(s.abs()))
}

/// Return true if audio with this peak needs a new gain: it is not silence, and the peak is more than
/// `TOLERANCE_DB` from `PEAK_DBFS`. The MP3 encoding changes the peak a little, thus a file of `encode_at_peak` has
/// a peak near `PEAK_DBFS`, not at it.
pub fn needs_gain(peak: f32) -> bool {
    peak >= SILENCE && peak_error(peak).abs() > TOLERANCE_DB
}

/// The distance of this peak from `PEAK_DBFS`, in dB.
fn peak_error(peak: f32) -> f32 {
    20.0 * peak.log10() - PEAK_DBFS
}

/// Apply one gain to all samples, so that the peak is `PEAK_DBFS`. A line of silence stays as it is.
pub fn normalize(pcm: &mut Pcm) {
    let peak = peak(&pcm.samples);
    if peak < SILENCE {
        return;
    }
    amplify(pcm, -peak_error(peak));
}

/// Apply one gain in dB to all samples.
fn amplify(pcm: &mut Pcm, gain_db: f32) {
    let gain = 10f32.powf(gain_db / 20.0);
    pcm.samples.iter_mut().for_each(|s| *s *= gain);
}

/// Remove the breaths before the speech from a generated line (ADR-0025). Return their number.
///
/// OmniVoice on audio.cpp makes a short, quiet muttering at the start of each part of a text. A sound is a breath if it is
/// short (`MAX_BREATH`), quiet (`BREATH_BELOW_DB`) and between two pauses (`PAUSE_BEFORE`, `PAUSE_AFTER`). At the start
/// of the line, the breath goes away with its silence. Inside the line, it is a breath only at the start of a part
/// (`EXACT_SILENCE`), and it becomes silence. The last sound always stays.
pub fn remove_breaths(pcm: &mut Pcm) -> usize {
    let window = (pcm.rate as usize / WINDOWS_PER_SECOND).max(1);
    let level = |w: &[f32]| (w.iter().map(|s| s * s).sum::<f32>() / w.len() as f32).sqrt();
    let levels: Vec<f32> = pcm.samples.chunks(window).map(level).collect();
    let limit = levels.iter().copied().fold(0f32, f32::max) * 10f32.powf(-BREATH_BELOW_DB / 20.0);
    // the sounds: (first window, window after the last one)
    let mut sounds: Vec<(usize, usize)> = Vec::new();
    for i in (0..levels.len()).filter(|&i| levels[i] >= QUIET) {
        match sounds.last_mut() {
            Some((_, end)) if i - *end < PAUSE_BEFORE => *end = i + 1,
            _ => sounds.push((i, i + 1)),
        }
    }
    // true if a part of the text starts at the window `from`, after the sound that stops at the window `end`
    let new_part = |pcm: &Pcm, end: usize, from: usize| {
        let zero: Vec<bool> = pcm.samples[end * window..from * window].chunks(window).map(|w| peak(w) < ZERO).collect();
        zero.windows(EXACT_SILENCE).any(|run| run.iter().all(|&z| z))
    };
    let (mut count, mut start) = (0, 0);
    for (n, pair) in sounds.windows(2).enumerate() {
        let ((from, to), next) = (pair[0], pair[1].0);
        let quiet = levels[from..to].iter().all(|&l| l <= limit);
        if to - from > MAX_BREATH || next - to < PAUSE_AFTER || !quiet {
            continue;
        }
        if count == n {
            // no speech before this breath
            start = (next - KEPT_PAUSE) * window;
        } else if new_part(pcm, sounds[n - 1].1, from) {
            pcm.samples[from * window..to * window].fill(0.0);
        } else {
            continue;
        }
        count += 1;
    }
    pcm.samples.drain(..start);
    count
}

/// The sample rate of the MP3 file for audio at `rate`: the same rate if MP3 has it, else the next lower MP3 rate.
fn mp3_rate(rate: u32) -> u32 {
    MP3_RATES.into_iter().find(|&r| r <= rate).unwrap_or(8_000)
}

/// The number of breaths that `remove_breaths` finds. The audio stays as it is.
pub fn count_breaths(pcm: &Pcm) -> usize {
    remove_breaths(&mut pcm.clone())
}

/// Encode mono audio as an MP3 file with LAME: mono, 64 kbps CBR (the bit rate of the files of VoV), the sample rate of the audio (see
/// `mp3_rate`). The file has no ID3 tag and no VBR tag.
pub fn encode_mp3(pcm: &Pcm) -> Result<Vec<u8>> {
    let rate = mp3_rate(pcm.rate);
    let pcm = resample(pcm, rate);
    let fail = |err: &dyn std::fmt::Display| crate::util::Error::new(format!("cannot encode the MP3 file: {err}"));
    let mut builder = Builder::new().ok_or_else(|| fail(&"LAME has no memory"))?;
    builder.set_num_channels(1).map_err(|e| fail(&e))?;
    builder.set_sample_rate(rate).map_err(|e| fail(&e))?;
    builder.set_output_sample_rate(std::num::NonZeroU32::new(rate)).map_err(|e| fail(&e))?;
    builder.set_mode(Mode::Mono).map_err(|e| fail(&e))?;
    builder.set_vbr_mode(VbrMode::Off).map_err(|e| fail(&e))?;
    builder.set_brate(Bitrate::Kbps64).map_err(|e| fail(&e))?;
    builder.set_quality(Quality::NearBest).map_err(|e| fail(&e))?;
    builder.set_to_write_vbr_tag(false).map_err(|e| fail(&e))?;
    let mut encoder = builder.build().map_err(|e| fail(&e))?;
    let samples: Vec<f32> = pcm.samples.iter().map(|s| s.clamp(-1.0, 1.0) / LAME_SCALE).collect();
    let mut out = Vec::with_capacity(max_required_buffer_size(samples.len()));
    encoder.encode_to_vec(MonoPcm(samples.as_slice()), &mut out).map_err(|e| fail(&e))?;
    out.reserve(7200); // the size that LAME needs for the last frames
    encoder.flush_to_vec::<FlushGap>(&mut out).map_err(|e| fail(&e))?;
    Ok(out)
}

/// Decode a generated line: a WAV or an MP3 file, with a maximum of `MAX_LINE_SECONDS`.
pub fn decode_line(data: &[u8]) -> Result<Pcm> {
    decode(data, if is_wav(data) { "wav" } else { "mp3" }, MAX_LINE_SECONDS)
}

/// Set the peak to `PEAK_DBFS` and encode one MP3 file with `encode_mp3`. The encoding is lossy: it moves the peak by
/// some tenths of a dB, and the direction is different for each line. Thus this function measures the peak of the
/// MP3 file. If the file needs a gain again (`needs_gain`), it corrects the gain and encodes the source again.
pub fn encode_at_peak(mut pcm: Pcm) -> Result<Vec<u8>> {
    normalize(&mut pcm);
    let mut best: Option<(f32, Vec<u8>)> = None;
    for encoding in 0..MAX_ENCODINGS {
        let data = encode_mp3(&pcm)?;
        let peak = peak(&decode_line(&data)?.samples);
        if !needs_gain(peak) {
            return Ok(data);
        }
        let error = peak_error(peak);
        if best.as_ref().is_none_or(|(least, _)| error.abs() < *least) {
            best = Some((error.abs(), data));
        }
        // the full correction can go too far again and again: use one half after the first time
        amplify(&mut pcm, if encoding == 0 { -error } else { -error / 2.0 });
    }
    let (error, data) = best.expect("one encoding or more");
    log::warn!("voices: after {MAX_ENCODINGS} encodings, the peak of a line is {error:.1} dB from {PEAK_DBFS} dBFS");
    Ok(data)
}

/// The MP3 file of a generated line (ADR-0019): decode the WAV or MP3 file of the server, and encode it with
/// `encode_at_peak`. With `without_breaths`, remove the breaths first. Also return the number of breaths that the audio of
/// the server has.
pub fn encode_line(data: &[u8], without_breaths: bool) -> Result<(Vec<u8>, usize)> {
    let mut pcm = decode_line(data)?;
    let breaths = if without_breaths { remove_breaths(&mut pcm) } else { count_breaths(&pcm) };
    Ok((encode_at_peak(pcm)?, breaths))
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
    use crate::testutil::tone;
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
        let pcm = tone(rate, 0.5, 0.5);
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

    #[rstest]
    #[case::wav(b"RIFF\x24\0\0\0WAVEfmt ", true)]
    #[case::other_riff(b"RIFF\x24\0\0\0AVI LIST", false)]
    #[case::mp3(b"ID3\x04\0\0\0\0\0\0\0\0", false)]
    #[case::short(b"RIFF", false)]
    fn wav_detection(#[case] data: &[u8], #[case] expected: bool) {
        assert_eq!(is_wav(data), expected);
    }

    /// One gain for all samples: a quiet and a loud line get the peak −1 dBFS (0.891), silence stays.
    #[rstest]
    #[case::quiet(0.01, 0.891)]
    #[case::loud(0.99, 0.891)]
    #[case::too_loud(2.0, 0.891)]
    #[case::silence(0.0005, 0.0005)]
    fn normalize_sets_the_peak(#[case] amplitude: f32, #[case] expected: f32) {
        let mut pcm = Pcm { rate: RATE, samples: vec![amplitude, -amplitude / 2.0, 0.0, amplitude / 4.0] };
        normalize(&mut pcm);
        assert!((peak(&pcm.samples) - expected).abs() < 1e-3, "{:?}", pcm.samples);
        assert!((pcm.samples[1] + pcm.samples[0] / 2.0).abs() < 1e-6 && pcm.samples[2] == 0.0);
    }

    /// Audio of parts: (seconds, amplitude) of a tone; the amplitude 0 is silence.
    pub fn parts(rate: u32, list: &[(f32, f32)]) -> Pcm {
        Pcm { rate, samples: list.iter().flat_map(|&(seconds, a)| tone(rate, seconds, a).samples).collect() }
    }

    /// `count`: the number of breaths. `seconds`: the time that goes away at the start.
    #[rstest]
    #[case::at_the_start(&[(0.15, 0.0), (0.2, 0.02), (0.4, 0.0), (1.0, 0.4)], 1, 0.65)]
    #[case::two_at_the_start(&[(0.2, 0.02), (0.3, 0.0), (0.2, 0.01), (0.3, 0.0), (1.0, 0.4)], 2, 0.9)]
    #[case::inside(&[(1.0, 0.4), (0.2, 0.0), (0.1, 0.02), (0.3, 0.0), (1.0, 0.4)], 1, 0.0)]
    #[case::the_quiet_end_of_a_word(&[(1.0, 0.4), (0.2, 0.0002), (0.1, 0.02), (0.3, 0.0), (1.0, 0.4)], 0, 0.0)]
    #[case::start_and_inside(&[(0.2, 0.02), (0.3, 0.0), (1.0, 0.4), (0.2, 0.0), (0.1, 0.02), (0.3, 0.0), (1.0, 0.4)], 2, 0.4)]
    #[case::a_break_in_the_breath(&[(0.1, 0.02), (0.05, 0.0), (0.1, 0.02), (0.3, 0.0), (1.0, 0.4)], 1, 0.45)]
    #[case::no_breath(&[(0.2, 0.0), (1.0, 0.4), (0.5, 0.0), (1.0, 0.3)], 0, 0.0)]
    #[case::a_loud_short_word(&[(0.2, 0.1), (0.4, 0.0), (1.0, 0.4), (0.3, 0.0), (0.2, 0.1), (0.3, 0.0), (1.0, 0.4)], 0, 0.0)]
    #[case::a_long_quiet_word(&[(0.5, 0.02), (0.4, 0.0), (1.0, 0.4)], 0, 0.0)]
    #[case::no_pause_after(&[(0.2, 0.02), (0.12, 0.0), (1.0, 0.4)], 0, 0.0)]
    #[case::no_pause_before(&[(1.0, 0.4), (0.05, 0.0), (0.1, 0.02), (0.3, 0.0), (1.0, 0.4)], 0, 0.0)]
    #[case::only_one_sound(&[(0.2, 0.02), (0.5, 0.0)], 0, 0.0)]
    #[case::a_quiet_end(&[(1.0, 0.4), (0.4, 0.0), (0.2, 0.02)], 0, 0.0)]
    #[case::silence(&[(1.0, 0.0)], 0, 0.0)]
    #[case::empty(&[], 0, 0.0)]
    fn removes_only_the_breaths(
        #[case] list: &[(f32, f32)],
        #[case] count: usize,
        #[case] seconds: f32,
        #[values(8_000, 24_000, 44_100)] rate: u32,
    ) {
        let source = parts(rate, list);
        let mut pcm = source.clone();
        assert_eq!(remove_breaths(&mut pcm), count);
        let cut = source.samples.len() - pcm.samples.len();
        assert!((cut as f32 / rate as f32 - seconds).abs() < 0.021, "{cut}");
        // the speech does not change: only samples of a quiet sound can become 0
        let changed = source.samples[cut..].iter().zip(&pcm.samples).filter(|(a, b)| a != b);
        assert!(changed.clone().all(|(a, b)| a.abs() <= 0.02 && *b == 0.0));
        assert_eq!(changed.count() > 0, count > 0 && list[0].1 == 0.4 || count == 2 && seconds == 0.4);
        // a second time changes nothing
        assert_eq!(remove_breaths(&mut pcm), 0);
    }

    #[rstest]
    #[case::at_the_peak(0.891, false)]
    #[case::near_the_peak(0.85, false)]
    #[case::quiet(0.1, true)]
    #[case::loud(1.0, true)]
    #[case::silence(0.0005, false)]
    fn needs_gain_away_from_the_peak(#[case] peak: f32, #[case] expected: bool) {
        assert_eq!(needs_gain(peak), expected);
    }

    /// The encoding keeps the level: LAME makes it 0.45 dB lower without the correction of `LAME_SCALE`.
    #[test]
    fn encode_mp3_keeps_the_level() {
        let out = decode_mp3(&encode_mp3(&tone(RATE, 1.0, 0.5)).unwrap()).unwrap();
        // the middle of the file: the tone starts and stops suddenly, and this gives other peaks
        let middle = &out.samples[out.samples.len() / 4..out.samples.len() * 3 / 4];
        let change = 20.0 * (peak(middle) / 0.5).log10();
        assert!(change.abs() < 0.2, "{change} dB");
    }

    /// The MP3 file has the correct peak, also if the encoding changes the peak much. Thus `voices post-process` does not
    /// change the file again. `more_than_one`: one encoding is not sufficient.
    #[rstest]
    #[case::tone(tone(RATE, 0.5, 1.0), false)]
    #[case::click(Pcm { rate: RATE, samples: (0..RATE).map(|i| if i == 9000 { 0.9 } else { 0.0 }).collect() }, false)]
    #[case::square(Pcm { rate: RATE, samples: tone(RATE, 0.5, 1.0).samples.iter().map(|s| 0.5 * s.signum()).collect() }, true)]
    fn encode_at_peak_sets_the_peak_of_the_mp3_file(#[case] source: Pcm, #[case] more_than_one: bool) {
        let peak_of = |data: &[u8]| peak(&decode_mp3(data).unwrap().samples);
        let mut once = source.clone();
        normalize(&mut once);
        assert_eq!(needs_gain(peak_of(&encode_mp3(&once).unwrap())), more_than_one);
        let peak = peak_of(&encode_at_peak(source).unwrap());
        assert!(!needs_gain(peak), "{peak}");
    }

    #[rstest]
    #[case::mpeg1(44_100, 44_100)]
    #[case::mpeg2(24_000, 24_000)]
    #[case::mpeg2_5(8_000, 8_000)]
    #[case::not_mp3(96_000, 48_000)]
    #[case::between(23_000, 22_050)]
    #[case::too_low(4_000, 8_000)]
    fn mp3_rate_is_the_rate_or_the_next_lower_rate(#[case] rate: u32, #[case] expected: u32) {
        assert_eq!(mp3_rate(rate), expected);
    }

    /// The frames of an MP3 file without an ID3 tag: (MPEG version bits, bit rate in kbps, sample rate, mono).
    fn frames(mut data: &[u8]) -> Vec<(u8, u32, u32, bool)> {
        const RATES: [[u32; 3]; 4] =
            [[11_025, 12_000, 8_000], [0; 3], [22_050, 24_000, 16_000], [44_100, 48_000, 32_000]];
        const KBPS_V1: [u32; 15] = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];
        const KBPS_V2: [u32; 15] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
        let mut out = Vec::new();
        while data.len() >= 4 {
            assert!(
                data[0] == 0xff && data[1] & 0xe0 == 0xe0,
                "no frame header at {} bytes before the end",
                data.len()
            );
            let version = (data[1] >> 3) & 3;
            let kbps = if version == 3 { KBPS_V1 } else { KBPS_V2 }[usize::from(data[2] >> 4)];
            let rate = RATES[usize::from(version)][usize::from((data[2] >> 2) & 3)];
            let padding = u32::from((data[2] >> 1) & 1);
            let len = if version == 3 { 144 } else { 72 } * kbps * 1000 / rate + padding;
            out.push((version, kbps, rate, data[3] >> 6 == 3));
            data = &data[(len as usize).min(data.len())..];
        }
        out
    }

    /// The MP3 file: mono, 64 kbps CBR in each frame, the sample rate of the audio (or the next lower MP3 rate),
    /// and the same length (LAME adds less than 0.1 s).
    #[rstest]
    #[case::rate_24k(24_000, 24_000)]
    #[case::rate_22k(22_050, 22_050)]
    #[case::rate_44k(44_100, 44_100)]
    #[case::rate_16k(16_000, 16_000)]
    #[case::rate_96k(96_000, 48_000)]
    fn encode_mp3_makes_a_mono_64_kbps_file(#[case] rate: u32, #[case] expected: u32) {
        let mp3 = encode_mp3(&tone(rate, 1.0, 0.5)).unwrap();
        let frames = frames(&mp3);
        assert!(!frames.is_empty());
        assert!(frames.iter().all(|&(_, kbps, r, mono)| (kbps, r, mono) == (64, expected, true)), "{frames:?}");
        let pcm = decode_mp3(&mp3).unwrap();
        assert_eq!(pcm.rate, expected);
        assert!((1.0..1.1).contains(&pcm.seconds()), "{}", pcm.seconds());
    }

    /// `encode_line` accepts WAV and MP3 (`TONE`), and gives a quiet and a loud line the same peak.
    #[rstest]
    #[case::quiet_wav(wav(&tone(RATE, 0.5, 0.05)), RATE)]
    #[case::loud_wav(wav(&tone(RATE, 0.5, 1.0)), RATE)]
    #[case::mp3(TONE.to_vec(), 22_050)]
    fn encode_line_sets_the_peak(#[case] data: Vec<u8>, #[case] rate: u32) {
        let pcm = decode_mp3(&encode_line(&data, true).unwrap().0).unwrap();
        assert_eq!(pcm.rate, rate);
        assert!((0.85..0.95).contains(&peak(&pcm.samples)), "{}", peak(&pcm.samples));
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
