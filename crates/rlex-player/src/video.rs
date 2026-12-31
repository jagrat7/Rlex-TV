//! What the video itself is: its size, codec and hardware decoding.

use serde::{Deserialize, Serialize};

use crate::picture::Hdr;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VideoInfo {
    pub width: u32,
    pub height: u32,
    pub codec: String,
    pub hwdec: Option<String>,
}

impl VideoInfo {
    /// The familiar quality label. Either side can qualify it, so wide films
    /// letterboxed inside 4K aren't mistaken for a lower resolution.
    pub fn resolution(&self) -> String {
        let long = self.width.max(self.height);
        let short = self.width.min(self.height);
        if long >= 7000 {
            "8K".into()
        } else if long >= 3200 || short >= 1800 {
            "4K".into()
        } else if long >= 2400 || short >= 1300 {
            "1440p".into()
        } else if long >= 1800 || short >= 1000 {
            "1080p".into()
        } else if long >= 1200 || short >= 700 {
            "720p".into()
        } else {
            format!("{short}p")
        }
    }

    /// The short label shown in the player.
    pub fn label(&self, hdr: Option<Hdr>) -> String {
        let mut label = self.resolution();
        if hdr.is_some() {
            label.push_str(" · HDR");
        }
        label
    }

    /// Everything the label abbreviates, for its tooltip.
    pub fn details(&self, hdr: Option<Hdr>) -> String {
        let mut parts = vec![format!("{} × {}", self.width, self.height)];
        if !self.codec.is_empty() {
            parts.push(self.codec.to_uppercase());
        }
        if let Some(hdr) = hdr {
            parts.push(if hdr.hlg { "HLG" } else { "HDR10" }.into());
        }
        if let Some(hwdec) = &self.hwdec {
            parts.push(hwdec.clone());
        }
        parts.join(" · ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(width: u32, height: u32) -> VideoInfo {
        VideoInfo {
            width,
            height,
            codec: "hevc".into(),
            hwdec: None,
        }
    }

    #[test]
    fn labels_resolution_by_its_long_or_short_side() {
        assert_eq!(info(7680, 4320).resolution(), "8K");
        assert_eq!(info(3840, 1608).resolution(), "4K");
        assert_eq!(info(2560, 1440).resolution(), "1440p");
        assert_eq!(info(1920, 1080).resolution(), "1080p");
        assert_eq!(info(1280, 720).resolution(), "720p");
        assert_eq!(info(640, 480).resolution(), "480p");
    }

    #[test]
    fn details_spell_out_the_video_and_hdr() {
        let hdr = Hdr {
            hlg: false,
            peak: 1000.0,
        };
        let video = VideoInfo {
            hwdec: Some("d3d11va-copy".into()),
            ..info(3840, 1608)
        };
        assert_eq!(video.label(Some(hdr)), "4K · HDR");
        assert_eq!(
            video.details(Some(hdr)),
            "3840 × 1608 · HEVC · HDR10 · d3d11va-copy"
        );
    }
}
