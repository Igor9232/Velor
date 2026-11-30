//! `Windows.Media.Ocr` through WinRT, on a thread of its own.
//!
//! The thread joins the multithreaded apartment (`RoInitialize`), so the
//! engine's asynchronous operations complete on the system's thread pool
//! and are waited for with a channel; no message pump is needed. Engines
//! are created once per language and kept for the thread's life.

use std::collections::HashMap;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Mutex;
use std::time::Duration;

use windows::core::HSTRING;
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;
use windows::System::UserProfile::GlobalizationPreferences;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};
use windows_future::IAsyncOperation;

use crate::engine::{CancelToken, LanguageInfo, RawResult};
use crate::error::{OcrError, Result};
use crate::image::GrayImage;

type Reply<T> = mpsc::Sender<Result<T>>;

enum Job {
    Languages(Reply<Vec<LanguageInfo>>),
    Profile(Reply<Vec<String>>),
    Recognize { tag: String, image: GrayImage, cancel: CancelToken, reply: Reply<RawResult> },
}

pub(crate) struct Worker {
    jobs: Mutex<Option<mpsc::Sender<Job>>>,
    thread: Option<std::thread::JoinHandle<()>>,
    max_dim: u32,
}

impl Drop for Worker {
    /// End the thread and wait for it, so its WinRT objects are released
    /// before the process may exit.
    fn drop(&mut self) {
        self.jobs.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn err(e: windows::core::Error) -> OcrError {
    OcrError::Engine(format!("{} ({:#010x})", e.message(), e.code().0))
}

impl Worker {
    pub(crate) fn start() -> Result<Self> {
        let (tx, rx) = mpsc::channel::<Job>();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<u32>>();
        let thread = std::thread::Builder::new()
            .name("pdfrust-ocr".into())
            .spawn(move || {
                // SAFETY: called once on this thread before any WinRT use.
                // Never balanced by `RoUninitialize`: the `windows` crate
                // caches activation factories process-wide, and they must
                // stay valid for the next engine (its own thread); the
                // multithreaded apartment simply stays up for the process.
                if let Err(e) = unsafe { RoInitialize(RO_INIT_MULTITHREADED) } {
                    let _ = ready_tx.send(Err(err(e)));
                    return;
                }
                let max = OcrEngine::MaxImageDimension().map_err(|e| {
                    log::warn!("Windows OCR is not available: {}", e.message());
                    OcrError::Unsupported
                });
                let ok = max.is_ok();
                let _ = ready_tx.send(max);
                if ok {
                    serve(rx);
                }
            })?;
        let max_dim = ready_rx.recv().map_err(|_| OcrError::Engine("the OCR thread ended".into()))??;
        Ok(Self { jobs: Mutex::new(Some(tx)), thread: Some(thread), max_dim })
    }

    pub(crate) fn max_dim(&self) -> u32 {
        self.max_dim
    }

    fn call<T>(&self, job: impl FnOnce(Reply<T>) -> Job) -> Result<T> {
        let (tx, rx) = mpsc::channel();
        self.jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .ok_or_else(|| OcrError::Engine("the OCR thread ended".into()))?
            .send(job(tx))
            .map_err(|_| OcrError::Engine("the OCR thread ended".into()))?;
        rx.recv().map_err(|_| OcrError::Engine("the OCR thread ended".into()))?
    }

    pub(crate) fn languages(&self) -> Result<Vec<LanguageInfo>> {
        self.call(Job::Languages)
    }

    pub(crate) fn profile_languages(&self) -> Result<Vec<String>> {
        self.call(Job::Profile)
    }

    pub(crate) fn recognize(&self, tag: &str, image: GrayImage, cancel: &CancelToken) -> Result<RawResult> {
        let tag = tag.to_string();
        let cancel = cancel.clone();
        self.call(move |reply| Job::Recognize { tag, image, cancel, reply })
    }
}

/// The worker loop: until the `Worker` (its sender) is dropped.
fn serve(rx: mpsc::Receiver<Job>) {
    let mut engines: HashMap<String, OcrEngine> = HashMap::new();
    // Whether Gray8 bitmaps were refused once (then BGRA8 is used).
    let mut bgra = false;
    while let Ok(job) = rx.recv() {
        match job {
            Job::Languages(reply) => {
                let _ = reply.send(languages());
            }
            Job::Profile(reply) => {
                let _ = reply.send(profile());
            }
            Job::Recognize { tag, image, cancel, reply } => {
                let r = engine_for(&mut engines, &tag).and_then(|e| {
                    if !bgra {
                        match recognize(e, &image, false, &cancel) {
                            Err(OcrError::Engine(m)) => {
                                log::debug!("OCR with a Gray8 bitmap failed ({m}); using BGRA8");
                                bgra = true;
                            }
                            other => return other,
                        }
                    }
                    recognize(e, &image, true, &cancel)
                });
                let _ = reply.send(r);
            }
        }
    }
}

fn languages() -> Result<Vec<LanguageInfo>> {
    let list = OcrEngine::AvailableRecognizerLanguages().map_err(err)?;
    let mut out = Vec::new();
    for i in 0..list.Size().map_err(err)? {
        let l = list.GetAt(i).map_err(err)?;
        let tag = l.LanguageTag().map_err(err)?.to_string_lossy();
        let name = l.DisplayName().map(|n| n.to_string_lossy()).unwrap_or_else(|_| tag.clone());
        out.push(LanguageInfo { tag, name });
    }
    Ok(out)
}

fn profile() -> Result<Vec<String>> {
    let list = GlobalizationPreferences::Languages().map_err(err)?;
    let mut out = Vec::new();
    for i in 0..list.Size().map_err(err)? {
        out.push(list.GetAt(i).map_err(err)?.to_string_lossy());
    }
    Ok(out)
}

fn engine_for<'a>(engines: &'a mut HashMap<String, OcrEngine>, tag: &str) -> Result<&'a OcrEngine> {
    if !engines.contains_key(tag) {
        let lang = Language::CreateLanguage(&HSTRING::from(tag)).map_err(err)?;
        if !OcrEngine::IsLanguageSupported(&lang).map_err(err)? {
            let available = languages().map(|l| l.into_iter().map(|l| l.tag).collect::<Vec<_>>().join(", ")).unwrap_or_default();
            return Err(OcrError::LanguageNotInstalled { tag: tag.to_string(), available });
        }
        let engine = OcrEngine::TryCreateFromLanguage(&lang).map_err(err)?;
        engines.insert(tag.to_string(), engine);
    }
    Ok(&engines[tag])
}

/// The bitmap as a `SoftwareBitmap` (Gray8, or BGRA8 with opaque alpha).
fn bitmap(image: &GrayImage, bgra: bool) -> Result<SoftwareBitmap> {
    let writer = DataWriter::new().map_err(err)?;
    let format = if bgra {
        let mut data = Vec::with_capacity(image.data.len() * 4);
        for &g in &image.data {
            data.extend_from_slice(&[g, g, g, 255]);
        }
        writer.WriteBytes(&data).map_err(err)?;
        BitmapPixelFormat::Bgra8
    } else {
        writer.WriteBytes(&image.data).map_err(err)?;
        BitmapPixelFormat::Gray8
    };
    let buffer = writer.DetachBuffer().map_err(err)?;
    SoftwareBitmap::CreateCopyFromBuffer(&buffer, format, image.width as i32, image.height as i32).map_err(err)
}

fn recognize(engine: &OcrEngine, image: &GrayImage, bgra: bool, cancel: &CancelToken) -> Result<RawResult> {
    cancel.check()?;
    let bmp = bitmap(image, bgra)?;
    let op = engine.RecognizeAsync(&bmp).map_err(err)?;
    let result = wait(&op, cancel)?;
    let _ = bmp.Close();
    let mut lines = Vec::new();
    let list = result.Lines().map_err(err)?;
    for i in 0..list.Size().map_err(err)? {
        let line = list.GetAt(i).map_err(err)?;
        let words = line.Words().map_err(err)?;
        let mut out = Vec::new();
        for j in 0..words.Size().map_err(err)? {
            let w = words.GetAt(j).map_err(err)?;
            let text = w.Text().map_err(err)?.to_string_lossy();
            let r = w.BoundingRect().map_err(err)?;
            out.push((text, [r.X, r.Y, r.X + r.Width, r.Y + r.Height]));
        }
        lines.push(out);
    }
    // Null (an error here) when nothing was recognized.
    let angle = result.TextAngle().ok().and_then(|a| a.Value().ok());
    Ok(RawResult { lines, angle })
}

/// Wait for `op`, cancelling it when `cancel` is set.
fn wait<T: windows::core::RuntimeType + Send + 'static>(op: &IAsyncOperation<T>, cancel: &CancelToken) -> Result<T> {
    let (tx, rx) = mpsc::channel();
    op.when(move |r| {
        let _ = tx.send(r);
    })
    .map_err(err)?;
    let mut cancelled = false;
    loop {
        match rx.recv_timeout(Duration::from_millis(25)) {
            Ok(r) => {
                return match r {
                    _ if cancelled => Err(OcrError::Cancelled),
                    Ok(v) => Ok(v),
                    Err(e) => Err(err(e)),
                };
            }
            Err(RecvTimeoutError::Timeout) => {
                if !cancelled && cancel.is_cancelled() {
                    cancelled = true;
                    let _ = op.Cancel();
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                return Err(if cancelled { OcrError::Cancelled } else { OcrError::Engine("the recognition was dropped".into()) });
            }
        }
    }
}
