use crate::{atomic, ThemeMode, WidgetSettings};
use serde_json::{Map, Value};
use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
};

const FIELDS: &[&str] = &[
    "AlwaysOnTop",
    "Pinned",
    "Theme",
    "Acrylic",
    "RunAtStartup",
    "CornerRadius",
    "Left",
    "Top",
];

/// Preserve unrecognized top-level JSON properties across edits. Keep the
/// document, not just `settings`, when modifying an existing file.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SettingsDocument {
    pub settings: WidgetSettings,
    pub extra: Map<String, Value>,
}
impl SettingsDocument {
    pub fn parse(bytes: &[u8]) -> io::Result<Self> {
        let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
        let value: Value = serde_json::from_slice(bytes).map_err(invalid)?;
        reject_duplicate_properties(bytes)?;
        if value.is_null() {
            return Ok(Self::default());
        }
        let mut object = value
            .as_object()
            .cloned()
            .ok_or_else(|| invalid("settings must be an object or null"))?;
        // JsonStringEnumConverter accepts surrounding whitespace and integer
        // strings. Accept only the known enum values; never replace unknown ones.
        if let Some(theme) = object.get_mut("Theme") {
            let parsed = match theme {
                Value::String(s) => {
                    let s = s.trim();
                    if s.eq_ignore_ascii_case("auto") || s == "0" {
                        Some(ThemeMode::Auto)
                    } else if s.eq_ignore_ascii_case("light") || s == "1" {
                        Some(ThemeMode::Light)
                    } else if s.eq_ignore_ascii_case("dark") || s == "2" {
                        Some(ThemeMode::Dark)
                    } else {
                        None
                    }
                }
                Value::Number(n) if n.as_i64() == Some(0) => Some(ThemeMode::Auto),
                Value::Number(n) if n.as_i64() == Some(1) => Some(ThemeMode::Light),
                Value::Number(n) if n.as_i64() == Some(2) => Some(ThemeMode::Dark),
                _ => None,
            }
            .ok_or_else(|| invalid("unsupported Theme value"))?;
            *theme = Value::String(
                match parsed {
                    ThemeMode::Auto => "Auto",
                    ThemeMode::Light => "Light",
                    ThemeMode::Dark => "Dark",
                }
                .into(),
            );
        }
        let settings: WidgetSettings =
            serde_json::from_value(Value::Object(object.clone())).map_err(invalid)?;
        for field in FIELDS {
            object.remove(*field);
        }
        Ok(Self {
            settings,
            extra: object,
        })
    }
    pub fn to_json(&self) -> io::Result<Vec<u8>> {
        let Value::Object(known) = serde_json::to_value(&self.settings).map_err(invalid)? else {
            unreachable!()
        };
        let mut merged = self.extra.clone();
        merged.extend(known); // typed fields win over accidental extra collisions
        let expected = Value::Object(merged);
        let json = serde_json::to_vec_pretty(&expected).map_err(invalid)?;
        // Feature unification can make serde_json interpret a private-looking
        // unknown object key as a number after map ordering changes on save.
        // Do not replace a file unless the generated JSON retains its values.
        let roundtrip: Value = serde_json::from_slice(&json).map_err(invalid)?;
        if roundtrip != expected {
            return Err(invalid("settings JSON cannot be preserved on save"));
        }
        Ok(json)
    }
}

// serde_json::Value drops duplicate properties. After serde_json validates the
// complete document, scan its structural tokens before using that Value. Reject
// duplicates in every object: even unknown nested properties must not be lost
// when an otherwise editable document is saved. Decode keys with serde_json so
// escaped and literal spellings of the same name compare equal.
fn reject_duplicate_properties(bytes: &[u8]) -> io::Result<()> {
    enum Container {
        Object {
            keys: HashSet<String>,
            expecting_key: bool,
        },
        Array,
    }

    let mut stack: Vec<Container> = Vec::new();
    let mut pos = 0;
    while pos < bytes.len() {
        match bytes[pos] {
            b'{' => stack.push(Container::Object {
                keys: HashSet::new(),
                expecting_key: true,
            }),
            b'[' => stack.push(Container::Array),
            b'}' | b']' => {
                stack.pop();
            }
            b',' => {
                if let Some(Container::Object { expecting_key, .. }) = stack.last_mut() {
                    *expecting_key = true;
                }
            }
            b'"' => {
                let start = pos;
                pos += 1;
                // The input was validated above, so escapes and closing quotes
                // are well formed. Skipping escaped bytes avoids false tokens.
                while bytes[pos] != b'"' {
                    if bytes[pos] == b'\\' {
                        pos += 1;
                    }
                    pos += 1;
                }
                if let Some(Container::Object {
                    keys,
                    expecting_key,
                }) = stack.last_mut()
                {
                    if *expecting_key {
                        let key: String =
                            serde_json::from_slice(&bytes[start..=pos]).map_err(invalid)?;
                        // Some optional serde_json features reinterpret a first
                        // private-looking key as a synthetic number/raw value.
                        // Never accept an object that Value has silently changed.
                        if keys.is_empty() && is_ambiguous_private_key(&key) {
                            return Err(invalid("ambiguous JSON property"));
                        }
                        if !keys.insert(key) {
                            return Err(invalid("duplicate JSON property"));
                        }
                        *expecting_key = false;
                    }
                }
            }
            _ => {}
        }
        pos += 1;
    }
    Ok(())
}

fn is_ambiguous_private_key(key: &str) -> bool {
    let probe: &[u8] = match key {
        "$serde_json::private::Number" => br#"{"$serde_json::private::Number":"0"}"#,
        "$serde_json::private::RawValue" => br#"{"$serde_json::private::RawValue":"null"}"#,
        _ => return false,
    };
    !matches!(serde_json::from_slice::<Value>(probe), Ok(Value::Object(_)))
}

fn invalid(e: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, e.to_string())
}

#[derive(Debug, Clone)]
pub struct SettingsStore {
    path: PathBuf,
}
impl SettingsStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
    /// A missing file yields defaults; invalid and inaccessible files return an
    /// error, so a caller can warn and avoid accidentally destroying them.
    pub fn load(&self) -> io::Result<SettingsDocument> {
        match fs::read(&self.path) {
            Ok(bytes) => SettingsDocument::parse(&bytes),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(SettingsDocument::default()),
            Err(e) => Err(e),
        }
    }
    pub fn save(&self, document: &SettingsDocument) -> io::Result<()> {
        let json = document.to_json()?;
        atomic::replace_with(&self.path, |stage| fs::write(stage, json))
    }
}
