//! Read aloud: the text of the pages from the current one on, in reading
//! order (the structure tree's order for tagged documents, else the text
//! extraction's), spoken by the speech synthesizer of Windows (SAPI 5,
//! `ISpVoice`, which plays the audio itself) on a thread of its own.
//!
//! Ctrl+Shift+B starts at the page in view, Ctrl+Shift+E (or Esc while it
//! speaks) stops. The thread is started on first use; a page's text is
//! made only when its turn comes, and capped at [`MAX_CHARS`].

// Without the `a11y` feature only the keyboard and High Contrast parts are used.
#![cfg_attr(not(feature = "a11y"), allow(dead_code, unused_imports))]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

use pdfrust_scene::Document;

/// Characters read of one page.
pub const MAX_CHARS: usize = 20_000;

/// Shortcuts (also in the shortcut list).
pub const KEY_READ: char = 'b';
pub const KEY_STOP: char = 'e';

enum Cmd {
    Read { doc: Arc<Document>, from: usize, count: usize },
    Stop,
}

/// The speaking thread, started on first use.
#[derive(Default)]
pub struct Speech {
    tx: Option<Sender<Cmd>>,
    speaking: Arc<AtomicBool>,
    /// The page being read (while speaking).
    page: Arc<AtomicUsize>,
    failed: bool,
}

/// The text of `page` to read: reading order where the document has a
/// structure tree, else the extracted text (lines joined).
pub fn page_text(doc: &Document, page: usize) -> String {
    let text = match doc.reading_order_text(page) {
        Ok(Some(t)) if !t.trim().is_empty() => t,
        _ => doc.page_text(page).map(|t| t.text()).unwrap_or_default(),
    };
    clean(&text)
}

/// One run of speakable text: lines joined (a word broken at a line end
/// joined again), whitespace collapsed, at most [`MAX_CHARS`].
pub fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len().min(MAX_CHARS));
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        // A word broken at the end of the line above goes on here.
        let mut glued = out.ends_with('-') && line.starts_with(|c: char| c.is_lowercase());
        if glued {
            out.pop();
        }
        for w in line.split_whitespace() {
            if !out.is_empty() && !glued {
                out.push(' ');
            }
            glued = false;
            out.push_str(w);
        }
        if out.chars().count() >= MAX_CHARS {
            return out.chars().take(MAX_CHARS).collect();
        }
    }
    out
}

impl Speech {
    pub fn is_speaking(&self) -> bool {
        self.speaking.load(Ordering::Relaxed)
    }

    /// Read `doc` aloud from `from` to its last page.
    pub fn read(&mut self, doc: Arc<Document>, from: usize, count: usize) {
        if !self.ensure_thread() {
            return;
        }
        if let Some(tx) = &self.tx {
            let _ = tx.send(Cmd::Read { doc, from, count });
        }
    }

    pub fn stop(&mut self) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Cmd::Stop);
        }
    }

    fn ensure_thread(&mut self) -> bool {
        if self.tx.is_some() {
            return true;
        }
        if self.failed {
            return false;
        }
        let (tx, rx) = mpsc::channel();
        let (speaking, page) = (self.speaking.clone(), self.page.clone());
        match std::thread::Builder::new().name("pdfrust-speech".into()).spawn(move || run(rx, speaking, page)) {
            Ok(_) => {
                self.tx = Some(tx);
                true
            }
            Err(e) => {
                log::warn!("read aloud is unavailable: {e}");
                self.failed = true;
                false
            }
        }
    }
}

#[cfg(all(windows, feature = "a11y"))]
fn run(rx: Receiver<Cmd>, speaking: Arc<AtomicBool>, at: Arc<AtomicUsize>) {
    use windows::core::PCWSTR;
    use windows::Win32::Media::Speech::{ISpVoice, SpVoice, SPF_ASYNC, SPF_IS_NOT_XML, SPF_PURGEBEFORESPEAK, SPRS_DONE, SPVOICESTATUS};
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};

    // SAFETY: COM on this thread, which owns the voice for its whole life.
    let voice: ISpVoice = unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        match CoCreateInstance(&SpVoice, None, CLSCTX_ALL) {
            Ok(v) => v,
            Err(e) => {
                log::warn!("read aloud: no speech synthesizer: {e}");
                return;
            }
        }
    };
    let purge = |v: &ISpVoice| unsafe {
        // An empty text with "purge" stops what is being said.
        let _ = v.Speak(PCWSTR::null(), SPF_PURGEBEFORESPEAK.0 as u32, None);
    };
    let mut next: Option<Cmd> = None;
    loop {
        let cmd = match next.take() {
            Some(c) => c,
            None => match rx.recv() {
                Ok(c) => c,
                Err(_) => return,
            },
        };
        let Cmd::Read { doc, from, count } = cmd else {
            purge(&voice);
            speaking.store(false, Ordering::Relaxed);
            continue;
        };
        speaking.store(true, Ordering::Relaxed);
        'pages: for page in from..count {
            at.store(page, Ordering::Relaxed);
            let text = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| page_text(&doc, page))).unwrap_or_default();
            if text.is_empty() {
                continue;
            }
            let wide: Vec<u16> = text.encode_utf16().chain([0]).collect();
            // SAFETY: a NUL-terminated wide string that outlives the call
            // (the voice copies it when speaking asynchronously).
            if let Err(e) = unsafe { voice.Speak(PCWSTR(wide.as_ptr()), (SPF_ASYNC.0 | SPF_PURGEBEFORESPEAK.0 | SPF_IS_NOT_XML.0) as u32, None) } {
                log::warn!("read aloud: {e}");
                break;
            }
            loop {
                // SAFETY: plain calls on the voice of this thread.
                let _ = unsafe { voice.WaitUntilDone(150) };
                let mut status = SPVOICESTATUS::default();
                let done = unsafe { voice.GetStatus(&mut status, std::ptr::null_mut()) }.is_ok() && status.dwRunningState & SPRS_DONE.0 as u32 != 0;
                if let Ok(c) = rx.try_recv() {
                    purge(&voice);
                    next = Some(c);
                    break 'pages;
                }
                if done {
                    break;
                }
            }
        }
        speaking.store(false, Ordering::Relaxed);
    }
}

#[cfg(not(all(windows, feature = "a11y")))]
fn run(rx: Receiver<Cmd>, speaking: Arc<AtomicBool>, _at: Arc<AtomicUsize>) {
    log::info!("read aloud needs Windows");
    while rx.recv().is_ok() {
        speaking.store(false, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_joined_into_one_run() {
        assert_eq!(clean("Hello\n  world.\nA hyphen-\nated word.\n\n"), "Hello world. A hyphenated word.");
        assert_eq!(clean(""), "");
        let long = "x ".repeat(MAX_CHARS);
        assert_eq!(clean(&long).chars().count(), MAX_CHARS);
    }
}
