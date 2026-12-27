//! Protocol encoding for Ratio hosts that bind an OpenAI-compatible vision endpoint.

mod observation;

use std::fmt;

use crate::Image;
use crate::builtins::write_base64;
use crate::json::quote;
use crate::prompt::{Part, Rendered, Role};

pub use observation::{
    Feature, MAX_IMAGE_LABELS_RESPONSE_BYTES, Observation, PixelBox, parse_image_labels,
};

/// The Princeps image-labeling route.
pub const IMAGE_LABELS_PATH: &str = "/v1/images/labels";

const MAX_IMAGES: usize = 4;
const MAX_CHAT_MESSAGES_BYTES: usize = 24 * 1024 * 1024;

/// A bounded vision protocol error. Messages never contain request or response data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VisionError {
    /// An image part was outside a user message or contained conflicting text or trust.
    InvalidImagePart,
    /// The chat messages contained more than four image parts.
    TooManyImages,
    /// The serialized messages exceeded 24 MiB.
    ChatTooLarge,
    /// The labels response body exceeded its bound.
    ResponseTooLarge,
    /// The response did not satisfy the labels schema or evidence bounds.
    InvalidObservation,
    /// The response described a different image or coordinate space.
    ImageMismatch,
}

impl fmt::Display for VisionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidImagePart => "invalid image part in rendered chat messages",
            Self::TooManyImages => "chat messages contain more than four images",
            Self::ChatTooLarge => "serialized chat messages exceed 24 MiB",
            Self::ResponseTooLarge => "image labels response exceeds its size limit",
            Self::InvalidObservation => "invalid image labels observation",
            Self::ImageMismatch => "observation does not match the requested image",
        })
    }
}

impl std::error::Error for VisionError {}

/// Encode the JSON messages array for an OpenAI-compatible chat request.
///
/// Text-only messages retain their joined text as a string. User messages containing images
/// use ordered text and inline image URL parts. The result contains image bytes for transport.
/// Call this after checking model capability, destination, and secrecy. The host sets the
/// rest of the request, including model and decoding options.
///
/// # Errors
///
/// Invalid image parts, more than four attachments, or over 24 MiB of serialized messages.
pub fn openai_chat_messages(rendered: &Rendered) -> Result<String, VisionError> {
    validate_chat_images(rendered)?;
    if rendered.len() >= MAX_CHAT_MESSAGES_BYTES {
        return Err(VisionError::ChatTooLarge);
    }

    let mut out = String::from("[");
    if !rendered.system.is_empty() {
        write_message(&mut out, Role::System, &rendered.system, || {
            rendered.system_text()
        });
    }
    for message in &rendered.messages {
        if out.len() > 1 {
            out.push(',');
        }
        write_message(&mut out, message.role, &message.parts, || message.text());
        if out.len() >= MAX_CHAT_MESSAGES_BYTES {
            return Err(VisionError::ChatTooLarge);
        }
    }
    out.push(']');
    if out.len() > MAX_CHAT_MESSAGES_BYTES {
        return Err(VisionError::ChatTooLarge);
    }
    Ok(out)
}

fn validate_chat_images(rendered: &Rendered) -> Result<(), VisionError> {
    if rendered.system.iter().any(|part| part.image.is_some()) {
        return Err(VisionError::InvalidImagePart);
    }
    let mut count = 0;
    for message in &rendered.messages {
        for part in message.parts.iter().filter(|part| part.image.is_some()) {
            if message.role != Role::User || part.trusted || !part.text.is_empty() {
                return Err(VisionError::InvalidImagePart);
            }
            count += 1;
            if count > MAX_IMAGES {
                return Err(VisionError::TooManyImages);
            }
        }
    }
    Ok(())
}

fn write_message(out: &mut String, role: Role, parts: &[Part], text: impl FnOnce() -> String) {
    out.push_str(r#"{"role":"#);
    quote(role.name(), out);
    out.push_str(r#","content":"#);
    if parts.iter().any(|part| part.image.is_some()) {
        write_parts(out, parts);
    } else {
        quote(&text(), out);
    }
    out.push('}');
}

fn write_parts(out: &mut String, parts: &[Part]) {
    out.push('[');
    for (index, part) in parts.iter().enumerate() {
        if index != 0 {
            out.push(',');
        }
        if let Some(image) = &part.image {
            out.push_str(r#"{"type":"image_url","image_url":{"url":"#);
            write_image_url(out, image);
            out.push_str("}}");
        } else {
            out.push_str(r#"{"type":"text","text":"#);
            quote(&part.text, out);
            out.push('}');
        }
    }
    out.push(']');
}

/// Encode a JSON body for the image-labeling route. The result contains image bytes for
/// transport. The host chooses and authorizes the destination before sending it.
#[must_use]
pub fn image_labels_request(image: &Image) -> String {
    let encoded = image.bytes().len().div_ceil(3) * 4;
    let mut out = String::with_capacity(encoded + 48);
    out.push_str(r#"{"image_url":"#);
    write_image_url(&mut out, image);
    out.push('}');
    out
}

fn write_image_url(out: &mut String, image: &Image) {
    out.push_str("\"data:");
    out.push_str(image.mime());
    out.push_str(";base64,");
    write_base64(image.bytes(), out);
    out.push('"');
}
