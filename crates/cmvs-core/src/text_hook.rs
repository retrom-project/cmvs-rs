//! Host-supplied external text translation hook interface.
//!
//! `cmvs-core` remains dependency-free: binary table decoding (`RTXTTHK1`) and
//! legacy codepage conversion live in `cmvs-font` or the embedding host.
use crate::TextEncoding;

/// Host-supplied translation provider consulted before measuring or laying out
/// display text.
///
/// Returned strings must be valid UTF-8 containing only non-NUL BMP scalars
/// (`U+0001..=U+FFFF`), matching the `u16` glyph model of CMVS/CVNS.
pub trait TextHookProvider: Send + Sync {
    /// Whether the host's default CJK font should take priority over game or
    /// system faces when rasterizing glyphs.
    fn font_priority(&self) -> bool;

    /// Resolves display text for raw script bytes encoded in `encoding`.
    ///
    /// Returns `Some(utf8)` only when a translation applies.
    fn resolve_text(&self, encoding: TextEncoding, raw: &[u8]) -> Option<String>;

    /// Resolves a speaker name for raw script bytes encoded in `encoding`.
    ///
    /// Returns `Some(utf8)` only when a translation applies.
    fn resolve_speaker(&self, encoding: TextEncoding, raw: &[u8]) -> Option<String>;
}
