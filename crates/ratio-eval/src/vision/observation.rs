//! Strict validation of untrusted Princeps image-labeling evidence.

use super::VisionError;
use crate::Image;
use crate::tape::json::{self, J};

/// Maximum size of an image-labeling response body accepted by this adapter.
pub const MAX_IMAGE_LABELS_RESPONSE_BYTES: usize = 128 * 1024;

const MAX_SIDE: u32 = 4096;
const MAX_PIXELS: u64 = 8_388_608;
const MAX_FEATURES: usize = 32;
const MAX_LABEL_BYTES: usize = 96;

/// A positive half-open region in orientation-normalized source pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelBox {
    /// Left edge in pixels.
    pub x: u32,
    /// Top edge in pixels.
    pub y: u32,
    /// Horizontal extent in pixels.
    pub width: u32,
    /// Vertical extent in pixels.
    pub height: u32,
}

/// A bounded feature and its untrusted label.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Feature {
    /// Visible single-line evidence text.
    pub label: String,
    /// Region associated with the label.
    pub region: PixelBox,
}

/// Validated untrusted evidence and provenance for the requested image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Observation {
    /// A prefixed SHA-256 digest of the original encoded image.
    pub image_id: String,
    /// Orientation-normalized width in pixels.
    pub width: u32,
    /// Orientation-normalized height in pixels.
    pub height: u32,
    /// Labeling mode or expert as reported by the endpoint.
    pub source: String,
    /// Distinct features in the endpoint's order.
    pub features: Vec<Feature>,
}

/// Parse a successful image-labeling response for the original image.
///
/// Requires exactly the observation fields, validates all limits and region bounds, and
/// checks the image digest and orientation-normalized dimensions. An empty feature list
/// is valid. The observation's label and provenance text remain untrusted evidence.
///
/// # Errors
///
/// Oversized, malformed, non-matching, or out-of-bounds observations.
pub fn parse_image_labels(image: &Image, body: &[u8]) -> Result<Observation, VisionError> {
    if body.len() > MAX_IMAGE_LABELS_RESPONSE_BYTES {
        return Err(VisionError::ResponseTooLarge);
    }
    let body = std::str::from_utf8(body).map_err(|_| VisionError::InvalidObservation)?;
    let root = json::parse_strict(body).map_err(|_| VisionError::InvalidObservation)?;
    let observation = read_observation(&root)?;
    if observation.image_id.strip_prefix("sha256:") != Some(image.sha256())
        || (observation.width, observation.height) != (image.width(), image.height())
    {
        return Err(VisionError::ImageMismatch);
    }
    Ok(observation)
}

fn read_observation(root: &J) -> Result<Observation, VisionError> {
    exact_fields(root, &["image_id", "width", "height", "source", "features"])?;
    let width = integer(root, "width")?;
    let height = integer(root, "height")?;
    let source = string(root, "source")?;
    let image_id = string(root, "image_id")?;
    let digest = image_id.strip_prefix("sha256:").unwrap_or_default();
    if !valid_dimensions(width, height)
        || source.trim().is_empty()
        || digest.len() != 64
        || !digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(VisionError::InvalidObservation);
    }
    let Some(J::Arr(items)) = root.get("features") else {
        return Err(VisionError::InvalidObservation);
    };
    if items.len() > MAX_FEATURES {
        return Err(VisionError::InvalidObservation);
    }
    let mut features = Vec::with_capacity(items.len());
    for item in items {
        let feature = read_feature(item, width, height)?;
        if features.contains(&feature) {
            return Err(VisionError::InvalidObservation);
        }
        features.push(feature);
    }
    Ok(Observation {
        image_id: image_id.to_owned(),
        width,
        height,
        source: source.to_owned(),
        features,
    })
}

fn valid_dimensions(width: u32, height: u32) -> bool {
    (1..=MAX_SIDE).contains(&width)
        && (1..=MAX_SIDE).contains(&height)
        && u64::from(width) * u64::from(height) <= MAX_PIXELS
}

fn read_feature(item: &J, width: u32, height: u32) -> Result<Feature, VisionError> {
    exact_fields(item, &["label", "region"])?;
    let label = string(item, "label")?;
    if label.is_empty()
        || label.len() > MAX_LABEL_BYTES
        || label.trim() != label
        || label.chars().any(is_invisible_label_character)
    {
        return Err(VisionError::InvalidObservation);
    }
    let region = item.get("region").ok_or(VisionError::InvalidObservation)?;
    exact_fields(region, &["x", "y", "width", "height"])?;
    let region = PixelBox {
        x: integer(region, "x")?,
        y: integer(region, "y")?,
        width: integer(region, "width")?,
        height: integer(region, "height")?,
    };
    if !extent_fits(region.x, region.width, width) || !extent_fits(region.y, region.height, height)
    {
        return Err(VisionError::InvalidObservation);
    }
    Ok(Feature {
        label: label.to_owned(),
        region,
    })
}

fn extent_fits(start: u32, length: u32, edge: u32) -> bool {
    length > 0 && start.checked_add(length).is_some_and(|end| end <= edge)
}

fn exact_fields(node: &J, names: &[&str]) -> Result<(), VisionError> {
    let J::Obj(entries) = node else {
        return Err(VisionError::InvalidObservation);
    };
    if entries.len() != names.len() || names.iter().any(|name| node.get(name).is_none()) {
        return Err(VisionError::InvalidObservation);
    }
    Ok(())
}

fn integer(node: &J, key: &str) -> Result<u32, VisionError> {
    node.uint(key)
        .and_then(|number| u32::try_from(number).ok())
        .ok_or(VisionError::InvalidObservation)
}

fn string<'a>(node: &'a J, key: &str) -> Result<&'a str, VisionError> {
    node.str(key).ok_or(VisionError::InvalidObservation)
}

fn is_invisible_label_character(character: char) -> bool {
    character.is_control()
        || (character.is_whitespace() && character != ' ')
        || matches!(
            character,
            '\u{ad}'
                | '\u{34f}'
                | '\u{61c}'
                | '\u{115f}'..='\u{1160}'
                | '\u{17b4}'..='\u{17b5}'
                | '\u{180b}'..='\u{180f}'
                | '\u{200b}'..='\u{200f}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}'
                | '\u{3164}'
                | '\u{fe00}'..='\u{fe0f}'
                | '\u{feff}'
                | '\u{ffa0}'
                | '\u{fff0}'..='\u{fffb}'
                | '\u{1bca0}'..='\u{1bca3}'
                | '\u{1d173}'..='\u{1d17a}'
                | '\u{e0000}'..='\u{e0fff}'
        )
}
