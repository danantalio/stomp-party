use arcade_core::SynthCue;
use crossbeam_channel::{bounded, Sender};
use rodio::{OutputStream, Sink, Source};
use std::f32::consts::TAU;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

const SAMPLE_RATE: u32 = 44_100;

/// Non-blocking procedural arcade audio synthesizer running on a background thread.
/// Gracefully degrades to silent no-op on machines without an audio output device.
pub struct AudioEngine {
    tx: Option<Sender<SynthCue>>,
    muted: Arc<AtomicBool>,
    volume_bits: Arc<AtomicU32>,
}

impl AudioEngine {
    pub fn spawn(enabled: bool) -> Self {
        let muted = Arc::new(AtomicBool::new(false));
        let volume_bits = Arc::new(AtomicU32::new(0.75_f32.to_bits()));

        if !enabled {
            return Self {
                tx: None,
                muted,
                volume_bits,
            };
        }

        let (tx, rx) = bounded::<SynthCue>(32);
        let muted_bg = Arc::clone(&muted);
        let vol_bg = Arc::clone(&volume_bits);

        let _ = std::thread::Builder::new()
            .name("arcade-synth-audio".into())
            .spawn(move || {
                let Ok((_stream, stream_handle)) = OutputStream::try_default() else {
                    tracing::warn!("No audio output device available; running in silent audio mode");
                    while rx.recv().is_ok() {}
                    return;
                };

                while let Ok(cue) = rx.recv() {
                    if muted_bg.load(Ordering::Relaxed) {
                        continue;
                    }
                    let vol = f32::from_bits(vol_bg.load(Ordering::Relaxed)).clamp(0.0, 1.0);
                    if vol <= 0.001 {
                        continue;
                    }
                    let samples = synthesize_cue(cue, vol);
                    if let Ok(sink) = Sink::try_new(&stream_handle) {
                        sink.append(PcmBufferSource {
                            samples,
                            pos: 0,
                            sample_rate: SAMPLE_RATE,
                        });
                        sink.detach();
                    }
                }
            });

        Self {
            tx: Some(tx),
            muted,
            volume_bits,
        }
    }

    pub fn play(&self, cue: SynthCue) {
        if let Some(tx) = &self.tx {
            let _ = tx.try_send(cue);
        }
    }

    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::Relaxed)
    }

    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
    }

    pub fn volume(&self) -> f32 {
        f32::from_bits(self.volume_bits.load(Ordering::Relaxed))
    }

    pub fn set_volume(&self, volume: f32) {
        self.volume_bits
            .store(volume.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }
}

struct PcmBufferSource {
    samples: Vec<f32>,
    pos: usize,
    sample_rate: u32,
}

impl Iterator for PcmBufferSource {
    type Item = f32;

    fn next(&mut self) -> Option<Self::Item> {
        if self.pos < self.samples.len() {
            let s = self.samples[self.pos];
            self.pos += 1;
            Some(s)
        } else {
            None
        }
    }
}

impl Source for PcmBufferSource {
    fn current_frame_len(&self) -> Option<usize> {
        Some(self.samples.len().saturating_sub(self.pos))
    }
    fn channels(&self) -> u16 {
        1
    }
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
    fn total_duration(&self) -> Option<Duration> {
        Some(Duration::from_secs_f32(
            self.samples.len() as f32 / self.sample_rate as f32,
        ))
    }
}

fn synthesize_cue(cue: SynthCue, vol: f32) -> Vec<f32> {
    match cue {
        SynthCue::BalloonPop { combo } => {
            let dur = 0.14;
            let len = (SAMPLE_RATE as f32 * dur) as usize;
            let base_freq = 320.0 * 2.0_f32.powf((combo.min(12) as f32) / 12.0);
            let mut out = Vec::with_capacity(len);
            let mut phase = 0.0_f32;
            let mut noise_state = 0x1234_5678_u32;
            for i in 0..len {
                let t = i as f32 / SAMPLE_RATE as f32;
                let env = (-t * 24.0).exp();
                let freq = base_freq * (1.0 + 1.8 * (-t * 35.0).exp());
                phase += TAU * freq / SAMPLE_RATE as f32;
                // Brief pop burst noise in first 18ms
                noise_state = noise_state.wrapping_mul(1664525).wrapping_add(1013904223);
                let n = ((noise_state >> 16) as f32 / 32768.0 - 1.0) * (-t * 95.0).exp() * 0.45;
                let sample = (phase.sin() * 0.7 + n) * env * vol * 0.55;
                out.push(sample);
            }
            out
        }
        SynthCue::GoldenBonus => {
            let notes = [523.25_f32, 659.25, 783.99, 1046.50];
            synth_arpeggio(&notes, 0.065, vol * 0.50)
        }
        SynthCue::ArmorCrack => {
            let len = (SAMPLE_RATE as f32 * 0.12) as usize;
            let mut out = Vec::with_capacity(len);
            let mut nstate = 0xDEAD_BEEF_u32;
            for i in 0..len {
                let t = i as f32 / SAMPLE_RATE as f32;
                let env = (-t * 32.0).exp();
                let tri = ((t * 460.0) % 1.0 * 4.0 - 2.0).abs() - 1.0;
                nstate = nstate.wrapping_mul(1664525).wrapping_add(1013904223);
                let noise = (nstate >> 16) as f32 / 32768.0 - 1.0;
                out.push((tri * 0.55 + noise * 0.45) * env * vol * 0.50);
            }
            out
        }
        SynthCue::HazardBuzz => {
            let len = (SAMPLE_RATE as f32 * 0.22) as usize;
            let mut out = Vec::with_capacity(len);
            for i in 0..len {
                let t = i as f32 / SAMPLE_RATE as f32;
                let env = (1.0 - t / 0.22).max(0.0);
                let saw = ((t * 145.0) % 1.0) * 2.0 - 1.0;
                out.push(saw * env * vol * 0.35);
            }
            out
        }
        SynthCue::CountdownBeep { final_go } => {
            let freq = if final_go { 1318.5 } else { 880.0 };
            let dur = if final_go { 0.24 } else { 0.11 };
            let len = (SAMPLE_RATE as f32 * dur) as usize;
            let mut out = Vec::with_capacity(len);
            for i in 0..len {
                let t = i as f32 / SAMPLE_RATE as f32;
                let env = (-t * 12.0).exp();
                let s = (TAU * freq * t).sin() + 0.25 * (TAU * freq * 2.0 * t).sin();
                out.push(s * env * vol * 0.40);
            }
            out
        }
        SynthCue::RoundFanfare => {
            let notes = [523.25_f32, 659.25, 783.99, 1046.50, 1318.51];
            synth_arpeggio(&notes, 0.095, vol * 0.48)
        }
        SynthCue::WaterPlink {
            pitch_index,
            intensity,
        } => {
            // Pentatonic C major scale across 2 octaves.
            const PENTA: [f32; 8] = [261.63, 293.66, 329.63, 392.00, 440.00, 523.25, 587.33, 659.25];
            let freq = PENTA[(pitch_index as usize) % PENTA.len()];
            let dur = 0.28;
            let len = (SAMPLE_RATE as f32 * dur) as usize;
            let amp = vol * intensity.clamp(0.2, 1.0) * 0.42;
            let mut out = Vec::with_capacity(len);
            for i in 0..len {
                let t = i as f32 / SAMPLE_RATE as f32;
                let attack = (t / 0.006).min(1.0);
                let decay = (-t * 11.5).exp();
                let chime = (TAU * freq * t).sin() + 0.3 * (TAU * freq * 2.0 * t).sin() * (-t * 18.0).exp();
                out.push(chime * attack * decay * amp);
            }
            out
        }
    }
}

fn synth_arpeggio(notes: &[f32], step_s: f32, amp: f32) -> Vec<f32> {
    let total_dur = notes.len() as f32 * step_s + 0.18;
    let total_len = (SAMPLE_RATE as f32 * total_dur) as usize;
    let mut out = vec![0.0_f32; total_len];
    for (idx, &freq) in notes.iter().enumerate() {
        let start = (idx as f32 * step_s * SAMPLE_RATE as f32) as usize;
        let note_len = (0.24 * SAMPLE_RATE as f32) as usize;
        for j in 0..note_len {
            if start + j >= total_len {
                break;
            }
            let t = j as f32 / SAMPLE_RATE as f32;
            let env = (t / 0.005).min(1.0) * (-t * 10.0).exp();
            let s = (TAU * freq * t).sin() * 0.75 + (TAU * freq * 2.0 * t).sin() * 0.25;
            out[start + j] += s * env * amp;
        }
    }
    out
}
