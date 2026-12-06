use base64::{Engine, engine::general_purpose::STANDARD};
use burmalda_contracts::ControlObservation;
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

pub(super) const MAX_SCREENSHOT_BASE64: usize = 192 * 1024;
pub(super) const VISION_RESPONSE_LIMIT: usize = MAX_SCREENSHOT_BASE64 + 8192;

pub(super) fn response_limit(request: &Value, text_limit: usize) -> usize {
    if request["op"] == "observe" && request["include_screenshot"] == true {
        VISION_RESPONSE_LIMIT
    } else {
        text_limit
    }
}

/// A temporary image from the same capture as the accessibility observation.
#[derive(Deserialize)]
pub struct DeviceView {
    #[serde(flatten)]
    pub observation: ControlObservation,
    pub screenshot_png: Option<String>,
}

pub struct VisionFrame {
    snapshot_id: Uuid,
    image: String,
}

impl VisionFrame {
    pub(super) fn from_png(snapshot_id: Uuid, image: String) -> Option<Self> {
        if !(1..=MAX_SCREENSHOT_BASE64).contains(&image.len()) {
            return None;
        }
        let bytes = STANDARD.decode(&image).ok()?;
        if !bytes.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR") || bytes.len() < 33 {
            return None;
        }
        let width = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
        let height = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
        if !(1..=640).contains(&width) || !(1..=640).contains(&height) {
            return None;
        }
        Some(Self { snapshot_id, image })
    }

    pub fn snapshot_id(&self) -> Uuid {
        self.snapshot_id
    }

    pub fn png_base64(&self) -> &str {
        &self.image
    }
}
