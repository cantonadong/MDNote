//! Image loading for the Blitz view: a single background thread reads local files (and inline
//! `data:` images) so disk I/O never blocks the UI, then wakes the Slint loop to repaint.
//!
//! Path rules mirror `resolveImageSource` / `ImageDataURL` in image_assets.go.

use base64::Engine;
use blitz_traits::net::{Bytes, NetHandler, NetProvider, Request};
use blitz_traits::shell::ShellProvider;
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
};

/// URL scheme carrying a note's raw image `src` unchanged (percent-encoded), so resolution
/// follows the old app's rules instead of URL resolution against a base.
pub const SCHEME: &str = "mdnote-image";

const IMAGE_EXTS: &[&str] = &[
    "apng", "avif", "bmp", "gif", "jpg", "jpeg", "png", "svg", "webp",
];

pub fn image_url(raw: &str) -> String {
    if raw.trim().to_ascii_lowercase().starts_with("data:") {
        return raw.trim().to_string();
    }
    if let Some(url) = url::Url::parse(raw.trim()).ok().filter(|u| ["http", "https"].contains(&u.scheme())) {
        return url.into();
    }
    format!(
        "{SCHEME}:{}",
        percent_encoding::utf8_percent_encode(raw, percent_encoding::NON_ALPHANUMERIC)
    )
}

/// `resolveImageSource`: managed `Images/` or legacy `Pic/` assets map into the current
/// workspace's Images folder; everything else is an absolute (or process-relative) path.
pub fn resolve(raw: &str, images_dir: Option<&Path>) -> Option<PathBuf> {
    let mut trimmed = raw.trim().to_string();
    if trimmed.to_ascii_lowercase().starts_with("file://") {
        let url = url::Url::parse(&trimmed).ok()?;
        trimmed = percent_encoding::percent_decode_str(url.path())
            .decode_utf8_lossy()
            .into_owned();
        let bytes = trimmed.as_bytes();
        if bytes.len() >= 3 && bytes[0] == b'/' && bytes[2] == b':' {
            trimmed.remove(0);
        }
    }
    let normalized = trimmed.replace('\\', "/");
    let parts: Vec<&str> = normalized.split('/').collect();
    if parts.len() >= 2 {
        let (parent, name) = (parts[parts.len() - 2], parts[parts.len() - 1]);
        let managed = parent.eq_ignore_ascii_case("Images") || parent.eq_ignore_ascii_case("Pic");
        if managed && !name.is_empty() && name != "." && name != ".." {
            if let Some(dir) = images_dir {
                let local = dir.join(name);
                if local.is_file() || !Path::new(&trimmed).is_absolute() {
                    return Some(local);
                }
            }
        }
    }
    std::path::absolute(&trimmed).ok()
}

fn decode_data_url(url: &str) -> Option<Vec<u8>> {
    let (meta, payload) = url.split_once(',')?;
    if meta.ends_with(";base64") {
        base64::engine::general_purpose::STANDARD
            .decode(payload.trim())
            .ok()
    } else {
        Some(percent_encoding::percent_decode_str(payload).collect())
    }
}

struct Job {
    url: String,
    handler: Box<dyn NetHandler>,
}

pub struct ImageLoader {
    jobs: Mutex<mpsc::Sender<Job>>,
    /// Normalized request URLs that could not be loaded; the UI marks those figures invalid.
    pub failed: Arc<Mutex<Vec<String>>>,
    /// URLs whose bytes reached Blitz; checked once for a decoded image.
    pub delivered: Arc<Mutex<Vec<String>>>,
    shell: Arc<RedrawShell>,
}

impl ImageLoader {
    pub fn new(images_dir: Option<PathBuf>, shell: Arc<RedrawShell>) -> Arc<Self> {
        let (tx, rx) = mpsc::channel::<Job>();
        let failed = Arc::new(Mutex::new(Vec::new()));
        let failures = failed.clone();
        let delivered = Arc::new(Mutex::new(Vec::new()));
        let delivered_urls = delivered.clone();
        let waker = shell.clone();
        // Exits when the loader (and its sender) is dropped with the document.
        std::thread::Builder::new()
            .name("mdnote-images".into())
            .spawn(move || {
                for job in rx {
                    let bytes = if job.url.starts_with("data:") {
                        let data = decode_data_url(&job.url);
                        if data.is_none() {
                            failures.lock().unwrap().push(job.url.clone());
                            shell.request_redraw();
                        }
                        data
                    } else {
                        let raw = job
                            .url
                            .strip_prefix(SCHEME)
                            .and_then(|s| s.strip_prefix(':'))
                            .map(|s| {
                                percent_encoding::percent_decode_str(s)
                                    .decode_utf8_lossy()
                                    .into_owned()
                            })
                            .unwrap_or_default();
                        let path = resolve(&raw, images_dir.as_deref()).filter(|p| {
                            p.extension()
                                .and_then(|e| e.to_str())
                                .is_some_and(|e| IMAGE_EXTS.contains(&e.to_ascii_lowercase().as_str()))
                        });
                        let data = path.and_then(|p| std::fs::read(p).ok());
                        if data.is_none() {
                            failures.lock().unwrap().push(job.url.clone());
                            shell.request_redraw();
                        }
                        data
                    };
                    if let Some(bytes) = bytes {
                        // Blitz decodes inside `bytes` (on this thread); the UI checks afterwards
                        // whether it produced an image, to catch corrupt bodies.
                        job.handler.bytes(job.url.clone(), Bytes::from(bytes));
                        delivered_urls.lock().unwrap().push(job.url);
                        shell.request_redraw();
                    }
                }
            })
            .expect("spawn image loader thread");
        Arc::new(Self {
            jobs: Mutex::new(tx),
            failed,
            delivered,
            shell: waker,
        })
    }

    /// Pictures on the web come at their own pace, a few at a time, and hold up no others.
    fn fetch_remote(&self, url: String, handler: Box<dyn NetHandler>) {
        static WAITING: Mutex<Vec<Remote>> = Mutex::new(Vec::new());
        static WORKERS: Mutex<usize> = Mutex::new(0);
        struct Remote(String, Box<dyn NetHandler>, Arc<Mutex<Vec<String>>>, Arc<Mutex<Vec<String>>>, Arc<RedrawShell>);
        WAITING.lock().unwrap().push(Remote(url, handler, self.failed.clone(), self.delivered.clone(), self.shell.clone()));
        let mut workers = WORKERS.lock().unwrap();
        if *workers >= 4 {
            return;
        }
        *workers += 1;
        std::thread::spawn(|| {
            loop {
                let next = {
                    // Both locks, so that nothing is added when this worker has just given up.
                    let mut workers = WORKERS.lock().unwrap();
                    let next = WAITING.lock().unwrap().pop();
                    if next.is_none() {
                        *workers -= 1;
                    }
                    next
                };
                let Some(Remote(url, handler, failed, delivered, shell)) = next else { return };
                match mdnote_core::images::fetch_image(&url) {
                    Ok(bytes) => {
                        handler.bytes(url.clone(), Bytes::from(bytes));
                        delivered.lock().unwrap().push(url);
                    }
                    Err(_) => failed.lock().unwrap().push(url),
                }
                shell.request_redraw();
            }
        });
    }
}

impl NetProvider for ImageLoader {
    fn fetch(&self, _doc_id: usize, request: Request, handler: Box<dyn NetHandler>) {
        let url = request.url.to_string();
        // Tests have no pictures and learn so at once: what they compare must not depend on when.
        if cfg!(test) {
            return self.failed.lock().unwrap().push(url);
        }
        if url.starts_with("http://") || url.starts_with("https://") {
            self.fetch_remote(url, handler);
        } else if url.starts_with(SCHEME) || url.starts_with("data:") {
            let _ = self.jobs.lock().unwrap().send(Job { url, handler });
        }
    }
}

thread_local! {
    static REDRAW: RefCell<Option<Box<dyn Fn()>>> = const { RefCell::new(None) };
}

/// Routes the loader thread's redraw requests to the Slint event loop, coalescing bursts into
/// one. Requests on the UI thread come from changes the app makes itself and repaints anyway.
#[derive(Default)]
pub struct RedrawShell {
    pending: Arc<AtomicBool>,
}

impl RedrawShell {
    /// Must be called on the Slint UI thread.
    pub fn set_handler(handler: impl Fn() + 'static) {
        REDRAW.with(|slot| *slot.borrow_mut() = Some(Box::new(handler)));
    }
}

impl ShellProvider for RedrawShell {
    fn request_redraw(&self) {
        if REDRAW.with(|slot| slot.borrow().is_some()) {
            return;
        }
        if self.pending.swap(true, Ordering::AcqRel) {
            return;
        }
        let pending = self.pending.clone();
        let _ = slint::invoke_from_event_loop(move || {
            pending.store(false, Ordering::Release);
            REDRAW.with(|slot| {
                if let Some(handler) = slot.borrow().as_ref() {
                    handler();
                }
            });
        });
    }
}
