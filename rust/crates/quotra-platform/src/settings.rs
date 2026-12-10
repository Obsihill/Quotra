//! Backward-compatible serialization of the original WinUI settings format.
//! Reading a file is always explicit: this crate never locates or alters the
//! live application's configuration on its own.

use serde::{Deserialize, Serialize};
use std::io;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ThemeMode {
    #[default]
    Auto,
    Light,
    Dark,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct WidgetSettings {
    pub always_on_top: bool,
    pub pinned: bool,
    pub theme: ThemeMode,
    pub acrylic: bool,
    pub run_at_startup: bool,
    pub corner_radius: i32,
    pub left: Option<i32>,
    pub top: Option<i32>,
}

impl Default for WidgetSettings {
    fn default() -> Self {
        Self {
            always_on_top: true,
            pinned: true,
            theme: ThemeMode::Auto,
            acrylic: true,
            run_at_startup: false,
            corner_radius: 18,
            left: None,
            top: None,
        }
    }
}

impl WidgetSettings {
    /// Loads from the supplied path. A missing file uses source defaults;
    /// malformed content is an error so the caller can log the reason and
    /// explicitly choose a fallback without overwriting the original.
    pub fn load(path: &Path) -> io::Result<Self> {
        match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn original_json_round_trips_with_expected_field_names() {
        let original = r#"{"AlwaysOnTop":false,"Pinned":true,"Theme":"Dark","Acrylic":true,"RunAtStartup":false,"CornerRadius":18,"Left":-100,"Top":24}"#;
        let settings: WidgetSettings = serde_json::from_str(original).unwrap();
        assert!(!settings.always_on_top);
        assert_eq!(settings.theme, ThemeMode::Dark);
        assert_eq!(settings.left, Some(-100));
        let json: serde_json::Value = serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert_eq!(json["AlwaysOnTop"], false);
        assert_eq!(json["RunAtStartup"], false);
        assert_eq!(json["Theme"], "Dark");
        assert_eq!(json["Left"], -100);
    }

    #[test]
    fn omitted_fields_keep_original_defaults() {
        let s: WidgetSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(s, WidgetSettings::default());
        assert!(s.pinned && s.always_on_top && s.acrylic);
        assert_eq!(s.corner_radius, 18);
    }

    #[test]
    fn malformed_file_is_not_silently_overwritten() {
        assert!(serde_json::from_str::<WidgetSettings>(r#"{"Theme":"unknown"}"#).is_err());
    }
}
