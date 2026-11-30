//! The engine where there is no recognizer (every platform but Windows).
//! Compiled everywhere so that it is checked on Windows too.
#![cfg_attr(windows, allow(dead_code))]

use crate::engine::{CancelToken, LanguageInfo, RawResult};
use crate::error::{OcrError, Result};
use crate::image::GrayImage;

pub(crate) struct Worker(());

impl Worker {
    pub(crate) fn start() -> Result<Self> {
        Err(OcrError::Unsupported)
    }

    pub(crate) fn max_dim(&self) -> u32 {
        0
    }

    pub(crate) fn languages(&self) -> Result<Vec<LanguageInfo>> {
        Err(OcrError::Unsupported)
    }

    pub(crate) fn profile_languages(&self) -> Result<Vec<String>> {
        Err(OcrError::Unsupported)
    }

    pub(crate) fn recognize(&self, _tag: &str, _image: GrayImage, _cancel: &CancelToken) -> Result<RawResult> {
        Err(OcrError::Unsupported)
    }
}
