//! Indexed access to individual TIFF pages.

use crate::ifd::{Entry, ParsedHeader, directory_offsets, find, parse_header, parse_ifd};
use crate::{DecodeOptions, Error, ImageInfo, Page, Result, TiffMetadata};

/// Random access to the top-level pages of a TIFF or BigTIFF file.
///
/// Opening checks the directory extents and follows next-IFD links once.
/// Only the offsets are retained. Tag payloads are parsed on demand, so
/// malformed values on one page need not prevent reading the others.
/// Page numbers are zero-based in file order, independent of `PageNumber`
/// tags. SubIFDs are separate from the top-level page count.
///
/// ```no_run
/// # fn main() -> Result<(),Box<dyn std::error::Error>> {
/// let bytes = std::fs::read("scan.tif")?;
/// let reader = oxideav_tiff::TiffReader::open(&bytes)?;
/// let last = reader.page_count() - 1;
/// println!("{} pages", reader.page_count());
/// let image = reader.decode_page(last)?.image;
/// # Ok(()) }
/// ```
pub struct TiffReader<'a> {
    input: &'a [u8],
    header: ParsedHeader,
    offsets: Vec<u64>,
}

impl<'a> TiffReader<'a> {
    /// Index a nonempty directory chain in memory.
    pub fn open(input: &'a [u8]) -> Result<Self> {
        let header = parse_header(input)?;
        let offsets = directory_offsets(input, &header)?;
        Ok(Self {
            input,
            header,
            offsets,
        })
    }

    /// Number of pages reachable along the main directory chain.
    pub fn page_count(&self) -> usize {
        self.offsets.len()
    }

    /// Absolute IFD offset for use with [`crate::decode_page_at`].
    pub fn page_offset(&self, index: usize) -> Result<u64> {
        self.offsets.get(index).copied().ok_or_else(|| {
            Error::invalid(format!(
                "TIFF: page index {index} out of range for {} pages",
                self.page_count()
            ))
        })
    }

    fn entries(&self, index: usize) -> Result<Vec<Entry>> {
        let (entries, _) = parse_ifd(
            self.input,
            self.header.byte_order,
            self.header.variant,
            self.page_offset(index)?,
        )?;
        Ok(entries)
    }

    /// Inspect one page without decoding its strips or tiles. The
    /// `frames` field gives the page count of the whole file.
    pub fn page_info(&self, index: usize) -> Result<ImageInfo> {
        crate::api::page_info(&self.header, &self.entries(index)?, self.page_count())
    }

    /// Read descriptive tags and embedded metadata without decoding pixels.
    pub fn page_metadata(&self, index: usize) -> Result<TiffMetadata> {
        Ok(crate::metadata::extract_metadata(
            &self.entries(index)?,
            self.header.byte_order,
        ))
    }

    /// Direct child offsets from `SubIFDs` (tag 330), in stored order.
    /// Children are not followed or validated until [`crate::decode_page_at`].
    pub fn sub_ifd_offsets(&self, index: usize) -> Result<Vec<u64>> {
        match find(&self.entries(index)?, crate::types::TAG_SUB_IFDS) {
            Some(entry) => entry.as_u64_vec(self.header.byte_order),
            None => Ok(Vec::new()),
        }
    }

    /// Decode one page with the default limits.
    pub fn decode_page(&self, index: usize) -> Result<Page> {
        self.decode_page_with(index, &DecodeOptions::default())
    }

    /// Decode one page with the supplied limits and thread settings.
    pub fn decode_page_with(&self, index: usize, opts: &DecodeOptions) -> Result<Page> {
        crate::decoder::decode_page_entries(self.input, &self.header, &self.entries(index)?, opts)
    }
}
