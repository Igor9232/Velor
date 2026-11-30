/// What can go wrong while recognizing text or writing it into a PDF.
#[derive(Debug, thiserror::Error)]
pub enum OcrError {
    /// Not on Windows (or a Windows without `Windows.Media.Ocr`).
    #[error("OCR is not available on this platform")]
    Unsupported,
    /// No OCR language pack is installed.
    #[error("no OCR language is installed (add a language with its OCR feature in Settings > Time & language > Language)")]
    NoLanguage,
    /// The requested language has no OCR pack installed.
    #[error("the OCR language {tag} is not installed (installed: {available})")]
    LanguageNotInstalled { tag: String, available: String },
    #[error("cancelled")]
    Cancelled,
    /// An error of the recognizer itself.
    #[error("OCR engine: {0}")]
    Engine(String),
    /// A page could not be read or rendered.
    #[error("page {}: {reason}", page + 1)]
    Page { page: usize, reason: String },
    /// The text layer cannot be written into this document.
    #[error("{0}")]
    Pdf(String),
    /// Serialized OCR data that cannot be read.
    #[error("invalid OCR data: {0}")]
    Format(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, OcrError>;
