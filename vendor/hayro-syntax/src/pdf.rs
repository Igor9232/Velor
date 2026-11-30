//! The starting point for reading PDF files.

use crate::PdfData;
use crate::object::Object;
use crate::page::Pages;
use crate::page::cached::CachedPages;
use crate::reader::Reader;
use crate::sync::Arc;
use crate::xref::{XRef, XRefError, fallback, fallback_reusing, root_xref, root_xref_reusing};

pub use crate::crypto::DecryptionError;
use crate::metadata::Metadata;

/// A PDF file.
pub struct Pdf {
    xref: Arc<XRef>,
    header_version: PdfVersion,
    pages: CachedPages,
    data: PdfData,
}

/// An error that occurred while loading a PDF file.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum LoadPdfError {
    /// An error occurred while processing an encrypted document.
    Decryption(DecryptionError),
    /// The PDF was invalid or could not be parsed due to some other unknown reason.
    Invalid,
}

#[allow(clippy::len_without_is_empty)]
impl Pdf {
    /// Try to read the given PDF file.
    ///
    /// Returns `Err` if it was unable to read it.
    pub fn new(data: impl Into<PdfData>) -> Result<Self, LoadPdfError> {
        Self::new_with_password(data, "")
    }

    /// Try to read the given PDF file with a password.
    ///
    /// Returns `Err` if it was unable to read it or if the password is incorrect.
    pub fn new_with_password(
        data: impl Into<PdfData>,
        password: &str,
    ) -> Result<Self, LoadPdfError> {
        let data = data.into();
        let password = password.as_bytes();
        let version = find_version(data.as_ref()).unwrap_or(PdfVersion::Pdf10);
        let xref = match root_xref(data.clone(), password) {
            Ok(x) => x,
            Err(e) => match e {
                XRefError::Unknown => {
                    fallback(data.clone(), password).ok_or(LoadPdfError::Invalid)?
                }
                XRefError::Encryption(e) => return Err(LoadPdfError::Decryption(e)),
            },
        };
        let xref = Arc::new(xref);

        let pages = CachedPages::new(xref.clone()).ok_or(LoadPdfError::Invalid)?;

        Ok(Self {
            xref,
            header_version: version,
            pages,
            data,
        })
    }

    /// pdfrust: the same file with the indirect objects in `data` (complete
    /// `N G obj ... endobj` objects; `objects` gives the identifier and the
    /// offset of each) replacing or adding to the file's own, as an
    /// incremental update holding them would. The page tree is resolved
    /// anew; the file data and the parsed cross-reference table are shared
    /// (nothing is copied). Not for encrypted files (the objects are read
    /// as plain text). Replaces an earlier overlay of `self`.
    pub fn with_overlay(
        &self,
        data: Vec<u8>,
        objects: impl IntoIterator<Item = (crate::object::ObjectIdentifier, usize)>,
    ) -> Result<Self, LoadPdfError> {
        if self.xref.is_encrypted() {
            return Err(LoadPdfError::Invalid);
        }
        let xref = Arc::new(self.xref.with_overlay(data, objects).ok_or(LoadPdfError::Invalid)?);
        let pages = CachedPages::new(xref.clone()).ok_or(LoadPdfError::Invalid)?;
        Ok(Self {
            xref,
            header_version: self.header_version,
            pages,
            data: self.data.clone(),
        })
    }

    /// pdfrust: the document made of the first `len` bytes of this file's
    /// data (an earlier revision of an incrementally updated file), opened
    /// with the file key already derived for `self`: no password is needed
    /// or kept. The key is used only when the earlier revision's trailer has
    /// the same `/ID` and encryption dictionary as the one it was derived
    /// from (otherwise `Err(Decryption(PasswordProtected))`); an earlier
    /// revision without `/Encrypt` is opened as a plain file. The data is
    /// shared, not copied.
    pub fn reopen_prefix(&self, len: usize) -> Result<Self, LoadPdfError> {
        let len = len.min(self.data.as_ref().len());
        let data: PdfData = Arc::new(Prefix {
            data: self.data.clone(),
            len,
        })
        .into();
        let key = self.xref.reuse_key().ok_or(LoadPdfError::Invalid)?;
        let version = find_version(data.as_ref()).unwrap_or(PdfVersion::Pdf10);
        let xref = match root_xref_reusing(data.clone(), &key) {
            Ok(x) => x,
            Err(XRefError::Unknown) => {
                fallback_reusing(data.clone(), &key).ok_or(LoadPdfError::Invalid)?
            }
            Err(XRefError::Encryption(e)) => return Err(LoadPdfError::Decryption(e)),
        };
        let xref = Arc::new(xref);
        let pages = CachedPages::new(xref.clone()).ok_or(LoadPdfError::Invalid)?;
        Ok(Self {
            xref,
            header_version: version,
            pages,
            data,
        })
    }

    /// Return the number of objects present in the PDF file.
    pub fn len(&self) -> usize {
        self.xref.len()
    }

    /// Return an iterator over all objects defined in the PDF file.
    pub fn objects(&self) -> impl IntoIterator<Item = Object<'_>> {
        self.xref.objects()
    }

    /// Return the version of the PDF file.
    pub fn version(&self) -> PdfVersion {
        self.xref
            .trailer_data()
            .version
            .unwrap_or(self.header_version)
    }

    /// Return the underlying data of the PDF file.
    pub fn data(&self) -> &PdfData {
        &self.data
    }

    /// Return the pages of the PDF file.
    pub fn pages(&self) -> &Pages<'_> {
        self.pages.get()
    }

    /// Return the xref of the PDF file.
    pub fn xref(&self) -> &XRef {
        &self.xref
    }

    /// Return the metadata in the document information dictionary of the document.
    pub fn metadata(&self) -> &Metadata {
        self.xref.metadata()
    }
}

/// pdfrust: the first `len` bytes of a file's data.
struct Prefix {
    data: PdfData,
    len: usize,
}

impl AsRef<[u8]> for Prefix {
    fn as_ref(&self) -> &[u8] {
        &self.data.as_ref()[..self.len]
    }
}

fn find_version(data: &[u8]) -> Option<PdfVersion> {
    let data = &data[..data.len().min(2000)];
    let mut r = Reader::new(data);

    while r.forward_tag(b"%PDF-").is_none() {
        r.read_byte()?;
    }

    PdfVersion::from_bytes(r.tail()?)
}

/// The version of a PDF document.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum PdfVersion {
    /// PDF 1.0.
    Pdf10,
    /// PDF 1.1.
    Pdf11,
    /// PDF 1.2.
    Pdf12,
    /// PDF 1.3.
    Pdf13,
    /// PDF 1.4.
    Pdf14,
    /// PDF 1.5.
    Pdf15,
    /// PDF 1.6.
    Pdf16,
    /// PDF 1.7.
    Pdf17,
    /// PDF 2.0.
    Pdf20,
}

impl PdfVersion {
    pub(crate) fn from_bytes(bytes: &[u8]) -> Option<Self> {
        match bytes.get(..3)? {
            b"1.0" => Some(Self::Pdf10),
            b"1.1" => Some(Self::Pdf11),
            b"1.2" => Some(Self::Pdf12),
            b"1.3" => Some(Self::Pdf13),
            b"1.4" => Some(Self::Pdf14),
            b"1.5" => Some(Self::Pdf15),
            b"1.6" => Some(Self::Pdf16),
            b"1.7" => Some(Self::Pdf17),
            b"2.0" => Some(Self::Pdf20),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::pdf::{Pdf, PdfVersion};

    #[test]
    fn issue_49() {
        let _ = Pdf::new(Vec::new());
    }

    #[test]
    fn pdf_version_header() {
        let data = std::fs::read("../tests/pdfs/other/version_header.pdf").unwrap();
        let pdf = Pdf::new(data).unwrap();

        assert_eq!(pdf.version(), PdfVersion::Pdf17);
    }

    #[test]
    fn pdf_version_catalog() {
        let data = std::fs::read("../tests/pdfs/other/version_catalog.pdf").unwrap();
        let pdf = Pdf::new(data).unwrap();

        assert_eq!(pdf.version(), PdfVersion::Pdf17);
    }
}
