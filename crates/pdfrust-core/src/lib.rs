//! Shared contracts between the PDF side (`pdfrust-scene`), the GPU side
//! (`pdfrust-render`) and the application shell (`pdfrust-app`).
//!
//! This crate is the boundary: the render engine knows nothing about PDF, the
//! scene crate knows nothing about wgpu surfaces. Keep it small and stable.
//!
//! Coordinate spaces used throughout the project:
//!
//! * **page space** – PDF points (1/72 inch), origin at the top-left corner of
//!   the visible page box (crop box, after page rotation), y pointing down.
//! * **document space** – points, all pages laid out by [`DocLayout`]; y down.
//! * **screen space** – physical device pixels of the viewport, origin top-left.

pub use vello;
pub use vello::kurbo;
pub use vello::peniko;
pub use vello::wgpu;

mod config;
mod layout;
mod rotate;
mod source;
mod view;

pub use config::EngineConfig;
pub use layout::DocLayout;
pub use rotate::{RotatedSource, Rotation};
pub use source::{CostGrid, PageContent, PageSource, Preflight, SourceError};
pub use view::ViewState;
