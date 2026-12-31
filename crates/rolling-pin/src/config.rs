use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use rolling_pin_core::config::CONFIG_SCHEMA_VERSION;
use rolling_pin_core::{Config, CoreError};
use thiserror::Error;
use toml::Value;

const MAX_CONFIG_BYTES: u64 = 1024 * 1024;

/// XDG-aware, strictly validating configuration loader.
#[derive(Debug, Clone)]
pub struct ConfigLoader {
    system_files: Vec<PathBuf>,
    user_files: Vec<PathBuf>,
    global_shortcuts: bool,
}

impl ConfigLoader {
    #[cfg(windows)]
    pub fn discover() -> Self {
        Self::from_roots(Vec::new(), env::var_os("APPDATA").map(PathBuf::from))
    }

    #[cfg(not(windows))]
    pub fn discover() -> Self {
        let config_dirs = env::var_os("XDG_CONFIG_DIRS")
            .map(|value| env::split_paths(&value).collect::<Vec<_>>())
            .filter(|paths| !paths.is_empty())
            .unwrap_or_else(|| vec![PathBuf::from("/etc/xdg")]);
        let user_root = env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")));
        Self::from_roots(config_dirs, user_root)
            .with_global_shortcuts(ovenling_hotkeys::supported())
    }

    /// Builds a loader from XDG roots. `system_roots` are in XDG search order
    /// (highest priority first); they are applied in reverse merge order.
    pub fn from_roots(system_roots: Vec<PathBuf>, user_root: Option<PathBuf>) -> Self {
        let system_files = system_roots
            .into_iter()
            .rev()
            .flat_map(config_files)
            .collect();
        let user_files = user_root
            .map(|root| config_files(root).into_iter().collect())
            .unwrap_or_default();
        Self {
            system_files,
            user_files,
            global_shortcuts: true,
        }
    }

    pub fn from_files(system_files_low_to_high: Vec<PathBuf>, user_file: Option<PathBuf>) -> Self {
        Self {
            system_files: system_files_low_to_high,
            user_files: user_file.into_iter().collect(),
            global_shortcuts: true,
        }
    }

    #[must_use]
    pub fn with_global_shortcuts(mut self, enabled: bool) -> Self {
        self.global_shortcuts = enabled;
        self
    }

    /// Loads every present layer, merges it over compiled defaults, and then
    /// validates and canonicalizes the complete configuration.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigLoadError`] for unsafe or unreadable layers, schema and
    /// shape errors, or a semantically invalid merged document.
    pub fn load(&self) -> Result<LoadedConfig, ConfigLoadError> {
        self.load_inner(None)
    }

    /// Validate a proposed replacement layer against the current lower layers,
    /// without retaining keys removed from the old file or writing to disk.
    ///
    /// # Errors
    /// Returns an error for an unknown layer, unreadable configuration,
    /// or invalid replacement or merged settings.
    pub fn load_replacing(
        &self,
        path: &Path,
        source: &str,
    ) -> Result<LoadedConfig, ConfigLoadError> {
        if !self
            .system_files
            .iter()
            .chain(&self.user_files)
            .any(|file| file == path)
        {
            return Err(ConfigLoadError::InvalidLayer {
                path: path.to_path_buf(),
                message: "replacement is not a configured layer".into(),
            });
        }
        if source.len() as u64 > MAX_CONFIG_BYTES {
            return Err(ConfigLoadError::TooLarge {
                path: path.to_path_buf(),
                size: source.len() as u64,
            });
        }
        self.load_inner(Some((path, source)))
    }

    fn load_inner(
        &self,
        replacement: Option<(&Path, &str)>,
    ) -> Result<LoadedConfig, ConfigLoadError> {
        let defaults = Config::default();
        let mut merged = Value::try_from(&defaults)
            .map_err(|error| ConfigLoadError::SerializeDefaults(error.to_string()))?;
        let mut layers = Vec::new();

        for path in self.system_files.iter().chain(&self.user_files) {
            let source = if let Some((_, source)) = replacement.filter(|(file, _)| *file == path) {
                Some(source.to_owned())
            } else {
                read_optional(path)?
            };
            let Some(source) = source else {
                continue;
            };
            let layer = validate_layer(path, &source, self.global_shortcuts)?;
            merge(&mut merged, layer);
            layers.push(path.clone());
        }

        let canonical = toml::to_string_pretty(&merged)
            .map_err(|error| ConfigLoadError::Merged(error.to_string()))?;
        let config = Config::from_toml(&canonical).map_err(ConfigLoadError::Core)?;
        let canonical_toml = config.to_toml().map_err(ConfigLoadError::Core)?;
        Ok(LoadedConfig {
            config,
            canonical_toml,
            layers,
        })
    }
}

fn config_files(mut directory: PathBuf) -> [PathBuf; 2] {
    directory.push(crate::paths::APP_RUNTIME_DIR);
    [
        directory.join("config.nix.toml"),
        directory.join("config.toml"),
    ]
}

#[derive(Debug, Clone)]
pub struct LoadedConfig {
    pub config: Config,
    pub canonical_toml: String,
    pub layers: Vec<PathBuf>,
}

#[derive(Debug, Error)]
pub enum ConfigLoadError {
    #[error("could not inspect configuration layer {path}: {source}")]
    Metadata { path: PathBuf, source: io::Error },
    #[error("configuration layer {path} is too large ({size} bytes; limit is {MAX_CONFIG_BYTES})")]
    TooLarge { path: PathBuf, size: u64 },
    #[error("could not read configuration layer {path}: {source}")]
    Read { path: PathBuf, source: io::Error },
    #[error("configuration layer {path} is not valid UTF-8 TOML: {message}")]
    Parse { path: PathBuf, message: String },
    #[error("configuration layer {path} must declare schema_version = {CONFIG_SCHEMA_VERSION}")]
    MissingSchema { path: PathBuf },
    #[error(
        "configuration layer {path} uses schema version {found}; expected {CONFIG_SCHEMA_VERSION}"
    )]
    Schema { path: PathBuf, found: i64 },
    #[error("configuration layer {path} has an invalid schema shape: {message}")]
    InvalidLayer { path: PathBuf, message: String },
    #[error("could not serialize compiled defaults: {0}")]
    SerializeDefaults(String),
    #[error("could not validate merged configuration: {0}")]
    Merged(String),
    #[error(transparent)]
    Core(CoreError),
}

fn read_optional(path: &Path) -> Result<Option<String>, ConfigLoadError> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(ConfigLoadError::Metadata {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    if metadata.len() > MAX_CONFIG_BYTES {
        return Err(ConfigLoadError::TooLarge {
            path: path.to_path_buf(),
            size: metadata.len(),
        });
    }
    fs::read_to_string(path)
        .map(Some)
        .map_err(|source| ConfigLoadError::Read {
            path: path.to_path_buf(),
            source,
        })
}

fn validate_layer(path: &Path, source: &str, shortcuts: bool) -> Result<Value, ConfigLoadError> {
    let mut value: Value = toml::from_str(source).map_err(|error| ConfigLoadError::Parse {
        path: path.to_path_buf(),
        message: error.to_string(),
    })?;
    let schema = value
        .as_table()
        .and_then(|table| table.get("schema_version"))
        .and_then(Value::as_integer)
        .ok_or_else(|| ConfigLoadError::MissingSchema {
            path: path.to_path_buf(),
        })?;
    if schema != i64::from(CONFIG_SCHEMA_VERSION) {
        return Err(ConfigLoadError::Schema {
            path: path.to_path_buf(),
            found: schema,
        });
    }

    // Deserialize every layer independently to catch unknown keys, invalid
    // types, and enum spellings before recursive merging could obscure which
    // file introduced them. Do not run semantic validation yet: one layer may
    // intentionally supply one half of a cross-field constraint and a later
    // layer the other half. The fully merged document is validated below.
    if !shortcuts && let Some(table) = value.as_table_mut() {
        table.remove("global_shortcuts");
    }
    let _: Config = value.clone().try_into().map_err(|error: toml::de::Error| {
        ConfigLoadError::InvalidLayer {
            path: path.to_path_buf(),
            message: error.to_string(),
        }
    })?;
    Ok(value)
}

fn merge(base: &mut Value, overlay: Value) {
    match (base, overlay) {
        (Value::Table(base), Value::Table(overlay)) => {
            for (key, value) in overlay {
                match base.get_mut(&key) {
                    Some(base_value) => merge(base_value, value),
                    None => {
                        base.insert(key, value);
                    }
                }
            }
        }
        (base, overlay) => *base = overlay,
    }
}

/// Only overrides from the current user are writable. Preserve comments,
/// unrelated fields and inherited assignments when changing one action.
#[derive(Debug, Clone)]
pub struct ShortcutDraft {
    loader: ConfigLoader,
    path: PathBuf,
    before: Option<String>,
    inherited: ovenling_hotkeys::settings::Overrides,
    original: ovenling_hotkeys::settings::Overrides,
    pub overrides: ovenling_hotkeys::settings::Overrides,
}

impl ShortcutDraft {
    /// # Errors
    /// Returns invalid, missing or unreadable configuration errors.
    pub fn open(loader: ConfigLoader) -> Result<Self, String> {
        let path = loader
            .user_files
            .last()
            .ok_or("No user config directory")?
            .clone();
        let before = read_optional(&path).map_err(|e| e.to_string())?;
        let original = match before.as_deref() {
            Some(text) => {
                toml::from_str::<Config>(text)
                    .map_err(|e| e.to_string())?
                    .global_shortcuts
            }
            None => ovenling_hotkeys::settings::Overrides::default(),
        };
        let inherited = loader
            .load_replacing(&path, "schema_version=1")
            .map_err(|e| e.to_string())?
            .config
            .global_shortcuts;
        loader.load().map_err(|e| e.to_string())?;
        Ok(Self {
            loader,
            path,
            before,
            inherited,
            overrides: original.clone(),
            original,
        })
    }

    pub fn dirty(&self) -> bool {
        self.original != self.overrides
    }

    pub fn changed(&self, name: &str) -> bool {
        self.original.get(name) != self.overrides.get(name)
    }
    pub fn inherited(&self) -> &ovenling_hotkeys::settings::Overrides {
        &self.inherited
    }

    pub fn effective(&self) -> ovenling_hotkeys::settings::Overrides {
        let mut result = self.inherited.clone();
        result.extend(self.overrides.clone());
        result
    }

    /// # Errors
    /// Reports a conflicting draft action or a failure to start the native check.
    pub fn check_recording(
        &self,
        key: &ovenling_hotkeys::KeyChord,
    ) -> Result<ovenling_hotkeys::ShortcutCheck, String> {
        use ovenling_hotkeys::ShortcutCheck;
        let keys = self.effective();
        if let Some(owner) = rolling_pin_core::config::SHORTCUTS
            .iter()
            .find(|action| action.keys(&keys).contains(key))
        {
            return Err(format!("{key} is already assigned to {}.", owner.label));
        }
        // A key removed in the draft is still held until Apply.
        let mut current = self.inherited.clone();
        current.extend(self.original.clone());
        if current.values().any(|list| list.contains(key)) {
            return Ok(ShortcutCheck::owned());
        }
        ShortcutCheck::start("ing.ovenl.rolling_pin", "Rolling Pin", key)
    }

    /// # Errors
    /// Refuses concurrent edits and rolls back a rejected daemon reload.
    pub fn save(&mut self, activate: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
        use toml_edit::{Array, DocumentMut, Item, Table, value};
        let mut document = self
            .before
            .as_deref()
            .unwrap_or("schema_version = 1\n")
            .parse::<DocumentMut>()
            .map_err(|e| e.to_string())?;
        if self.overrides.is_empty() {
            document.remove("global_shortcuts");
        } else {
            let table = document
                .entry("global_shortcuts")
                .or_insert(Item::Table(Table::new()))
                .as_table_like_mut()
                .ok_or("Expected a shortcut table")?;
            for action in rolling_pin_core::config::SHORTCUTS {
                if self.original.get(action.name) == self.overrides.get(action.name) {
                    continue;
                }
                if let Some(keys) = self.overrides.get(action.name) {
                    table.insert(
                        action.name,
                        value(keys.iter().map(ToString::to_string).collect::<Array>()),
                    );
                } else {
                    table.remove(action.name);
                }
            }
        }
        let source = document.to_string();
        self.loader
            .load_replacing(&self.path, &source)
            .map_err(|e| e.to_string())?;
        replace(&self.path, self.before.as_deref(), Some(&source))?;
        if let Err(error) = activate() {
            replace(&self.path, Some(&source), self.before.as_deref())
                .map_err(|rollback| format!("{error}. Could not restore settings: {rollback}"))?;
            return Err(error);
        }
        self.before = Some(source);
        self.original.clone_from(&self.overrides);
        Ok(())
    }
}

fn replace(path: &Path, expected: Option<&str>, next: Option<&str>) -> Result<(), String> {
    use std::io::Write;
    let dir = path.parent().ok_or("Missing configuration directory")?;
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    if fs::symlink_metadata(path).is_ok_and(|m| !m.is_file() || m.permissions().readonly())
        || read_optional(path).map_err(|e| e.to_string())?.as_deref() != expected
    {
        return Err("Configuration changed or is read-only. Reopen Settings.".into());
    }
    if let Some(text) = next {
        let mut temp = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
        temp.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
        temp.as_file().sync_all().map_err(|e| e.to_string())?;
        temp.persist(path).map_err(|e| e.to_string())?;
    } else {
        fs::remove_file(path).map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod shortcut_tests {
    use super::*;
    #[test]
    fn unsupported_sessions_skip_invalid_bindings_only() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("config.toml");
        let loader = ConfigLoader::from_files(vec![], Some(path.clone()));
        fs::write(
            &path,
            "schema_version=1\n[global_shortcuts]\npin_clipboard=42",
        )
        .unwrap();
        assert!(loader.clone().load().is_err());
        let unsupported = loader.with_global_shortcuts(false);
        assert!(
            unsupported
                .load()
                .unwrap()
                .config
                .global_shortcuts
                .is_empty()
        );
        fs::write(&path, "schema_version=1\n[unknown]\npin_clipboard=42").unwrap();
        assert!(unsupported.load().is_err());
    }

    #[test]
    fn editing_masks_restores_and_rolls_back_without_rewriting_other_settings() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("config.toml");
        let managed = root.path().join("config.nix.toml");
        fs::write(
            &managed,
            "schema_version=1\n[global_shortcuts]\npin_clipboard=['F6']",
        )
        .unwrap();
        let text = "schema_version=1\n# preserved\n[pin]\nmaximum_count=4\n";
        fs::write(&path, text).unwrap();
        let loader = ConfigLoader::from_files(vec![managed], Some(path.clone()));
        let mut draft = ShortcutDraft::open(loader.clone()).unwrap();
        assert_eq!(draft.effective()["pin_clipboard"].len(), 1);
        draft.overrides.insert("pin_clipboard".into(), vec![]);
        assert!(draft.save(|| Err("reserved".into())).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
        draft.save(|| Ok(())).unwrap();
        assert!(loader.load().unwrap().config.global_shortcuts["pin_clipboard"].is_empty());
        draft.overrides.clear();
        draft.save(|| Ok(())).unwrap();
        assert!(fs::read_to_string(&path).unwrap().contains("# preserved"));
        assert_eq!(
            loader.load().unwrap().config.global_shortcuts["pin_clipboard"].len(),
            1
        );
        fs::write(&path, text.replace('4', "5")).unwrap();
        assert!(draft.save(|| Ok(())).is_err());
    }
}
