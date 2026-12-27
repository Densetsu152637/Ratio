//! Opaque image attachments (chapter 03, "Values").

use std::fmt;
use std::sync::Arc;

use crate::heap::{Charge, Heap};

use super::{Fault, Repr, Value, plain};

const MAX_BYTES: usize = 4 * 1024 * 1024;
const MAX_SIDE: u32 = 4096;
const MAX_PIXELS: u64 = 8_388_608;
const IMAGE_OVERHEAD: u64 = 192;

pub(crate) const IMAGE_TOKEN: &str = "<image>";

/// An immutable, untrusted image and its metadata. The host supplies images; a Ratio program
/// can use one in an image section but cannot construct one or read its bytes.
#[derive(Clone)]
pub struct Image(Arc<ImageData>);

struct ImageData {
    mime: &'static str,
    width: u32,
    height: u32,
    bytes: Box<[u8]>,
    sha256: String,
    _charge: Charge,
}

impl Image {
    /// The encoded image's media type.
    #[must_use]
    pub fn mime(&self) -> &str {
        self.0.mime
    }

    /// The width supplied by the host, in pixels.
    #[must_use]
    pub fn width(&self) -> u32 {
        self.0.width
    }

    /// The height supplied by the host, in pixels.
    #[must_use]
    pub fn height(&self) -> u32 {
        self.0.height
    }

    /// The encoded bytes, for a host transporting the image.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.0.bytes
    }

    /// The lower-case SHA-256 hex digest of the encoded bytes, for evidence and replay.
    #[must_use]
    pub fn sha256(&self) -> &str {
        &self.0.sha256
    }
}

impl PartialEq for Image {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
            || (self.mime() == other.mime()
                && self.width() == other.width()
                && self.height() == other.height()
                && self.sha256() == other.sha256())
    }
}

impl Eq for Image {}

impl fmt::Debug for Image {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl fmt::Display for Image {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(IMAGE_TOKEN)
    }
}

impl Value {
    /// Builds an opaque image from host-supplied PNG or JPEG bytes and decoded dimensions.
    /// The immutable bytes and metadata are charged once to `heap` and shared by clones.
    ///
    /// # Errors
    ///
    /// Over the heap limit, over 4 MiB, invalid dimensions (up to 4096 per side and
    /// 8,388,608 pixels), or a missing or mismatched PNG/JPEG signature.
    pub fn image(
        heap: &Heap,
        mime: &str,
        width: u32,
        height: u32,
        bytes: Vec<u8>,
    ) -> Result<Value, Fault> {
        if bytes.len() > MAX_BYTES {
            return Err(Fault::TooLarge("an image larger than 4 MiB"));
        }
        if !(1..=MAX_SIDE).contains(&width)
            || !(1..=MAX_SIDE).contains(&height)
            || u64::from(width) * u64::from(height) > MAX_PIXELS
        {
            return Err(Fault::Invalid("invalid image dimensions".to_owned()));
        }
        let mime = match mime {
            "image/png" if bytes.starts_with(b"\x89PNG\r\n\x1a\n") => "image/png",
            "image/jpeg" if bytes.starts_with(b"\xff\xd8\xff") => "image/jpeg",
            _ => {
                return Err(Fault::Invalid(
                    "expected encoded PNG or JPEG bytes".to_owned(),
                ));
            }
        };
        let charge = heap.alloc(IMAGE_OVERHEAD + bytes.len() as u64)?;
        let sha256 = ratio_check::hex(&ratio_check::sha256(&bytes));
        Ok(Self::from_image(Image(Arc::new(ImageData {
            mime,
            width,
            height,
            bytes: bytes.into_boxed_slice(),
            sha256,
            _charge: charge,
        }))))
    }

    /// Builds an image for a host's answer (`tools.browser_screenshot`), with the limits of
    /// [`Value::image`] and no run heap to charge: like any value a host builds, it is not
    /// counted against the run's heap. A program treats it as untrusted (every `Image` is).
    ///
    /// # Errors
    ///
    /// As [`Value::image`].
    pub fn host_image(mime: &str, width: u32, height: u32, bytes: Vec<u8>) -> Result<Value, Fault> {
        Value::image(&Heap::unmetered(), mime, width, height, bytes)
    }

    pub(crate) fn from_image(image: Image) -> Value {
        plain(Repr::Image(image))
    }

    /// The image, when this is an image value.
    #[must_use]
    pub fn as_image(&self) -> Option<&Image> {
        match &self.repr {
            Repr::Image(image) => Some(image),
            _ => None,
        }
    }
}
