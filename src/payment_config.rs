//! Reads and writes config.yml.
use crate::error::{AppError, Result};
use serde::de::DeserializeOwned;
use serde_norway::{Mapping, Value};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone)]
pub struct PaymentConfig {
    path: PathBuf,
    write_lock: Arc<tokio::sync::Mutex<()>>,
}

impl PaymentConfig {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            write_lock: Arc::default(),
        }
    }

    fn read(&self) -> Result<Mapping> {
        let text = std::fs::read_to_string(&self.path).map_err(|error| {
            AppError::internal(format!("Could not read {}: {error}", self.path.display()))
        })?;
        match serde_norway::from_str(&text) {
            Ok(Value::Mapping(config)) => Ok(config),
            Ok(Value::Null) => Ok(Mapping::new()),
            Ok(_) => Err(AppError::internal("config.yml has an invalid structure")),
            Err(error) => {
                // Only the position: the parser may quote a line holding a password.
                let place = error
                    .location()
                    .map(|at| format!(" at line {}, column {}", at.line(), at.column()))
                    .unwrap_or_default();
                Err(AppError::internal(format!(
                    "config.yml has a syntax error{place}"
                )))
            }
        }
    }

    /// Entries of `bots`, `webhooks`, `gateways` or `proxies`, in file order,
    /// each with its key added as `name`.
    pub fn section(&self, key: &str) -> Result<Vec<Value>> {
        let config = self.read()?;
        check_section(&config, key)?;
        let Some(Value::Mapping(entries)) = config.get(key) else {
            return Ok(vec![]);
        };
        entries
            .iter()
            .map(|(name, entry)| named(&key_text(name), entry))
            .collect()
    }

    pub fn typed_section<T: DeserializeOwned>(&self, key: &str) -> Result<Vec<T>> {
        let entries = self.section(key)?;
        entries.into_iter().map(|entry| typed(key, entry)).collect()
    }

    /// An entry of `settings`, which the dashboard writes.
    pub fn setting<T: DeserializeOwned>(&self, name: &str) -> Result<Option<T>> {
        let entries = self.section("settings")?;
        let entry = entries
            .into_iter()
            .find(|entry| entry.get("name").and_then(Value::as_str) == Some(name));
        entry.map(|entry| typed("settings", entry)).transpose()
    }

    /// Whether the file has this entry, perhaps written by hand since the start.
    pub fn has(&self, section: &str, name: &str) -> Result<bool> {
        let entries = self.section(section)?;
        Ok(entries
            .iter()
            .any(|entry| entry.get("name").and_then(Value::as_str) == Some(name)))
    }

    pub fn gateway(&self, name: &str) -> Result<Option<Value>> {
        let config = self.read()?;
        let gateways = config.get("gateways").and_then(Value::as_mapping);
        let entry = gateways.and_then(|gateways| gateways.get(find_key(gateways, name)));
        entry.map(|entry| named(name, entry)).transpose()
    }

    /// Adds or replaces an entry (without its `name`), or removes it when None.
    pub async fn set(&self, section: &str, name: &str, entry: Option<Mapping>) -> Result<()> {
        let _guard = self.write_lock.lock().await;
        let mut config = self.read()?;
        check_section(&config, section)?;
        if !matches!(config.get(section), Some(Value::Mapping(_))) {
            config.insert(section.into(), Value::Mapping(Mapping::new()));
        }
        let entries = config[section].as_mapping_mut().expect("inserted above");
        let key = find_key(entries, name);
        match entry {
            Some(mut entry) => {
                entry.shift_remove("name");
                entries.insert(key, Value::Mapping(entry));
            }
            None => {
                entries.shift_remove(&key);
            }
        }
        self.write(&config)
    }

    /// Temporary file, then rename: a crash cannot leave half a config.
    fn write(&self, config: &Mapping) -> Result<()> {
        let fail = |error: std::io::Error| {
            AppError::internal(format!("Could not write {}: {error}", self.path.display()))
        };
        let text = serde_norway::to_string(config)
            .map_err(|error| AppError::internal(format!("Could not write config.yml: {error}")))?;
        let temporary = self
            .path
            .with_extension(format!("yml.{}.tmp", std::process::id()));
        let written =
            write_private(&temporary, text.as_bytes()).and_then(|()| std::fs::rename(&temporary, &self.path));
        if written.is_err() {
            // It holds every password.
            let _ = std::fs::remove_file(&temporary);
        }
        written.map_err(fail)
    }
}

/// A list, the other way to write several entries, must be neither ignored nor overwritten.
fn check_section(config: &Mapping, key: &str) -> Result<()> {
    match config.get(key) {
        None | Some(Value::Null | Value::Mapping(_)) => Ok(()),
        Some(Value::Sequence(list)) if list.is_empty() => Ok(()),
        Some(_) => Err(AppError::internal(format!(
            "config.yml: {key} has an invalid structure, write each entry as \"name: {{...}}\""
        ))),
    }
}

fn typed<T: DeserializeOwned>(section: &str, entry: Value) -> Result<T> {
    let name = entry
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("?")
        .to_string();
    serde_norway::from_value(entry)
        .map_err(|error| AppError::internal(format!("config.yml is invalid: {error} on {section}.{name}")))
}

/// Creates a file only its owner can read (on Unix), or takes one from everyone else.
pub fn open_private(path: &Path, options: &mut OpenOptions) -> std::io::Result<File> {
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(options, 0o600);
    let file = options.create(true).open(path)?;
    // The mode above only counts for a new file. Some mounted folders do not allow this.
    #[cfg(unix)]
    let _ = file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600));
    Ok(file)
}

pub fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut file = open_private(path, OpenOptions::new().write(true).truncate(true))?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn key_text(key: &Value) -> String {
    match key {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Bool(value) => value.to_string(),
        _ => String::new(),
    }
}

/// The key as written in the file, where `123:` is a number.
fn find_key(entries: &Mapping, name: &str) -> Value {
    let mut keys = entries.keys();
    keys.find(|key| key_text(key) == name)
        .cloned()
        .unwrap_or_else(|| name.into())
}

fn named(name: &str, entry: &Value) -> Result<Value> {
    let Value::Mapping(entry) = entry else {
        return Err(AppError::internal(format!(
            "config.yml: entry {name} has an invalid structure"
        )));
    };
    let mut result = entry.clone();
    result.insert("name".into(), name.into());
    Ok(Value::Mapping(result))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn keeps_other_entries_and_order_when_writing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yml");
        std::fs::write(
            &path,
            "bots: {}\ngateways:\n  b:\n    type: 'TPBANK'\n    password: '0123'\n  a:\n    type: 'OCB'\nextra: 1\n",
        )
        .unwrap();
        let config = PaymentConfig::new(&path);
        let entry: Mapping = serde_norway::from_str("name: x\nurl: 'http://a'\ntoken: '123'").unwrap();
        config.set("webhooks", "hook_1", Some(entry)).await.unwrap();

        let gateways = config.section("gateways").unwrap();
        assert_eq!(gateways[0]["name"], "b");
        assert_eq!(gateways[0]["password"], "0123");
        assert_eq!(gateways[1]["name"], "a");
        let hooks = config.section("webhooks").unwrap();
        assert_eq!(hooks[0]["token"], "123");
        assert_eq!(hooks[0]["name"], "hook_1");
        assert!(std::fs::read_to_string(&path).unwrap().contains("extra: 1"));

        config.set("webhooks", "hook_1", None).await.unwrap();
        assert!(config.section("webhooks").unwrap().is_empty());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn a_section_written_as_a_list_is_neither_ignored_nor_lost() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yml");
        let text = "webhooks:\n  - {name: shop, url: 'http://a'}\nbots:\nproxies: []\n";
        std::fs::write(&path, text).unwrap();
        let config = PaymentConfig::new(&path);
        assert!(config.section("webhooks").is_err());
        assert!(config
            .set("webhooks", "hook_1", Some(Mapping::new()))
            .await
            .is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        for empty in ["bots", "proxies", "gateways"] {
            assert!(config.section(empty).unwrap().is_empty());
        }
    }

    #[test]
    fn a_failed_write_leaves_no_copy_of_the_passwords() {
        let dir = tempfile::tempdir().unwrap();
        // Nothing can take the place of a folder that is not empty.
        let path = dir.path().join("config.yml");
        std::fs::create_dir_all(path.join("folder")).unwrap();
        assert!(PaymentConfig::new(&path).write(&Mapping::new()).is_err());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn syntax_errors_do_not_quote_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yml");
        std::fs::write(&path, "gateways:\n  a:\n    password: 'secret\n").unwrap();
        let error = PaymentConfig::new(&path).section("gateways").unwrap_err();
        assert!(!error.message.contains("secret"), "{error}");
    }

    #[tokio::test]
    async fn entries_with_a_numeric_key_can_be_changed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yml");
        std::fs::write(
            &path,
            "webhooks:\n  123: {url: old}\ngateways:\n  456: {type: OCB}\n",
        )
        .unwrap();
        let config = PaymentConfig::new(&path);
        assert!(config.gateway("456").unwrap().is_some());
        let entry: Mapping = serde_norway::from_str("url: new").unwrap();
        config.set("webhooks", "123", Some(entry)).await.unwrap();
        let hooks = config.section("webhooks").unwrap();
        assert_eq!((hooks.len(), &hooks[0]["url"]), (1, &Value::from("new")));
        config.set("webhooks", "123", None).await.unwrap();
        assert!(config.section("webhooks").unwrap().is_empty());
    }
}
