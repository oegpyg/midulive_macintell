use super::capture::FrameSlot;
use super::sys::{BufferPool, ColorMatrix};
use crate::config::BrowserSource;
use dispatch2::{DispatchQoS, DispatchQueue, GlobalQueueIdentifier};
use objc2_core_video::kCVPixelFormatType_32BGRA;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

pub struct CefCapture {
    id: u64,
    alive: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
}

impl CefCapture {
    pub fn start(source: &BrowserSource, slot: Arc<FrameSlot>, active: Arc<AtomicBool>) -> Self {
        let width = source.width.clamp(16, 4096);
        let height = source.height.clamp(16, 4096);
        let Some(pool) =
            BufferPool::new(width, height, kCVPixelFormatType_32BGRA, ColorMatrix::Bt709)
                .map(Arc::new)
        else {
            log::error!("No se pudo crear el pool de frames de la fuente CEF");
            return Self {
                id: 0,
                alive: Arc::new(AtomicBool::new(false)),
                stop: Arc::new(AtomicBool::new(true)),
            };
        };
        let alive = Arc::new(AtomicBool::new(true));
        let callback_alive = alive.clone();
        let frame = Arc::new(move |bytes: Vec<u8>| {
            if !callback_alive.load(Ordering::Acquire) {
                return;
            }
            let worker_alive = callback_alive.clone();
            let pool = pool.clone();
            let slot = slot.clone();
            DispatchQueue::global_queue(GlobalQueueIdentifier::QualityOfService(
                DispatchQoS::UserInitiated,
            ))
            .exec_async(move || {
                if !worker_alive.load(Ordering::Acquire) {
                    return;
                }
                let expected = width as usize * height as usize * 4;
                if bytes.len() != expected {
                    log::warn!("CEF entregó un frame con tamaño inesperado");
                    return;
                }
                let Some(mut buffer) = pool.next_mut() else {
                    log::warn!("No hay memoria disponible para la fuente CEF");
                    return;
                };
                let Some(mut lock) = buffer.lock() else {
                    log::warn!("No se pudo bloquear el frame de la fuente CEF");
                    return;
                };
                let Some(plane) = lock.plane_mut(0) else {
                    log::warn!("No se pudo acceder al frame de la fuente CEF");
                    return;
                };
                let row_bytes = width as usize * 4;
                if plane.stride < row_bytes || plane.height != height as usize {
                    log::warn!("CEF y CoreVideo entregaron dimensiones incompatibles");
                    return;
                }
                for y in 0..height as usize {
                    let src = y * row_bytes;
                    let dst = y * plane.stride;
                    plane.data[dst..dst + row_bytes].copy_from_slice(&bytes[src..src + row_bytes]);
                }
                drop(plane);
                drop(lock);
                if worker_alive.load(Ordering::Acquire) {
                    slot.publish(buffer.into_shared());
                }
            });
        });
        let Some(url) = source.resolved_url() else {
            log::warn!("URL vacía en una fuente CEF");
            return Self {
                id: 0,
                alive,
                stop: Arc::new(AtomicBool::new(true)),
            };
        };
        let id = platform::cef::open(url, width, height, source.fps, source.css.clone(), frame);
        platform::cef::set_hidden(id, !active.load(Ordering::Relaxed));
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let thread_active = active.clone();
        let thread_alive = alive.clone();
        if let Err(error) = std::thread::Builder::new()
            .name("padel-cef-visibility".into())
            .spawn(move || {
                let mut hidden = !thread_active.load(Ordering::Relaxed);
                while !thread_stop.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(100));
                    let now_hidden = !thread_active.load(Ordering::Relaxed);
                    if hidden != now_hidden && thread_alive.load(Ordering::Acquire) {
                        hidden = now_hidden;
                        platform::cef::set_hidden(id, hidden);
                    }
                }
            })
        {
            log::warn!("No se pudo supervisar la visibilidad de la fuente CEF: {error}");
        }
        Self { id, alive, stop }
    }
}

impl Drop for CefCapture {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release);
        self.stop.store(true, Ordering::Release);
        if self.id != 0 {
            platform::cef::close(self.id);
        }
    }
}
