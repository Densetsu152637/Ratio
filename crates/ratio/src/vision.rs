//! Wire helpers for a caller-owned image-capable model connection.
//!
//! A host uses these after capability and secrecy admission. It owns endpoint selection,
//! authentication, timeouts, HTTP status checks, and response body limits.

use std::fmt;
use std::future::Future;

use crate::Image;

pub use ratio_eval::vision::{
    Feature, IMAGE_LABELS_PATH, MAX_IMAGE_LABELS_RESPONSE_BYTES, Observation, PixelBox,
    VisionError, image_labels_request, openai_chat_messages, parse_image_labels,
};

/// An image-labeling operation failed in the caller's transport or protocol validation.
pub enum ImageLabelsError<E> {
    /// The transport refused the request or could not supply a successful response body.
    Transport(E),
    /// The returned body failed protocol validation.
    Protocol(VisionError),
}

impl<E> fmt::Debug for ImageLabelsError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport(_) => f.write_str("Transport(..)"),
            Self::Protocol(error) => f.debug_tuple("Protocol").field(error).finish(),
        }
    }
}

impl<E> fmt::Display for ImageLabelsError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport(_) => f.write_str("image labels transport failed"),
            Self::Protocol(error) => fmt::Display::fmt(error, f),
        }
    }
}

impl<E> std::error::Error for ImageLabelsError<E> {}

/// Ask a caller-authorized endpoint for visible features of the given image.
///
/// The caller supplies a POST transport that receives the route and the JSON body and
/// yields the bytes of a successful response. Limit the response to
/// [`MAX_IMAGE_LABELS_RESPONSE_BYTES`] while reading it. Request data contains encoded pixels.
///
/// # Errors
///
/// Returns a transport error or a bounded observation validation error.
pub async fn label_image<E, F>(
    image: &Image,
    post: impl FnOnce(&'static str, String) -> F,
) -> Result<Observation, ImageLabelsError<E>>
where
    F: Future<Output = Result<Vec<u8>, E>>,
{
    let body = post(IMAGE_LABELS_PATH, image_labels_request(image))
        .await
        .map_err(ImageLabelsError::Transport)?;
    parse_image_labels(image, &body).map_err(ImageLabelsError::Protocol)
}

#[cfg(test)]
mod tests;
