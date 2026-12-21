// CoreAudio runs independently of the socket. Never wait for the network on its callbacks.
use anyhow::{Context, Result, ensure};
use std::ffi::c_void;
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::{
    sync::mpsc,
    time::{Duration, sleep},
};

#[derive(Default)]
pub struct Status {
    pub ready: AtomicBool,
    pub muted: AtomicBool,
    pub playing: AtomicBool,
    pub failed: AtomicBool,
}

impl Status {
    pub fn title(&self) -> &'static str {
        if !self.ready.load(Ordering::Relaxed) {
            "Blitz   /   Gemini Live   /   Подключение…"
        } else if self.muted.load(Ordering::Relaxed) {
            "Blitz   /   Микрофон выключен   /   M включить"
        } else if self.playing.load(Ordering::Relaxed) {
            "Blitz   /   Gemini говорит   /   M выключить микрофон"
        } else {
            "Blitz   /   Слушаю   /   M выключить микрофон"
        }
    }
}

#[derive(Default)]
struct Speaker {
    samples: VecDeque<f32>,
    phase: u32,
    last: f32,
}

impl Speaker {
    fn push(&mut self, pcm: &[u8], rate: u32) -> Result<()> {
        ensure!(pcm.len().is_multiple_of(2), "invalid PCM");
        ensure!(
            self.samples.len() + pcm.len() / 2 * rate as usize / 24000 <= rate as usize * 30,
            "playback queue full"
        );
        for bytes in pcm.chunks_exact(2) {
            let sample = i16::from_le_bytes([bytes[0], bytes[1]]) as f32 / 32768.;
            while self.phase < rate {
                self.samples.push_back(
                    self.last + (sample - self.last) * (self.phase as f32 / rate as f32),
                );
                self.phase += 24000;
            }
            self.phase -= rate;
            self.last = sample;
        }
        Ok(())
    }
}

pub struct Audio {
    pub input: mpsc::Receiver<Vec<u8>>,
    speaker: Arc<Mutex<Speaker>>,
    rate: u32,
    engine: Option<Engine>,
}

impl Audio {
    pub fn open(status: Arc<Status>, check: bool) -> Result<Self> {
        let (tx, input) = mpsc::channel(12);
        let speaker = Arc::new(Mutex::new(Speaker::default()));
        if check {
            // Offline source for the network check. Never acquire any audio device.
            tokio::spawn(async move {
                let pcm = include_bytes!("../examples/target24.pcm");
                for chunk in pcm.chunks(1280).chain(std::iter::repeat(&[0u8; 1280][..])) {
                    if tx.send(chunk.to_vec()).await.is_err() {
                        break;
                    }
                    sleep(Duration::from_millis(40)).await;
                }
            });
            return Ok(Self {
                input,
                speaker,
                rate: 24000,
                engine: None,
            });
        }
        let callbacks = Box::new(Callbacks {
            tx,
            status,
            speaker: speaker.clone(),
            capture: Mutex::new(Capture::default()),
        });
        // Ownership moves to the two Objective-C blocks. Even if startup fails,
        // their last release drops the Rust allocation via blitz_drop.
        let ptr = unsafe { blitz_open(Box::into_raw(callbacks).cast()) };
        ensure!(
            !ptr.is_null(),
            "macOS Voice Processing could not start. Check input and output devices."
        );
        Ok(Self {
            input,
            speaker,
            rate: 24000,
            engine: Some(Engine(ptr)),
        })
    }

    pub fn play(&self, pcm: &[u8]) -> Result<()> {
        self.speaker.lock().unwrap().push(pcm, self.rate)
    }
    pub fn clear(&self) {
        *self.speaker.lock().unwrap() = Speaker::default();
    }
    pub fn idle(&self) -> bool {
        self.speaker.lock().unwrap().samples.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fractional_resampling_preserves_duration_across_chunks() -> Result<()> {
        for rate in [44100, 48000] {
            let mut out = Speaker::default();
            for chunk in [0; 48000].chunks(238) {
                out.push(chunk, rate)?;
            }
            assert_eq!(out.samples.len(), rate as usize);
        }
        Ok(())
    }
}

unsafe extern "C" {
    fn blitz_open(callbacks: *mut c_void) -> *mut c_void;
    fn blitz_close(engine: *mut c_void);
    fn blitz_test_bypass(engine: *mut c_void, bypass: bool);
}

struct Engine(*mut c_void);
impl Drop for Engine {
    fn drop(&mut self) {
        // SAFETY: the sole retained reference is returned by blitz_open.
        unsafe { blitz_close(self.0) }
    }
}

#[derive(Default)]
struct Capture {
    phase: u32,
    count: u32,
    sum: f32,
    packet: Vec<u8>,
}

impl Capture {
    fn feed(&mut self, samples: &[f32], stride: usize, hz: u32, tx: &mpsc::Sender<Vec<u8>>) {
        for frame in samples.chunks_exact(stride) {
            self.sum += frame[0];
            self.count += 1;
            self.phase += 16000;
            if self.phase >= hz {
                self.phase -= hz;
                let value = (self.sum / self.count as f32 * 32767.) as i16;
                self.packet.extend_from_slice(&value.to_le_bytes());
                self.count = 0;
                self.sum = 0.;
                if self.packet.len() == 1280 {
                    let _ = tx.try_send(std::mem::replace(
                        &mut self.packet,
                        Vec::with_capacity(1280),
                    ));
                }
            }
        }
    }
}

struct Callbacks {
    tx: mpsc::Sender<Vec<u8>>,
    status: Arc<Status>,
    speaker: Arc<Mutex<Speaker>>,
    capture: Mutex<Capture>,
}

// SAFETY: voice.m owns the box until both audio blocks have been released.
// The input and output pointers are borrowed only for one audio callback.
#[unsafe(no_mangle)]
unsafe extern "C" fn blitz_drop(ptr: *mut c_void) {
    unsafe { drop(Box::from_raw(ptr.cast::<Callbacks>())) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn blitz_input(
    ptr: *const c_void,
    data: *const f32,
    n: u32,
    stride: u32,
    hz: u32,
) {
    let c = unsafe { &*ptr.cast::<Callbacks>() };
    if let Ok(mut capture) = c.capture.try_lock() {
        if c.status.muted.load(Ordering::Relaxed) {
            *capture = Capture::default();
            return;
        }
        let samples = unsafe { std::slice::from_raw_parts(data, n as usize * stride as usize) };
        capture.feed(samples, stride as usize, hz, &c.tx);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn blitz_output(ptr: *const c_void, data: *mut f32, n: u32) {
    let c = unsafe { &*ptr.cast::<Callbacks>() };
    let out = unsafe { std::slice::from_raw_parts_mut(data, n as usize) };
    if let Ok(mut speaker) = c.speaker.try_lock() {
        c.status
            .playing
            .store(!speaker.samples.is_empty(), Ordering::Relaxed);
        for sample in out {
            *sample = speaker.samples.pop_front().unwrap_or_default();
        }
    } else {
        out.fill(0.);
    }
}

// Offline hardware diagnostic. Discard each mic packet after measuring its energy.
pub async fn echo_check() -> Result<()> {
    let mut audio = Audio::open(Arc::default(), false)?;
    let engine = audio.engine.as_ref().unwrap().0;
    let mut test = Speaker::default();
    // The bundled fixture is 16 kHz. Render it at 24 kHz at reduced amplitude.
    for pair in include_bytes!("../examples/target24.pcm")
        .chunks_exact(4)
        .take(26000)
    {
        let a = i16::from_le_bytes([pair[0], pair[1]]) as f32 / 65536.;
        let b = i16::from_le_bytes([pair[2], pair[3]]) as f32 / 65536.;
        test.samples.extend([a, (a + b) * 0.5, b]);
    }
    for bypass in [true, false] {
        // Only this isolated test toggles the filter. No socket or file sink exists here.
        unsafe {
            blitz_test_bypass(engine, bypass);
        }
        sleep(Duration::from_millis(600)).await;
        while audio.input.try_recv().is_ok() {}
        audio
            .speaker
            .lock()
            .unwrap()
            .samples
            .clone_from(&test.samples);
        let mut energy = 0.;
        let mut count = 0;
        for i in 0..90 {
            let chunk = tokio::time::timeout(Duration::from_secs(2), audio.input.recv())
                .await?
                .context("microphone unavailable")?;
            if i >= 12 {
                for pair in chunk.chunks_exact(2) {
                    let x = i16::from_le_bytes([pair[0], pair[1]]) as f64 / 32768.;
                    energy += x * x;
                    count += 1;
                }
            }
        }
        ensure!(audio.idle(), "output stalled");
        let level = 10. * (energy / count as f64).max(1e-12).log10();
        println!(
            "Echo cancellation {}: input RMS {:.1} dBFS",
            if bypass { "off" } else { "on" },
            level
        );
    }
    Ok(())
}
