//! First pages of recent documents for the start screen, taken from the
//! previews already on disk (`previews.rs`). Nothing is rendered or stored
//! here: a document without a stored preview has no cover. Files are read on
//! a thread of their own, since a document may be on a slow network drive.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex, OnceLock};

use egui::{TextureHandle, TextureOptions};

/// Longer side of a cover, pixels.
const SIDE: usize = 440;

type Wake = Arc<dyn Fn() + Send + Sync>;
static WAKE: OnceLock<Wake> = OnceLock::new();

/// How a cover that was read gets the interface drawn again (set once).
pub fn set_wake(wake: Wake) {
    let _ = WAKE.set(wake);
}

/// The covers of the start screen shown now. Kept in egui's memory, dropped
/// when a document opens, so they take no memory while reading.
#[derive(Clone)]
struct Shelf {
    /// `None`: asked for, or there is none.
    covers: Arc<Mutex<HashMap<PathBuf, Option<TextureHandle>>>>,
    jobs: mpsc::Sender<(PathBuf, usize)>,
}

fn id() -> egui::Id {
    egui::Id::unique("recent-covers")
}

/// The cover of a recent document, once it has been read.
pub fn get(ctx: &egui::Context, path: &Path, page: usize) -> Option<TextureHandle> {
    let shelf = match ctx.data(|d| d.get_temp::<Shelf>(id())) {
        Some(s) => s,
        None => {
            let s = start(ctx)?;
            ctx.data_mut(|d| d.insert_temp(id(), s.clone()));
            s
        }
    };
    let mut covers = shelf.covers.lock().ok()?;
    if let Some(c) = covers.get(path) {
        return c.clone();
    }
    covers.insert(path.to_owned(), None);
    let _ = shelf.jobs.send((path.to_owned(), page));
    None
}

/// Drop the covers (a document is shown).
pub fn release(ctx: &egui::Context) {
    ctx.data_mut(|d| d.remove::<Shelf>(id()));
}

fn start(ctx: &egui::Context) -> Option<Shelf> {
    let dir = crate::previews::cache_dir(!crate::settings::get().keep_previews)?;
    let covers: Arc<Mutex<HashMap<PathBuf, Option<TextureHandle>>>> = Arc::default();
    let (jobs, queue) = mpsc::channel::<(PathBuf, usize)>();
    // Weak: the thread must not keep the covers of a closed start screen.
    let (out, ctx) = (Arc::downgrade(&covers), ctx.clone());
    std::thread::Builder::new()
        .name("pdfrust-covers".into())
        .spawn(move || {
            for (path, page) in queue {
                let Some(image) = read(&dir, &path, page) else { continue };
                let Some(out) = out.upgrade() else { return };
                let texture = ctx.load_texture("cover", image, TextureOptions::LINEAR);
                if let Ok(mut covers) = out.lock() {
                    covers.insert(path, Some(texture));
                }
                if let Some(wake) = WAKE.get() {
                    wake();
                }
            }
        })
        .map_err(|e| log::warn!("no covers: {e}"))
        .ok()?;
    Some(Shelf { covers, jobs })
}

/// The first page, or else the page the document was left on.
fn read(dir: &Path, path: &Path, page: usize) -> Option<egui::ColorImage> {
    let size = pdfrust_core::EngineConfig::default().preview_size;
    let png = [0, page as u32].into_iter().find_map(|p| crate::previews::stored_page(dir, path, p, size))?;
    let image = crate::motion::decode_png(&png)?;
    let [w, h] = image.size;
    let (w, h, rgba) = crate::thumbs::downscale(w, h, image.as_raw(), SIDE);
    Some(egui::ColorImage::from_rgba_premultiplied([w, h], &rgba))
}
