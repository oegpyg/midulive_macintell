//! Fuente de vídeo: decodifica un archivo con AVAssetReader (VideoToolbox por
//! hardware) en su propio hilo y publica cada fotograma a su hora. El audio
//! entra en el mezclador como una entrada más, al mismo reloj que la imagen.

use super::audio::{AudioInput, BLOCK_FRAMES, SAMPLE_RATE};
use super::capture::FrameSlot;
use objc2::rc::autoreleasepool;
use objc2_core_media::CMSampleBuffer;
use platform::av::{Asset, Reader};
use platform::cm::{SampleBufferExt, seconds};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

/// Margen de decodificación. Ambas pistas conservan su hora de presentación.
const VIDEO_LEAD: Duration = Duration::from_millis(45);
const AUDIO_LEAD: Duration = Duration::from_millis(110);
/// Margen de audio entregado por debajo del cual se vuelve a rellenar.
const AUDIO_REFILL: Duration = Duration::from_millis(80);
/// Espera máxima entre vueltas del bucle (para atender a la cancelación).
const MAX_WAIT: Duration = Duration::from_millis(20);
/// Más que esto (unos 115 días) sólo lo declara un archivo dañado.
const MAX_DURATION_SECS: f64 = 1.0e7;
const CHANNELS: usize = 2;

/// Ajustes que cambian sin reiniciar la reproducción.
pub struct VideoControl {
    pub audio: Arc<AudioInput>,
    pub looping: AtomicBool,
    speed: AtomicU32,
}

impl Default for VideoControl {
    fn default() -> Self {
        Self {
            audio: Arc::new(AudioInput::default()),
            looping: AtomicBool::new(true),
            speed: AtomicU32::new(1.0f32.to_bits()),
        }
    }
}

impl VideoControl {
    pub fn set_speed(&self, speed: f32) {
        self.speed.store(
            crate::config::playback_speed(speed).to_bits(),
            Ordering::Relaxed,
        );
    }

    fn speed(&self) -> f64 {
        f64::from(f32::from_bits(self.speed.load(Ordering::Relaxed)))
    }
}

struct PlaybackClock {
    anchor: Instant,
    media_at: Duration,
    speed: f64,
}

impl PlaybackClock {
    fn new(anchor: Instant, speed: f64) -> Self {
        Self {
            anchor,
            media_at: Duration::ZERO,
            speed,
        }
    }

    fn position(&self, now: Instant) -> Duration {
        self.media_at.saturating_add(
            now.saturating_duration_since(self.anchor)
                .mul_f64(self.speed),
        )
    }

    fn elapsed(&self) -> Duration {
        self.position(Instant::now())
    }

    fn when(&self, media: Duration) -> Option<Instant> {
        if media >= self.media_at {
            self.anchor
                .checked_add((media - self.media_at).div_f64(self.speed))
        } else {
            self.anchor
                .checked_sub((self.media_at - media).div_f64(self.speed))
        }
    }

    fn set_speed(&mut self, speed: f64, now: Instant) {
        self.media_at = self.position(now);
        self.anchor = now;
        self.speed = speed;
    }
}

#[derive(Default)]
struct AudioResampler {
    phase: f64,
}

impl AudioResampler {
    /// La fase sobrante pasa a la siguiente muestra de AVFoundation para que
    /// la duración del audio no derive por redondear cada bloque por separado.
    fn process(&mut self, input: &[f32], speed: f64, output: &mut Vec<f32>) -> f64 {
        output.clear();
        let frames = input.len() / CHANNELS;
        let offset = self.phase;
        while self.phase < frames as f64 {
            let index = self.phase.floor() as usize;
            let next = (index + 1).min(frames - 1);
            let fraction = (self.phase - index as f64) as f32;
            for channel in 0..CHANNELS {
                let a = input[index * CHANNELS + channel];
                let b = input[next * CHANNELS + channel];
                output.push(a + (b - a) * fraction);
            }
            self.phase += speed;
        }
        self.phase -= frames as f64;
        offset
    }
}

/// Reproduce mientras existe; al soltarlo se detiene.
pub struct VideoPlayer {
    cancelled: Arc<AtomicBool>,
    control: Arc<VideoControl>,
}

impl VideoPlayer {
    /// `active`: si alguien usa los frames. Mientras no (ventana oculta y sin
    /// emisión ni grabación) el reloj y el audio siguen, pero no se decodifica la
    /// imagen; al volver, se retoma en el punto en que va la reproducción.
    pub fn start(
        path: &str,
        slot: Arc<FrameSlot>,
        control: Arc<VideoControl>,
        active: Arc<AtomicBool>,
        fps: u32,
    ) -> Self {
        let cancelled = Arc::new(AtomicBool::new(false));
        let (path, stop, ctl) = (path.to_string(), cancelled.clone(), control.clone());
        let spawned = std::thread::Builder::new()
            .name("midulive-video".into())
            .spawn(move || {
                platform::process::set_thread_qos(platform::process::ThreadQos::UserInitiated);
                play(&path, &slot, &ctl, &stop, &active, fps)
            });
        if let Err(e) = spawned {
            log::warn!("No se pudo arrancar el hilo de vídeo: {e}");
        }
        Self { cancelled, control }
    }
}

impl Drop for VideoPlayer {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
        self.control.audio.clear();
    }
}

/// Una pasada por el archivo (cada vuelta del bucle crea un lector nuevo).
type Pass = Reader;

/// Cómo acabó (un tramo de) una pasada.
enum PassEnd {
    /// Llegó al final del archivo. `produced`: salió imagen o audio.
    Finished { produced: bool },
    /// Cambió si se usan los frames: la pasada sigue en `at` (posición en el
    /// archivo) con o sin imagen. `audio_at`: hasta dónde ya se entregó el audio.
    Switch { at: Duration, audio_at: Duration },
}

fn play(
    path: &str,
    slot: &FrameSlot,
    control: &VideoControl,
    cancelled: &AtomicBool,
    active: &AtomicBool,
    fps: u32,
) {
    if path.is_empty() {
        return;
    }
    // Un disco externo que aún no se ha montado (o iCloud descargando el
    // archivo) no deja la fuente vacía para siempre: se espera a que aparezca.
    let mut warned = false;
    while !std::path::Path::new(path).is_file() {
        if !warned {
            warned = true;
            log::warn!("Vídeo no encontrado: {path}; se esperará a que aparezca");
        }
        if !super::sys::sleep_unless(cancelled, Duration::from_secs(2)) {
            return;
        }
    }
    let asset = Asset::open(path);
    let duration = asset.duration_secs();
    // Una duración absurda (archivo dañado) desbordaría `origin + duration`: se
    // trata como desconocida.
    let known = duration.is_finite() && duration > 0.0 && duration < MAX_DURATION_SECS;
    let duration = Duration::from_secs_f64(if known { duration } else { 0.0 });
    // Con duración desconocida no se puede retomar a mitad: siempre con imagen,
    // y la pasada no se corta aunque nadie use los frames.
    let has_audio = asset.has_audio();
    let mut clock = PlaybackClock::new(
        super::sys::video_ticks(Instant::now(), fps).2,
        control.speed(),
    );
    let mut failures = 0;
    // Dónde sigue la pasada en curso tras un cambio (posición y audio entregado).
    let mut resume: Option<(Duration, Duration)> = None;
    while !cancelled.load(Ordering::Relaxed) {
        if let Some(ahead) = clock.anchor.checked_duration_since(Instant::now())
            && ahead > VIDEO_LEAD
        {
            std::thread::sleep((ahead - VIDEO_LEAD).min(MAX_WAIT));
            continue;
        }
        // Se obtiene el primer frame para el tamaño nativo y se conserva
        // el último en vídeos sin bucle. Al ocultarse sólo cambia la pista
        // de imagen: el reloj y el cursor del audio siguen avanzando.
        let needs_image = |elapsed: Duration| {
            duration.is_zero()
                || (active.load(Ordering::Relaxed)
                    && (slot.generation() == 0
                        || slot.video_users.load(Ordering::Relaxed) > 0
                        || (!control.looping.load(Ordering::Relaxed)
                            && duration.saturating_sub(elapsed) <= Duration::from_millis(300))))
        };
        let with_video = needs_image(clock.elapsed());
        let (start, audio_from) = resume.take().unwrap_or_default();
        let end = if !start.is_zero() && start >= duration {
            PassEnd::Finished { produced: true }
        } else if !with_video && !has_audio {
            wait_inactive(&mut clock, duration, &needs_image, control, cancelled)
        } else {
            autoreleasepool(|_| match open(&asset, start, with_video) {
                Some(pass) => run_pass(
                    &pass,
                    &mut clock,
                    audio_from,
                    slot,
                    control,
                    cancelled,
                    &needs_image,
                    with_video,
                ),
                None => PassEnd::Finished { produced: false },
            })
        };
        if cancelled.load(Ordering::Relaxed) {
            break;
        }
        match end {
            PassEnd::Switch { at, audio_at } => {
                let now = if needs_image(clock.elapsed()) {
                    "se retoma"
                } else {
                    "deja de decodificarse"
                };
                log::info!("Vídeo: la imagen {now} en {:.2} s", at.as_secs_f64());
                resume = Some((at, audio_at));
                continue;
            }
            // Retomada a mitad, puede no quedar nada que leer: no es un fallo.
            PassEnd::Finished { produced: false } if start.is_zero() => {
                // Un archivo que no se puede leer ahora (disco externo dormido, iCloud
                // descargándolo) puede volver: se reintenta cada vez más espaciado
                // (hasta 30 s) en vez de dejar la fuente congelada para siempre.
                failures += 1;
                if failures == 3 {
                    log::warn!("No se pudo reproducir el vídeo {path}; se seguirá reintentando");
                }
                if failures >= 3 {
                    let wait = Duration::from_secs((1u64 << (failures - 3).min(5)).min(30));
                    if !super::sys::sleep_unless(cancelled, wait) {
                        return;
                    }
                    clock = PlaybackClock::new(
                        super::sys::video_ticks(Instant::now(), fps).2,
                        control.speed(),
                    );
                    continue;
                }
            }
            PassEnd::Finished { produced: true } if failures >= 3 => {
                log::info!("Vídeo {path}: reproducción recuperada");
                failures = 0;
            }
            PassEnd::Finished { .. } => failures = 0,
        }
        // Sin bucle: se queda el último fotograma hasta que se active o se quite la fuente.
        let paused = !control.looping.load(Ordering::Relaxed);
        while !control.looping.load(Ordering::Relaxed) {
            if cancelled.load(Ordering::Relaxed) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        // La vuelta empieza justo donde acaba la anterior; si ya vamos tarde, desde ahora.
        let now = Instant::now();
        let next = clock.when(duration).unwrap_or(now);
        let origin = if paused
            || duration.is_zero()
            || now.saturating_duration_since(next) > Duration::from_millis(250)
        {
            super::sys::video_ticks(now, fps).2
        } else {
            next
        };
        clock = PlaybackClock::new(origin, control.speed());
    }
}

/// Sin imagen que decodificar ni audio: sólo corre el reloj hasta el final de
/// la pasada o hasta que vuelvan a usarse los frames.
fn wait_inactive(
    clock: &mut PlaybackClock,
    duration: Duration,
    needs_image: &impl Fn(Duration) -> bool,
    control: &VideoControl,
    cancelled: &AtomicBool,
) -> PassEnd {
    while !cancelled.load(Ordering::Relaxed) {
        let elapsed = clock.elapsed();
        let speed = control.speed();
        if clock.speed != speed {
            clock.set_speed(speed, Instant::now());
        }
        if needs_image(elapsed) {
            return PassEnd::Switch {
                at: elapsed,
                audio_at: elapsed,
            };
        }
        if elapsed >= duration {
            break;
        }
        std::thread::sleep(MAX_WAIT);
    }
    PassEnd::Finished { produced: true }
}

/// Lector desde `start` (posición en el archivo), con imagen sólo si `with_video`.
fn open(asset: &Asset, start: Duration, with_video: bool) -> Option<Pass> {
    // PCM float32 intercalado a 48 kHz estéreo: el formato del mezclador.
    match asset.reader(start, with_video, SAMPLE_RATE, CHANNELS as u32) {
        Ok(pass) => Some(pass),
        Err(error) => {
            log::warn!("{error}");
            None
        }
    }
}

/// Segundos de presentación de una muestra (0 si no lo trae o está dañado).
fn pts(sample: &CMSampleBuffer) -> Duration {
    let secs = seconds(sample.pts());
    let valid = secs.is_finite() && (0.0..MAX_DURATION_SECS).contains(&secs);
    Duration::from_secs_f64(if valid { secs } else { 0.0 })
}

/// PCM float32 intercalado de una muestra de audio, en `data` (se reutiliza
/// su memoria de una muestra a la siguiente).
fn pcm_into(sample: &CMSampleBuffer, data: &mut Vec<f32>) {
    sample.copy_f32(data);
}

/// Reproduce (lo que queda de) una pasada con el reloj de la fuente.
/// El audio anterior a `audio_from` ya se entregó y se salta. Si cambia si se
/// usan los frames (`active` distinto de `with_video`), se para para seguir en
/// otro lector (ver `PassEnd::Switch`).
#[allow(clippy::too_many_arguments)]
fn run_pass(
    pass: &Pass,
    clock: &mut PlaybackClock,
    audio_from: Duration,
    slot: &FrameSlot,
    control: &VideoControl,
    cancelled: &AtomicBool,
    needs_image: &impl Fn(Duration) -> bool,
    with_video: bool,
) -> PassEnd {
    let mut next_frame = pass.next_video();
    let mut audio: Vec<f32> = Vec::new();
    let mut raw_audio = Vec::new();
    let mut resampler = AudioResampler::default();
    let mut audio_pos = 0usize; // muestras (no fotogramas) ya entregadas de `audio`
    let mut audio_at = audio_from; // instante del primer fotograma pendiente de `audio`
    let mut audio_done = !pass.has_audio();
    let mut produced = false;
    let frame_secs = clock.speed / SAMPLE_RATE as f64;
    let audio_lead = AUDIO_LEAD.mul_f64(clock.speed);
    let video_lead = VIDEO_LEAD.mul_f64(clock.speed);
    let audio_refill = AUDIO_REFILL.mul_f64(clock.speed);
    while !cancelled.load(Ordering::Relaxed) {
        let speed = control.speed();
        if speed != clock.speed {
            clock.set_speed(speed, Instant::now());
            control.audio.clear();
            let at = clock.elapsed();
            return PassEnd::Switch { at, audio_at: at };
        }
        if needs_image(clock.elapsed()) != with_video {
            let at = clock.elapsed();
            return PassEnd::Switch {
                at,
                audio_at: audio_at.max(at),
            };
        }
        // Un pool por vuelta: lo que AVFoundation autolibera al leer muestras se
        // suelta enseguida y no se acumula durante toda la pasada (vídeos largos).
        let Some(wake) = autoreleasepool(|_| {
            let elapsed = clock.elapsed();
            // Audio: se entrega lo que cae antes de `elapsed + AUDIO_LEAD`.
            let horizon = elapsed + audio_lead;
            while !audio_done {
                if audio_pos >= audio.len() {
                    match pass.next_audio() {
                        Some(sample) => {
                            audio_at = pts(&sample);
                            let keep_from = elapsed
                                .saturating_sub(Duration::from_secs_f64(
                                    BLOCK_FRAMES as f64 * frame_secs,
                                ))
                                .max(audio_from);
                            let length = (sample.sample_count() as f64 / SAMPLE_RATE as f64)
                                .min(MAX_DURATION_SECS);
                            if audio_at.saturating_add(Duration::from_secs_f64(length)) <= keep_from
                            {
                                continue;
                            }
                            pcm_into(&sample, &mut raw_audio);
                            let offset = resampler.process(&raw_audio, clock.speed, &mut audio);
                            audio_at += Duration::from_secs_f64(offset / SAMPLE_RATE as f64);
                            audio_pos = 0;
                            if audio_at < keep_from {
                                let frames =
                                    ((keep_from - audio_at).as_secs_f64() / frame_secs) as usize;
                                audio_pos = (frames * CHANNELS).min(audio.len()) & !1;
                                audio_at += Duration::from_secs_f64(
                                    (audio_pos / CHANNELS) as f64 * frame_secs,
                                );
                            }
                            continue;
                        }
                        None => {
                            audio_done = true;
                            break;
                        }
                    }
                }
                if audio_at >= horizon {
                    break;
                }
                let frames_due = ((horizon - audio_at).as_secs_f64() / frame_secs).ceil() as usize;
                let take = (frames_due * CHANNELS).min(audio.len() - audio_pos) & !1;
                if take == 0 {
                    break;
                }
                control.audio.push_interleaved(
                    &audio[audio_pos..audio_pos + take],
                    CHANNELS,
                    clock.when(audio_at),
                );
                audio_pos += take;
                audio_at = audio_at.saturating_add(Duration::from_secs_f64(
                    (take / CHANNELS) as f64 * frame_secs,
                ));
                produced = true;
            }
            // Si el lector se atasca, sirve primero el PCM y salta imágenes ya
            // sustituidas. Acota el trabajo de vídeo entre dos entregas de audio.
            let video_budget = Instant::now() + Duration::from_millis(5);
            while let Some(sample) = next_frame.take() {
                let time = pts(&sample);
                let elapsed = clock.elapsed();
                if time > elapsed + video_lead {
                    next_frame = Some(sample);
                    break;
                }
                next_frame = pass.next_video();
                if next_frame
                    .as_ref()
                    .is_none_or(|next| pts(next) > clock.elapsed())
                    && let Some(image) = sample.image()
                    && let Some(when) = clock.when(time)
                {
                    slot.schedule(when, image);
                    produced = true;
                }
                if Instant::now() >= video_budget {
                    break;
                }
            }
            if next_frame.is_none() && audio_done {
                return None;
            }
            // Duerme hasta lo siguiente que toque (fotograma o bloque de audio).
            let mut wake = MAX_WAIT;
            if let Some(sample) = &next_frame {
                wake = wake.min(
                    pts(sample)
                        .saturating_sub(elapsed + video_lead)
                        .div_f64(clock.speed),
                );
            }
            if !audio_done {
                // Se rellena cuando el audio entregado baja de `AUDIO_REFILL` por
                // delante (se entrega hasta `AUDIO_LEAD`): unos 30 ms de sueño en
                // vez de despertar cada 10 ms con el mismo margen de seguridad.
                wake = wake.min(
                    audio_at
                        .saturating_sub(clock.elapsed() + audio_refill)
                        .div_f64(clock.speed),
                );
            }
            Some(wake)
        }) else {
            break;
        };
        std::thread::sleep(wake.max(Duration::from_millis(1)));
    }
    if let Some(error) = pass.finish() {
        log::warn!("Error leyendo el vídeo: {error}");
    }
    PassEnd::Finished { produced }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playback_speed_clock_keeps_position_when_rate_changes() {
        let origin = Instant::now();
        let mut clock = PlaybackClock::new(origin, 1.0);
        let now = origin + Duration::from_secs(4);
        clock.set_speed(0.5, now);
        assert_eq!(clock.position(now), Duration::from_secs(4));
        assert_eq!(
            clock.position(now + Duration::from_secs(2)),
            Duration::from_secs(5)
        );
        assert_eq!(
            clock.when(Duration::from_secs(5)),
            Some(now + Duration::from_secs(2))
        );
        clock.set_speed(2.0, now + Duration::from_secs(2));
        assert_eq!(
            clock.position(now + Duration::from_secs(3)),
            Duration::from_secs(7)
        );
        assert_eq!(
            clock.when(Duration::from_secs(7)),
            Some(now + Duration::from_secs(3))
        );
    }

    #[test]
    fn playback_speed_resamples_stereo_without_duration_drift() {
        let frames = 12_000;
        let input: Vec<f32> = (0..frames).flat_map(|i| [i as f32, -(i as f32)]).collect();
        for speed in crate::config::VIDEO_PLAYBACK_SPEEDS {
            let speed = f64::from(speed);
            let mut resampler = AudioResampler::default();
            let mut output = Vec::new();
            let mut total = Vec::new();
            for block in input.chunks(514) {
                resampler.process(block, speed, &mut output);
                total.extend_from_slice(&output);
            }
            let expected = (frames as f64 / speed).ceil() as usize;
            assert_eq!(total.len() / CHANNELS, expected);
            assert!(
                total
                    .chunks_exact(CHANNELS)
                    .all(|frame| frame[0] == -frame[1])
            );
            let clock = PlaybackClock::new(Instant::now(), speed);
            let media_duration = Duration::from_secs_f64(frames as f64 / SAMPLE_RATE as f64);
            let wall_duration = clock.when(media_duration).unwrap() - clock.anchor;
            let audio_duration = Duration::from_secs_f64(expected as f64 / SAMPLE_RATE as f64);
            assert!(
                wall_duration.abs_diff(audio_duration)
                    <= Duration::from_secs_f64(1.0 / SAMPLE_RATE as f64)
            );
            if speed == 1.0 {
                assert_eq!(total, input);
            }
        }
        let mut resampler = AudioResampler::default();
        let mut output = Vec::new();
        resampler.process(&[0.0, 10.0, 2.0, 12.0, 4.0, 14.0], 0.5, &mut output);
        assert_eq!(
            output,
            [
                0.0, 10.0, 1.0, 11.0, 2.0, 12.0, 3.0, 13.0, 4.0, 14.0, 4.0, 14.0
            ]
        );
    }
}
