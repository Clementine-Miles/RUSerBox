//! API 29+ NDK selection of platform font faces for the Rust font engine.

use std::{
    error::Error,
    ffi::{CStr, CString, OsStr},
    fmt,
    fs::File,
    io::{self, Read},
    os::unix::ffi::OsStrExt,
    path::PathBuf,
    ptr::NonNull,
};

use ndk_sys as ndk;
use ruserbox_fonts::{FontData, FontError, FontFace, MAX_RUN_BYTES, Tag};

const MAX_FONT_BYTES: u64 = 128 * 1024 * 1024;
const MAX_VARIATION_AXES: u32 = 256;

/// Owned face metadata remains valid after Android releases the NDK font handle.
#[derive(Clone, Debug, PartialEq)]
pub struct AndroidFont {
    path: PathBuf,
    pub collection_index: u32,
    pub variations: Vec<(Tag, f32)>,
    pub weight: u16,
    pub italic: bool,
    pub locale: Option<String>,
}

impl AndroidFont {
    /// Run on a CPU worker. The font face keeps the source bytes alive.
    pub fn load(&self) -> Result<FontFace, AndroidFontError> {
        let (bytes, _) = self.read_limited(MAX_FONT_BYTES as usize)?;
        self.face(bytes)
    }

    pub(crate) fn path(&self) -> &std::path::Path {
        &self.path
    }

    pub(crate) fn same_face(&self, other: &Self) -> bool {
        self.path == other.path
            && self.collection_index == other.collection_index
            && self.variations == other.variations
    }

    pub(crate) fn read_limited(&self, limit: usize) -> Result<(FontData, usize), AndroidFontError> {
        let limit = (limit as u64).min(MAX_FONT_BYTES);
        let mut bytes = Vec::new();
        File::open(&self.path)?
            .take(limit + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > limit {
            return Err(AndroidFontError::Size);
        }
        let size = bytes.len();
        Ok((bytes.into(), size))
    }

    pub(crate) fn face(&self, bytes: FontData) -> Result<FontFace, AndroidFontError> {
        let face = FontFace::new(bytes, self.collection_index)?;
        Ok(face.with_variations(&self.variations)?)
    }
}

struct NdkFont(NonNull<ndk::AFont>);

impl NdkFont {
    fn metadata(&self) -> Result<AndroidFont, AndroidFontError> {
        // All strings and axes are copied while the owned font handle is live.
        unsafe {
            let font = self.0.as_ptr();
            let path = ndk::AFont_getFontFilePath(font);
            if path.is_null() {
                return Err(AndroidFontError::Metadata);
            }
            let path = PathBuf::from(OsStr::from_bytes(CStr::from_ptr(path).to_bytes()));
            let collection_index = ndk::AFont_getCollectionIndex(font)
                .try_into()
                .map_err(|_| AndroidFontError::Metadata)?;
            let axes: u32 = ndk::AFont_getAxisCount(font)
                .try_into()
                .map_err(|_| AndroidFontError::Metadata)?;
            if !path.is_absolute() || axes > MAX_VARIATION_AXES {
                return Err(AndroidFontError::Metadata);
            }
            let mut variations = Vec::with_capacity(axes as usize);
            for axis in 0..axes {
                let tag = Tag::new(&ndk::AFont_getAxisTag(font, axis).to_be_bytes());
                let value = ndk::AFont_getAxisValue(font, axis);
                if !value.is_finite() {
                    return Err(AndroidFontError::Metadata);
                }
                variations.push((tag, value));
            }
            let locale = ndk::AFont_getLocale(font);
            let locale = if locale.is_null() {
                None
            } else {
                Some(CStr::from_ptr(locale).to_string_lossy().into_owned())
            };
            Ok(AndroidFont {
                path,
                collection_index,
                variations,
                weight: ndk::AFont_getWeight(font),
                italic: ndk::AFont_isItalic(font),
                locale,
            })
        }
    }
}

impl Drop for NdkFont {
    fn drop(&mut self) {
        // This handle belongs to the iterator result or matcher result.
        unsafe { ndk::AFont_close(self.0.as_ptr()) }
    }
}

/// Lazily enumerates the device's installed system font faces.
pub struct SystemFonts(NonNull<ndk::ASystemFontIterator>);

impl SystemFonts {
    pub fn open() -> Result<Self, AndroidFontError> {
        // The NDK returns an owned iterator or null.
        NonNull::new(unsafe { ndk::ASystemFontIterator_open() })
            .map(Self)
            .ok_or(AndroidFontError::Unavailable)
    }
}

impl Iterator for SystemFonts {
    type Item = Result<AndroidFont, AndroidFontError>;

    fn next(&mut self) -> Option<Self::Item> {
        // The iterator is valid and exclusively borrowed for the call.
        let font = NonNull::new(unsafe { ndk::ASystemFontIterator_next(self.0.as_ptr()) })?;
        Some(NdkFont(font).metadata())
    }
}

impl Drop for SystemFonts {
    fn drop(&mut self) {
        unsafe { ndk::ASystemFontIterator_close(self.0.as_ptr()) }
    }
}

/// Resolves an entire grapheme supplied by the terminal or shaping caller.
pub struct FontMatcher(NonNull<ndk::AFontMatcher>);

impl FontMatcher {
    /// Locales are the caller's comma-separated BCP 47 preference list.
    pub fn new(weight: u16, italic: bool, locales: Option<&str>) -> Result<Self, AndroidFontError> {
        if weight > 1000 || locales.is_some_and(|tags| tags.len() > 256) {
            return Err(AndroidFontError::Input);
        }
        let locales = locales
            .map(CString::new)
            .transpose()
            .map_err(|_| AndroidFontError::Input)?;
        // The native matcher copies configuration from the caller's buffers.
        unsafe {
            let matcher =
                NonNull::new(ndk::AFontMatcher_create()).ok_or(AndroidFontError::Unavailable)?;
            ndk::AFontMatcher_setStyle(matcher.as_ptr(), weight, italic);
            if let Some(locales) = locales {
                ndk::AFontMatcher_setLocales(matcher.as_ptr(), locales.as_ptr());
            }
            Ok(Self(matcher))
        }
    }

    /// Returns the platform's candidate only if one face covers the entire NDK
    /// run. The shaping caller still verifies the candidate's glyph coverage.
    pub fn match_cluster(
        &mut self,
        cluster: &str,
    ) -> Result<Option<AndroidFont>, AndroidFontError> {
        if cluster.is_empty() || cluster.len() > MAX_RUN_BYTES {
            return Err(AndroidFontError::Input);
        }
        let utf16: Vec<u16> = cluster.encode_utf16().collect();
        let len = utf16.len() as u32;
        let mut matched = 0;
        // The NDK diagnoses run length in UTF-16 code units and returns an owned font.
        let font = unsafe {
            ndk::AFontMatcher_match(
                self.0.as_ptr(),
                c"monospace".as_ptr(),
                utf16.as_ptr(),
                len,
                &mut matched,
            )
        };
        let font = NdkFont(NonNull::new(font).ok_or(AndroidFontError::Unavailable)?);
        if matched == len {
            Ok(Some(font.metadata()?))
        } else {
            Ok(None)
        }
    }
}

impl Drop for FontMatcher {
    fn drop(&mut self) {
        unsafe { ndk::AFontMatcher_destroy(self.0.as_ptr()) }
    }
}

#[derive(Debug)]
pub enum AndroidFontError {
    Unavailable,
    Input,
    Metadata,
    Size,
    Io(io::Error),
    Font(FontError),
}

impl fmt::Display for AndroidFontError {
    fn fmt(&self, fmt: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable => fmt.write_str("Android font service unavailable"),
            Self::Input => fmt.write_str("Android font matcher input is invalid"),
            Self::Metadata => fmt.write_str("Android returned invalid font metadata"),
            Self::Size => fmt.write_str("Android font exceeds the file size limit"),
            Self::Io(err) => write!(fmt, "Android font read failed: {err}"),
            Self::Font(err) => write!(fmt, "Android font could not be loaded: {err}"),
        }
    }
}

impl Error for AndroidFontError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Font(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for AndroidFontError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<FontError> for AndroidFontError {
    fn from(value: FontError) -> Self {
        Self::Font(value)
    }
}
