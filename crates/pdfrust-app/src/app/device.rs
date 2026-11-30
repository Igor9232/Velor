//! Recovering from a lost GPU device (Windows TDR, a driver reset or
//! update, sleep and resume): everything made on the old device is dropped,
//! a new device is made on the same instance (the window surface stays and
//! is configured again), the render engine moves to it with the shown
//! document, and the interface's GPU users are made again. The documents,
//! tabs, the view and unsaved changes are untouched: they live on the CPU.
//!
//! If the device cannot be made again, or the engine's renderer keeps
//! failing on new ones, the reader gives up after [`MAX_ATTEMPTS`] with a
//! message instead of trying forever.

use std::time::{Duration, Instant};

use winit::event_loop::ActiveEventLoop;

use super::{configure_surface, App};
use crate::capture::Offscreen;
use crate::l10n::{texts, Text};
use crate::overlay::QuadPainter;

texts! { pub enum T {
    // `{0}`: what the graphics driver said.
    GaveUp = "The graphics card stopped working and could not be started again ({0}). Velor will close. Starting Velor again usually helps.","Grafička kartica prestala je raditi i nije je bilo moguće ponovno pokrenuti ({0}). Velor će se zatvoriti. Ponovno pokretanje Velora obično pomaže.";
    Title = "Velor: graphics card", "Velor: grafička kartica";
} }

#[cfg(test)]
pub fn check_texts() {
    crate::l10n::tests::check_table::<T>();
}

/// Attempts at a new device before giving up.
pub const MAX_ATTEMPTS: u32 = 3;

/// A recovery that held this long resets the count of attempts.
const STABLE: Duration = Duration::from_secs(30);

#[derive(Debug, Default)]
pub struct Recovery {
    /// Attempts since the last stable stretch.
    attempts: u32,
    last: Option<Instant>,
    /// Gave up: nothing is drawn any more.
    pub gave_up: bool,
}

impl Recovery {
    /// Count an attempt; false once there were too many in a row.
    fn attempt(&mut self) -> bool {
        if self.last.is_some_and(|t| t.elapsed() >= STABLE) {
            self.attempts = 0;
        }
        self.last = Some(Instant::now());
        self.attempts += 1;
        self.attempts <= MAX_ATTEMPTS
    }
}

impl App {
    /// Called before each frame: when the engine reports its device lost
    /// (or its renderer failed), make everything again on a new device.
    /// Returns whether the frame may go on.
    pub(super) fn device_check(&mut self, event_loop: &ActiveEventLoop) -> bool {
        if self.device.gave_up {
            return false;
        }
        let Some(g) = &self.gfx else { return false };
        let Some(reason) = g.engine.device_lost() else { return true };
        log::warn!("GPU: {reason}; making the device again");
        if !self.device.attempt() {
            self.device_give_up(&reason, event_loop);
            return false;
        }
        if let Err(e) = self.device_recreate() {
            log::error!("GPU: the device could not be made again: {e}");
            // Tried again on the next frame (until the attempts run out).
            if let Some(g) = &self.gfx {
                g.window.request_redraw();
            }
            return false;
        }
        true
    }

    fn device_recreate(&mut self) -> Result<(), String> {
        let ctx = self.egui_ctx.clone();
        let Some(g) = self.gfx.as_mut() else { return Ok(()) };
        // 1. What belongs to the old device goes (the egui renderer is
        //    replaced below; its old textures go with it).
        self.prepress.gpu_lost();
        g.offscreen = None;
        g.quads = None;
        self.pending_free.clear();
        self.egui_frame = None;
        // 2. A new device on the same instance; the surface is configured
        //    with it.
        let gpu = g.gpu.recreate(Some(&g.surface)).map_err(|e| e.to_string())?;
        g.gpu = gpu;
        configure_surface(g);
        // 3. The engine moves over with the shown document and its edits.
        g.engine.rebuild(&g.gpu);
        // 4. The interface's own GPU users.
        let format = g.config.format;
        g.egui_renderer = egui_wgpu::Renderer::new(&g.gpu.device, format, egui_wgpu::RendererOptions::default());
        // egui sends only changes of its font atlas: the new renderer gets
        // all of it now (partial updates of it follow as usual).
        let atlas = ctx.fonts(|f| f.image());
        let options = ctx.tex_manager().read().meta(egui::TextureId::default()).map(|m| m.options).unwrap_or_default();
        g.egui_renderer.update_texture(&g.gpu.device, &g.gpu.queue, egui::TextureId::default(), &egui::epaint::ImageDelta::full(atlas, options));
        if !self.args.egui_every_frame {
            g.quads = QuadPainter::new(&g.gpu.device, format);
        }
        self.ui.set_paint_scrollbar(g.quads.is_none());
        if let Some(s) = &self.screenshot {
            g.offscreen = Some(Offscreen::new(&g.gpu.device, s.size.0, s.size.1, format));
        }
        let info = g.gpu.adapter.get_info();
        g.adapter_name = format!("{} ({:?})", info.name, info.backend);
        crate::install::about::set_gpu(&info);
        self.printing.set_gpu(&g.gpu);
        g.window.request_redraw();
        // Thumbnails were textures of the old renderer: made again from the
        // previews; stored previews are seeded again (`install_capture`
        // starts the disk cache's requests afresh).
        self.thumbs.clear();
        self.install_capture();
        self.ui_cache.invalidate();
        log::info!("GPU: recovered on {}", self.gfx.as_ref().map_or("", |g| g.adapter_name.as_str()));
        Ok(())
    }

    fn device_give_up(&mut self, reason: &str, event_loop: &ActiveEventLoop) {
        self.device.gave_up = true;
        log::error!("GPU: giving up after {MAX_ATTEMPTS} attempts ({reason})");
        if self.screenshot.is_none() && self.bench.is_none() {
            let _ = rfd::MessageDialog::new()
                .set_level(rfd::MessageLevel::Error)
                .set_title(T::Title.get())
                .set_description(T::GaveUp.fill(&[&reason]))
                .set_buttons(rfd::MessageButtons::Ok)
                .show();
        }
        self.remember_position();
        self.exit_code = 1;
        self.exiting = true;
        event_loop.exit();
    }
}
