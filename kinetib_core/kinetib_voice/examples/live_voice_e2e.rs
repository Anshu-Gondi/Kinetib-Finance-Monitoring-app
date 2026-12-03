// examples/live_voice_e2e.rs
// Captures live mic audio (or converts an input audio file) -> 16 kHz mono PCM 16-bit WAV,
// verifies native ABI via `kinetib_voice::ffi::verify_native_abi()`, streams PCM 16-bit chunks
// through a pre-allocated SPSC ring, and runs streaming ASR via `kinetib_voice::asr::backend`
// (`asr-sherpa-onnx`) plus intent/prompt inspection.

use anyhow::{bail, ensure, Context, Result};
#[cfg(feature = "asr-sherpa-onnx")]
use kinetib_voice::asr::backend::{
    create_backend, AsrBackendConfig, BackendTranscript, SherpaOnlineTransducerConfig,
    TranscriptKind, ASR_FRAME_SAMPLES, ASR_SAMPLE_RATE_HZ,
};
use kinetib_voice::ffi::verify_native_abi;
use kinetib_voice::fin_voice_codebooks::FIN_VOICE_CODEBOOK_FVCB;
use kinetib_voice::intent::classify_intent;
use kinetib_voice::prompt::build_prompt_draft;
use kinetib_voice::transcript::{clean_transcript, CleanupPolicy, TranscriptLanguage};
use std::env;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

const RING_SLOTS: usize = 64;
const RING_MASK: usize = RING_SLOTS - 1;
const FRAME_CAP: usize = 1024;

#[repr(align(64))]
struct AlignedSlot {
    samples: [i16; FRAME_CAP],
    len: usize,
}

#[repr(align(64))]
struct SpscPcmQueue {
    head: AtomicUsize,
    tail: AtomicUsize,
    slots: Box<[AlignedSlot]>,
}

impl SpscPcmQueue {
    fn new() -> Self {
        let mut slots = Vec::with_capacity(RING_SLOTS);
        for _ in 0..RING_SLOTS {
            slots.push(AlignedSlot {
                samples: [0_i16; FRAME_CAP],
                len: 0,
            });
        }
        Self {
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
            slots: slots.into_boxed_slice(),
        }
    }

    fn push(&self, pcm: &[i16]) -> bool {
        if pcm.is_empty() || pcm.len() > FRAME_CAP {
            return false;
        }
        let h = self.head.load(Ordering::Relaxed);
        let t = self.tail.load(Ordering::Acquire);
        if (h - t) >= RING_SLOTS {
            return false;
        }
        let idx = h & RING_MASK;
        // SAFETY: Single producer owns slot `idx` while (h - t) < RING_SLOTS.
        unsafe {
            let slot = (&*self.slots.as_ptr().add(idx)) as *const AlignedSlot as *mut AlignedSlot;
            (&mut (*slot).samples)[..pcm.len()].copy_from_slice(pcm);
            (*slot).len = pcm.len();
        }
        self.head.store(h.wrapping_add(1), Ordering::Release);
        true
    }

    fn pop(&self, out: &mut [i16; FRAME_CAP]) -> Option<usize> {
        let t = self.tail.load(Ordering::Relaxed);
        let h = self.head.load(Ordering::Acquire);
        if t == h {
            return None;
        }
        let idx = t & RING_MASK;
        let slot = &self.slots[idx];
        let n = slot.len.min(FRAME_CAP);
        out[..n].copy_from_slice(&slot.samples[..n]);
        self.tail.store(t.wrapping_add(1), Ordering::Release);
        Some(n)
    }
}

fn transcode_file_to_pcm16_wav(input: &Path, wav_out: &Path) -> Result<()> {
    let status = Command::new("ffmpeg")
        .args(["-y", "-v", "error", "-i"])
        .arg(input)
        .args([
            "-ac",
            "1",
            "-ar",
            "16000",
            "-sample_fmt",
            "s16",
            "-f",
            "wav",
        ])
        .arg(wav_out)
        .status()
        .context("failed to run ffmpeg")?;
    ensure!(status.success(), "ffmpeg failed with status {status}");
    Ok(())
}

/// Interactive microphone capture: press Enter to start speaking, then press Enter again to stop.
/// Uses PulseAudio (`default`) via ffmpeg; adjust input device if your WSL/Linux setup uses another source.
fn record_mic_to_pcm16_wav(wav_out: &Path) -> Result<()> {
    println!(
        "Embedded .fvcb blob size: {} bytes",
        FIN_VOICE_CODEBOOK_FVCB.len()
    );
    println!("Press ENTER to start speaking...");
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;

    let mut child = Command::new("ffmpeg")
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "pulse",
            "-i",
            "default",
            "-ac",
            "1",
            "-ar",
            "16000",
            "-sample_fmt",
            "s16",
            "-f",
            "wav",
        ])
        .arg(wav_out)
        .stdin(Stdio::piped())
        .spawn()
        .context("failed to start ffmpeg microphone capture (-f pulse -i default)")?;

    println!("Recording (16 kHz mono PCM16)... Speak now, then press ENTER to stop.");
    io::stdout().flush()?;
    line.clear();
    io::stdin().read_line(&mut line)?;

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(b"q\n");
    }
    let status = child
        .wait()
        .context("failed while waiting for ffmpeg mic capture")?;
    ensure!(status.success(), "ffmpeg mic capture exited with {status}");
    Ok(())
}

fn read_wav_pcm16_mono(path: &Path) -> Result<(u32, Vec<i16>)> {
    let mut file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf)?;
    ensure!(
        buf.len() >= 44 && &buf[0..4] == b"RIFF" && &buf[8..12] == b"WAVE",
        "invalid WAV"
    );

    let mut sr = 16_000_u32;
    let mut audio_fmt = 0_u16;
    let mut ch = 0_u16;
    let mut bps = 0_u16;
    let mut pcm_bytes: Option<&[u8]> = None;

    let mut pos = 12_usize;
    while pos + 8 <= buf.len() {
        let id = &buf[pos..pos + 4];
        let sz =
            u32::from_le_bytes([buf[pos + 4], buf[pos + 5], buf[pos + 6], buf[pos + 7]]) as usize;
        let start = pos + 8;
        let end = start.saturating_add(sz).min(buf.len());
        if id == b"fmt " && end - start >= 16 {
            audio_fmt = u16::from_le_bytes([buf[start], buf[start + 1]]);
            ch = u16::from_le_bytes([buf[start + 2], buf[start + 3]]);
            sr = u32::from_le_bytes([
                buf[start + 4],
                buf[start + 5],
                buf[start + 6],
                buf[start + 7],
            ]);
            bps = u16::from_le_bytes([buf[start + 14], buf[start + 15]]);
        } else if id == b"data" {
            pcm_bytes = Some(&buf[start..end]);
            break;
        }
        pos = end + (sz & 1);
    }

    ensure!(
        audio_fmt == 1 && ch == 1 && bps == 16,
        "expected PCM 16-bit mono WAV"
    );
    let raw = pcm_bytes.context("missing WAV data chunk")?;
    let mut out = Vec::with_capacity(raw.len() / 2);
    for pair in raw.chunks_exact(2) {
        out.push(i16::from_le_bytes([pair[0], pair[1]]));
    }
    Ok((sr, out))
}

#[inline]
fn quantize_rms_band_frame(
    pcm: &[i16],
    centroids: &[f32],
    dim: usize,
    codebook_size: usize,
    feat_scratch: &mut [f32],
    out_rms: &mut f32,
) -> usize {
    let inv = 1.0_f32 / 32768.0_f32;
    let mut sq_total = 0.0_f64;
    let band = (pcm.len() + dim - 1) / dim;
    for d in 0..dim {
        let start = d * band;
        let end = (start + band).min(pcm.len());
        if start >= end {
            feat_scratch[d] = 0.0;
            continue;
        }
        let mut acc = 0.0_f64;
        for &s in &pcm[start..end] {
            let v = (s as f32) * inv;
            acc += (v as f64) * (v as f64);
        }
        sq_total += acc;
        let r = (acc / ((end - start) as f64)).sqrt() as f32;
        feat_scratch[d] = if r.is_finite() { r } else { 0.0 };
    }
    *out_rms = ((sq_total / (pcm.len().max(1) as f64)).sqrt()) as f32;

    if centroids.len() < codebook_size * dim || codebook_size == 0 || dim == 0 {
        return 0;
    }

    let mut best_id = 0_usize;
    let mut best_d2 = f32::INFINITY;
    for k in 0..codebook_size {
        let c_slice = &centroids[k * dim..(k + 1) * dim];
        let mut d2 = 0.0_f32;
        for d in 0..dim {
            let diff = feat_scratch[d] - c_slice[d];
            d2 += diff * diff;
        }
        if d2.is_finite() && d2 < best_d2 {
            best_d2 = d2;
            best_id = k;
        }
    }
    best_id
}

#[cfg(feature = "asr-sherpa-onnx")]
fn run_streaming_transducer_asr(
    pcm: &[i16],
    encoder: &str,
    decoder: &str,
    joiner: &str,
    tokens: &str,
) -> Result<String> {
    let cfg = SherpaOnlineTransducerConfig::new(encoder, decoder, joiner, tokens);
    let mut backend = create_backend(AsrBackendConfig::SherpaOnnxOnlineTransducer(cfg))
        .map_err(|e| anyhow::anyhow!("failed to create SherpaOnlineTransducer: {e}"))?;

    let mut latest_text = String::new();
    let mut sink = |item: BackendTranscript<'_>| {
        match item.kind {
            TranscriptKind::Partial => print!("\r[ASR partial] {}", item.text),
            TranscriptKind::Final => println!("\r[ASR final]   {}", item.text),
        }
        let _ = io::stdout().flush();
        latest_text = item.text.to_owned();
        Ok(())
    };

    let mut pad_frame = [0_i16; ASR_FRAME_SAMPLES];
    for chunk in pcm.chunks(ASR_FRAME_SAMPLES) {
        if chunk.len() == ASR_FRAME_SAMPLES {
            backend
                .push_audio(chunk, ASR_SAMPLE_RATE_HZ, &mut sink)
                .map_err(|e| anyhow::anyhow!("push_audio failed: {e}"))?;
        } else {
            pad_frame.fill(0);
            pad_frame[..chunk.len()].copy_from_slice(chunk);
            backend
                .push_audio(&pad_frame, ASR_SAMPLE_RATE_HZ, &mut sink)
                .map_err(|e| anyhow::anyhow!("push_audio (tail) failed: {e}"))?;
        }
    }

    backend
        .finish(&mut sink)
        .map_err(|e| anyhow::anyhow!("finish failed: {e}"))?;

    Ok(latest_text)
}

fn inspect_transcript_accuracy(raw_text: &str, lang: &str) -> Result<()> {
    if raw_text.trim().is_empty() {
        println!("[INTENT] Skipped (empty transcript)");
        return Ok(());
    }
    let transcript_lang = match lang {
        "fr" => TranscriptLanguage::French,
        "hi" => TranscriptLanguage::Hindi,
        _ => TranscriptLanguage::English,
    };
    let cleaned = clean_transcript(raw_text, transcript_lang, CleanupPolicy::Conservative)
        .map_err(|e| anyhow::anyhow!("clean_transcript failed: {e}"))?;
    let intent = classify_intent(cleaned.cleaned(), cleaned.language())
        .map_err(|e| anyhow::anyhow!("classify_intent failed: {e}"))?;
    let draft = build_prompt_draft(&cleaned, &intent)
        .map_err(|e| anyhow::anyhow!("build_prompt_draft failed: {e}"))?;

    println!(
        "[INTENT] cleaned={:?} kind={:?} decision={:?} conf={:.3} mode={:?}",
        cleaned.cleaned(),
        intent.kind,
        intent.decision,
        intent.confidence,
        draft.mode()
    );
    Ok(())
}

fn main() -> Result<()> {
    // Usage:
    //   live_voice_e2e <input.mp3|mic> <en|fr|hi> <codebook_size> [encoder decoder joiner tokens]
    let args: Vec<String> = env::args().collect();
    if args.len() < 4 {
        bail!(
            "usage: live_voice_e2e <input.mp3|mic> <en|fr|hi> <codebook_size> [encoder decoder joiner tokens]"
        );
    }

    let abi = verify_native_abi().context("native ABI check failed")?;
    let source_arg = args[1].as_str();
    let lang = args[2].as_str();
    ensure!(
        matches!(lang, "en" | "fr" | "hi"),
        "unsupported language: {lang}"
    );
    let codebook_size: usize = args[3].parse().context("invalid codebook_size")?;
    let dim = abi.feature_dimension as usize;
    let frame_samples = (abi.frame_samples as usize).min(FRAME_CAP);

    let centroids = vec![0.0_f32; codebook_size.saturating_mul(dim)];
    let wav_path = PathBuf::from("/tmp/kinetib_e2e_16k_mono.wav");

    let t0 = Instant::now();
    if source_arg == "mic" || source_arg == "--mic" {
        record_mic_to_pcm16_wav(&wav_path)?;
    } else {
        transcode_file_to_pcm16_wav(Path::new(source_arg), &wav_path)?;
    }

    let (sr, pcm) = read_wav_pcm16_mono(&wav_path)?;
    ensure!(
        sr == abi.sample_rate_hz,
        "WAV sample rate {sr} != ABI {}",
        abi.sample_rate_hz
    );
    let pcm = Arc::new(pcm);

    let prod_done = Arc::new(AtomicBool::new(false));
    let queue = Arc::new(SpscPcmQueue::new());

    let prod_pcm = Arc::clone(&pcm);
    let prod_q = Arc::clone(&queue);
    let prod_flag = Arc::clone(&prod_done);
    let prod = thread::spawn(move || {
        for chunk in prod_pcm.chunks(frame_samples) {
            while !prod_q.push(chunk) {
                thread::yield_now();
            }
        }
        prod_flag.store(true, Ordering::Release);
    });

    let cons_q = Arc::clone(&queue);
    let cons_flag = Arc::clone(&prod_done);
    let cons = thread::spawn(move || -> (u64, usize, f32) {
        let mut scratch_pcm = [0_i16; FRAME_CAP];
        let mut feat = vec![0.0_f32; dim];
        let mut frames = 0_u64;
        let mut last_cw = 0_usize;
        let mut last_rms = 0.0_f32;

        loop {
            if let Some(n) = cons_q.pop(&mut scratch_pcm) {
                last_cw = quantize_rms_band_frame(
                    &scratch_pcm[..n],
                    &centroids,
                    dim,
                    codebook_size,
                    &mut feat,
                    &mut last_rms,
                );
                frames += 1;
            } else if cons_flag.load(Ordering::Acquire) {
                break;
            } else {
                thread::sleep(Duration::from_millis(1));
            }
        }
        (frames, last_cw, last_rms)
    });

    let (frames_quantized, last_codeword, last_rms) = cons
        .join()
        .map_err(|_| anyhow::anyhow!("consumer thread panicked"))?;
    prod.join()
        .map_err(|_| anyhow::anyhow!("producer thread panicked"))?;

    println!(
        "[E2E] lang={lang} sr={sr}Hz prep_ms={:.2} frames={frames_quantized} last_codeword={last_codeword} last_rms={last_rms:.5}",
        t0.elapsed().as_secs_f64() * 1000.0
    );

    #[cfg(feature = "asr-sherpa-onnx")]
    if args.len() >= 8 {
        let t_asr = Instant::now();
        let transcript =
            run_streaming_transducer_asr(pcm.as_slice(), &args[4], &args[5], &args[6], &args[7])?;
        println!(
            "[ASR] elapsed_ms={:.2} transcript=\"{transcript}\"",
            t_asr.elapsed().as_secs_f64() * 1000.0
        );
        inspect_transcript_accuracy(&transcript, lang)?;
    }

    Ok(())
}
