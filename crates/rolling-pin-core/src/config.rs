use crate::CoreError;
use serde::{Deserialize, Serialize};
pub const CONFIG_SCHEMA_VERSION: u32 = 1;

use ovenling_hotkeys::settings::{Action, Overrides};

pub const SHORTCUTS: &[Action] = &[
    Action {
        name: "pin_clipboard",
        label: "Pin from clipboard",
        default: &[],
    },
    Action {
        name: "toggle_visibility",
        label: "Toggle visibility",
        default: &[],
    },
    Action {
        name: "restore_interaction",
        label: "Restore interaction",
        default: &[],
    },
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub schema_version: u32,
    #[serde(skip_serializing_if = "Overrides::is_empty")]
    pub global_shortcuts: Overrides,
    pub pin: PinConfig,
    pub save: SaveConfig,
    pub limits: LimitsConfig,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            schema_version: CONFIG_SCHEMA_VERSION,
            global_shortcuts: Overrides::new(),
            pin: PinConfig::default(),
            save: SaveConfig::default(),
            limits: LimitsConfig::default(),
        }
    }
}
impl Config {
    pub fn from_toml(source: &str) -> Result<Self, CoreError> {
        let value: Self =
            toml::from_str(source).map_err(|e| CoreError::invalid_config("toml", e.to_string()))?;
        value.validate()?;
        Ok(value)
    }
    pub fn to_toml(&self) -> Result<String, CoreError> {
        self.validate()?;
        toml::to_string_pretty(self).map_err(|e| CoreError::invalid_config("toml", e.to_string()))
    }
    pub fn validate(&self) -> Result<(), CoreError> {
        if self.schema_version != CONFIG_SCHEMA_VERSION {
            return Err(CoreError::UnsupportedSchema {
                found: self.schema_version,
                expected: CONFIG_SCHEMA_VERSION,
            });
        }
        ovenling_hotkeys::settings::check(SHORTCUTS, &self.global_shortcuts)
            .map_err(|message| CoreError::invalid_config("global_shortcuts", message))?;
        self.pin.validate()?;
        self.save.validate()?;
        self.limits.validate()
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LimitsConfig {
    pub maximum_image_megapixels: u32,
    pub maximum_image_dimension: u32,
    pub maximum_image_memory_mib: u32,
}
impl Default for LimitsConfig {
    fn default() -> Self {
        Self {
            maximum_image_megapixels: 128,
            maximum_image_dimension: 65_535,
            maximum_image_memory_mib: 1_024,
        }
    }
}
impl LimitsConfig {
    fn validate(&self) -> Result<(), CoreError> {
        integer_range(
            "limits.maximum_image_megapixels",
            u64::from(self.maximum_image_megapixels),
            1,
            16_384,
        )?;
        integer_range(
            "limits.maximum_image_dimension",
            u64::from(self.maximum_image_dimension),
            1,
            1_000_000,
        )?;
        integer_range(
            "limits.maximum_image_memory_mib",
            u64::from(self.maximum_image_memory_mib),
            1,
            1_048_576,
        )
    }
    pub fn maximum_image_pixels(&self) -> u64 {
        u64::from(self.maximum_image_megapixels) * 1_000_000
    }
    pub fn maximum_image_memory_bytes(&self) -> u64 {
        u64::from(self.maximum_image_memory_mib) * 1_024 * 1_024
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SaveConfig {
    pub directory: String,
    pub filename: String,
    pub create_directory: bool,
    pub file_mode: String,
}

impl Default for SaveConfig {
    fn default() -> Self {
        Self {
            directory: "xdg-pictures:Rolling Pin/{year}/{month}/{day}".to_owned(),
            filename: "Pin_{date}_{time}.png".to_owned(),
            create_directory: true,
            file_mode: "0600".to_owned(),
        }
    }
}

impl SaveConfig {
    fn validate(&self) -> Result<(), CoreError> {
        validate_xdg_path(&self.directory)?;
        validate_filename_template(&self.filename)?;
        validate_file_mode(&self.file_mode)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PinConfig {
    pub default_opacity: f64,
    pub minimum_opacity: f64,
    pub minimum_scale: f64,
    pub maximum_scale: f64,
    pub wheel_factor: f64,
    pub maximum_count: usize,
}

impl Default for PinConfig {
    fn default() -> Self {
        Self {
            default_opacity: 1.0,
            minimum_opacity: 0.10,
            minimum_scale: 0.10,
            maximum_scale: 8.0,
            wheel_factor: 1.10,
            maximum_count: 20,
        }
    }
}

impl PinConfig {
    fn validate(&self) -> Result<(), CoreError> {
        finite_range("pin.minimum_opacity", self.minimum_opacity, 0.01, 1.0)?;
        finite_range(
            "pin.default_opacity",
            self.default_opacity,
            self.minimum_opacity,
            1.0,
        )?;
        finite_range("pin.minimum_scale", self.minimum_scale, 0.01, 1.0)?;
        finite_range(
            "pin.maximum_scale",
            self.maximum_scale,
            self.minimum_scale,
            32.0,
        )?;
        finite_range("pin.wheel_factor", self.wheel_factor, 1.001, 4.0)?;
        integer_range(
            "pin.maximum_count",
            usize_to_u64(self.maximum_count, "pin.maximum_count")?,
            1,
            1_000,
        )
    }
}

fn finite_range(
    field: &'static str,
    value: f64,
    minimum: f64,
    maximum: f64,
) -> Result<(), CoreError> {
    if !value.is_finite() {
        return Err(CoreError::invalid_config(field, "must be finite"));
    }
    if !(minimum..=maximum).contains(&value) {
        return Err(CoreError::invalid_config(
            field,
            format!("must be between {minimum} and {maximum}"),
        ));
    }
    Ok(())
}

fn integer_range(
    field: &'static str,
    value: u64,
    minimum: u64,
    maximum: u64,
) -> Result<(), CoreError> {
    if !(minimum..=maximum).contains(&value) {
        return Err(CoreError::invalid_config(
            field,
            format!("must be between {minimum} and {maximum}"),
        ));
    }
    Ok(())
}

fn usize_to_u64(value: usize, field: &'static str) -> Result<u64, CoreError> {
    u64::try_from(value).map_err(|_| CoreError::invalid_config(field, "does not fit in u64"))
}

fn validate_xdg_path(path: &str) -> Result<(), CoreError> {
    const ROOTS: &[&str] = &[
        "xdg-pictures",
        "xdg-documents",
        "xdg-download",
        "xdg-desktop",
    ];
    let Some((root, suffix)) = path.split_once(':') else {
        return Err(CoreError::invalid_config(
            "save.directory",
            "must use an explicit xdg-* root",
        ));
    };
    if !ROOTS.contains(&root) {
        return Err(CoreError::invalid_config(
            "save.directory",
            "contains an unsupported XDG root",
        ));
    }
    if suffix.is_empty()
        || suffix.starts_with('/')
        || suffix
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
        || suffix.contains(['\\', '\0', '$', '`', '~'])
    {
        return Err(CoreError::invalid_config(
            "save.directory",
            "contains an unsafe literal path",
        ));
    }
    Ok(())
}

fn validate_filename_template(template: &str) -> Result<(), CoreError> {
    if template.is_empty()
        || template.len() > 255
        || template.contains(['/', '\\', '\0', '$', '`'])
        || template == "."
        || template == ".."
        || !template
            .get(template.len().saturating_sub(4)..)
            .is_some_and(|extension| extension.eq_ignore_ascii_case(".png"))
    {
        return Err(CoreError::invalid_config(
            "save.filename",
            "must be a safe PNG basename",
        ));
    }
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find('}') else {
            return Err(CoreError::invalid_config(
                "save.filename",
                "contains an unterminated placeholder",
            ));
        };
        let name = &after_open[..close];
        if !matches!(name, "date" | "time") {
            return Err(CoreError::invalid_config(
                "save.filename",
                format!("unknown placeholder {{{name}}}"),
            ));
        }
        rest = &after_open[close + 1..];
    }
    if rest.contains('}') {
        return Err(CoreError::invalid_config(
            "save.filename",
            "contains an unmatched closing brace",
        ));
    }
    Ok(())
}

fn validate_file_mode(mode: &str) -> Result<(), CoreError> {
    let digits = mode.as_bytes();
    if digits.len() != 4
        || digits[0] != b'0'
        || !digits[1..].iter().all(|digit| matches!(digit, b'0'..=b'7'))
    {
        return Err(CoreError::invalid_config(
            "save.file_mode",
            "must be a four-digit octal mode such as 0600",
        ));
    }
    let parsed = u16::from_str_radix(&mode[1..], 8)
        .map_err(|error| CoreError::invalid_config("save.file_mode", error.to_string()))?;
    if parsed & 0o111 != 0 {
        return Err(CoreError::invalid_config(
            "save.file_mode",
            "executable bits are not permitted for screenshots",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod global_shortcut_tests {
    use super::*;

    #[test]
    fn global_shortcuts_accept_alternatives_and_reject_conflicts() {
        let raw = "[global_shortcuts]\npin_clipboard=['Ctrl+Alt+P', 'PrintScreen']\ntoggle_visibility=['F9']\nrestore_interaction=[]";
        let config = Config::from_toml(raw).expect("valid global shortcuts");
        assert!(config.to_toml().unwrap().contains("PrintScreen"));
        assert!(Config::from_toml(&raw.replace("F9", "Print")).is_err());
        assert!(Config::from_toml(&raw.replace("F9", "a")).is_err());
        assert!(Config::from_toml(&raw.replace("pin_clipboard", "bogus")).is_err());
    }
}
