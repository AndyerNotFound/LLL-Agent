//! Durable storage for provider configuration documents.
//!
//! The store is the only component that touches configuration bytes on disk, so it
//! owns every hard rule about them:
//!
//! * JSON and YAML carry the same schema. Both formats go through one strict,
//!   self-describing parser that rejects duplicate keys at any depth, unknown schema
//!   fields, documents larger than [`MAX_CONFIG_BYTES`] and nesting deeper than
//!   [`MAX_CONFIG_DEPTH`] before a single value reaches `providers::config`.
//! * Diagnostics never echo document content. Parser text may quote a pasted secret,
//!   so only the position and the parser category survive.
//! * Writes are atomic (same-directory temporary file, `create_new`, mode 0600,
//!   `flush` + `sync_all`, then `rename`), refuse a symlink destination and refuse to
//!   replace bytes that changed since they were read.
//! * Secret material is never resolved here. Env and file sources are only described,
//!   so `validate`/`explain` stay offline.
//! * Display helpers redact recursively and by context: header values, inline secrets
//!   and proxy credentials disappear, while harmless route key selectors stay readable.

use std::collections::BTreeSet;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde::de::{self, Deserialize, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Number, Value};

use crate::providers::config::{ProvidersConfig, SecretSource};
use crate::providers::ProviderError;

#[cfg(test)]
mod security_tests;

/// Largest accepted configuration document (1 MiB).
pub const MAX_CONFIG_BYTES: usize = 1024 * 1024;

/// Deepest accepted nesting level, counted from the document root.
pub const MAX_CONFIG_DEPTH: usize = 64;

/// Replacement text for every redacted value.
pub const REDACTED: &str = "<redacted>";

/// Marks diagnostics produced by this module, so parser text that may quote document
/// content can be told apart from messages that are safe to forward.
const MARKER: &str = "config-schema:";

/// Field names that hold credentials regardless of where they appear.
const SENSITIVE_FIELDS: &[&str] = &[
    "apikey",
    "api-key",
    "api_key",
    "authorization",
    "bearer",
    "client_secret",
    "cookie",
    "password",
    "passwd",
    "secret",
    "set-cookie",
    "token",
    "username",
    "x-api-key",
];

/// Serialization format of a configuration document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigFormat {
    /// UTF-8 JSON (`*.json`).
    Json,
    /// UTF-8 YAML (`*.yaml`, `*.yml`).
    Yaml,
}

impl ConfigFormat {
    /// Infers the format from the file extension.
    ///
    /// An unknown extension is rejected instead of guessed: writing YAML into a file
    /// that a user believes is JSON is worse than failing.
    pub fn from_path(path: &Path) -> Result<Self, ProviderError> {
        let extension = path
            .extension()
            .and_then(|value| value.to_str())
            .map(|value| value.to_ascii_lowercase());
        match extension.as_deref() {
            Some("json") => Ok(Self::Json),
            Some("yaml") | Some("yml") => Ok(Self::Yaml),
            _ => Err(ProviderError::new(
                "config file must end in .json, .yaml or .yml",
            )),
        }
    }

    /// Infers the format of a document that has no path, e.g. bytes on stdin.
    pub fn sniff(bytes: &[u8]) -> Self {
        match bytes.iter().find(|byte| !byte.is_ascii_whitespace()) {
            Some(b'{') | Some(b'[') => Self::Json,
            _ => Self::Yaml,
        }
    }

    /// Canonical extension, without the leading dot.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Yaml => "yaml",
        }
    }

    /// Human readable label used in diagnostics.
    pub fn label(self) -> &'static str {
        match self {
            Self::Json => "JSON",
            Self::Yaml => "YAML",
        }
    }
}

impl fmt::Display for ConfigFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// How a write may relate to the bytes that are already on disk.
#[derive(Clone)]
pub enum Expectation {
    /// The destination must not exist yet (`config init`, first-time import).
    Create,
    /// The destination must still hold exactly these bytes (read-modify-write).
    Replace(Vec<u8>),
}

/// A configuration document read from disk, together with the bytes it was read from.
///
/// Keeping the original bytes lets an editor detect a concurrent change before it
/// replaces the file, and lets it rewrite YAML only when the caller opted in.
#[derive(Clone)]
pub struct ConfigDocument {
    path: PathBuf,
    format: ConfigFormat,
    bytes: Vec<u8>,
}

impl fmt::Debug for Expectation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Create => f.write_str("Expectation::Create"),
            Self::Replace(bytes) => f
                .debug_tuple("Expectation::Replace")
                .field(&bytes.len())
                .finish(),
        }
    }
}

impl fmt::Debug for ConfigDocument {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConfigDocument")
            .field("format", &self.format)
            .field("byte_count", &self.bytes.len())
            .finish_non_exhaustive()
    }
}

impl ConfigDocument {
    /// Reads a bounded document from disk. The file must be a regular file.
    pub fn read(path: &Path) -> Result<Self, ProviderError> {
        let metadata = fs::metadata(path).map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => {
                ProviderError::new(format!("config file not found: {}", path.display()))
            }
            _ => ProviderError::new(format!("config file could not be read: {}", path.display())),
        })?;
        if metadata.is_dir() {
            return Err(ProviderError::new(format!(
                "config path is a directory: {}",
                path.display()
            )));
        }
        if !metadata.is_file() {
            return Err(ProviderError::new(format!(
                "config path is not a regular file: {}",
                path.display()
            )));
        }
        if metadata.len() > MAX_CONFIG_BYTES as u64 {
            return Err(ProviderError::new(format!(
                "config file is larger than {MAX_CONFIG_BYTES} bytes: {}",
                path.display()
            )));
        }
        let limit = (MAX_CONFIG_BYTES as u64).saturating_add(1);
        let file = File::open(path).map_err(|_| {
            ProviderError::new(format!(
                "config file could not be opened: {}",
                path.display()
            ))
        })?;
        let mut bytes = Vec::new();
        file.take(limit).read_to_end(&mut bytes).map_err(|_| {
            ProviderError::new(format!("config file could not be read: {}", path.display()))
        })?;
        if bytes.len() > MAX_CONFIG_BYTES {
            return Err(ProviderError::new(format!(
                "config file is larger than {MAX_CONFIG_BYTES} bytes: {}",
                path.display()
            )));
        }
        Ok(Self {
            path: path.to_path_buf(),
            format: ConfigFormat::from_path(path)?,
            bytes,
        })
    }

    /// Reads and parses a document, then enforces the permission rule for inline
    /// secrets. Nothing is resolved, so this stays offline.
    pub fn load(path: &Path) -> Result<(ProvidersConfig, Self), ProviderError> {
        let document = Self::read(path)?;
        let settings = document.parse()?;
        document.check_inline_secret_permissions(&settings)?;
        Ok((settings, document))
    }

    /// Parses the already-read bytes into the schema.
    pub fn parse(&self) -> Result<ProvidersConfig, ProviderError> {
        parse_config_bytes(self.format, &self.bytes)
    }

    /// Path the document was read from.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Format implied by the path extension.
    pub fn format(&self) -> ConfigFormat {
        self.format
    }

    /// Exact bytes that were read, for optimistic replace checks.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    #[cfg(unix)]
    fn check_inline_secret_permissions(
        &self,
        settings: &ProvidersConfig,
    ) -> Result<(), ProviderError> {
        use std::os::unix::fs::PermissionsExt;

        if !has_inline_secret(settings) {
            return Ok(());
        }
        let metadata = fs::metadata(&self.path).map_err(|_| {
            ProviderError::new(format!(
                "config file could not be inspected: {}",
                self.path.display()
            ))
        })?;
        let mode = metadata.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(ProviderError::new(format!(
                "config file contains an inline secret but is readable by other users \
                 (mode {mode:03o}); run `chmod 600 {}`",
                self.path.display()
            )));
        }
        Ok(())
    }

    #[cfg(not(unix))]
    fn check_inline_secret_permissions(
        &self,
        _settings: &ProvidersConfig,
    ) -> Result<(), ProviderError> {
        Ok(())
    }
}

/// Reads and parses a document from disk.
pub fn load_config(path: &Path) -> Result<(ProvidersConfig, ConfigDocument), ProviderError> {
    ConfigDocument::load(path)
}

/// True when the schema holds a literal secret value.
pub fn has_inline_secret(settings: &ProvidersConfig) -> bool {
    let proxy_secret = |proxy: &crate::network::ProxyRoute| {
        matches!(proxy,
        crate::network::ProxyRoute::Proxy { username, password, .. } if username.is_some() || password.is_some())
    };
    if proxy_secret(&settings.network.default_proxy)
        || settings
            .network
            .modules
            .values()
            .any(|module| module.proxy.as_ref().is_some_and(&proxy_secret))
    {
        return true;
    }
    settings.providers.iter().any(|provider| {
        !provider.headers.is_empty()
            || provider.proxy.as_ref().is_some_and(&proxy_secret)
            || provider.keys.iter().any(|key| {
                matches!(key.secret, SecretSource::Inline { .. })
                    || key.proxy.as_ref().is_some_and(&proxy_secret)
            })
    })
}

/// Parses a document of a known format into the schema.
///
/// The value is bounded and duplicate-free before it is handed to `serde`, so
/// `deny_unknown_fields` only ever sees a well-formed tree.
pub fn parse_config_bytes(
    format: ConfigFormat,
    bytes: &[u8],
) -> Result<ProvidersConfig, ProviderError> {
    let value = parse_value_bytes(Some(format), bytes)?;
    let canonical = serde_json::to_string(&value)
        .map_err(|_| ProviderError::new("config document could not be normalized"))?;
    serde_json::from_str::<ProvidersConfig>(&canonical).map_err(schema_error)
}

/// Parses bounded, duplicate-free bytes into a generic value.
///
/// `format` defaults to content sniffing, which is what `--stdin` imports use.
pub fn parse_value_bytes(
    format: Option<ConfigFormat>,
    bytes: &[u8],
) -> Result<Value, ProviderError> {
    if bytes.len() > MAX_CONFIG_BYTES {
        return Err(ProviderError::new(format!(
            "document is larger than {MAX_CONFIG_BYTES} bytes"
        )));
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|_| ProviderError::new("document is not valid UTF-8"))?;
    strict_value(format.unwrap_or_else(|| ConfigFormat::sniff(bytes)), text)
}

/// Serializes the schema, then proves the result parses again.
///
/// The round trip catches YAML quoting mistakes before the file is replaced.
pub fn encode_config(
    format: ConfigFormat,
    settings: &ProvidersConfig,
) -> Result<Vec<u8>, ProviderError> {
    let mut text = match format {
        ConfigFormat::Json => serde_json::to_string_pretty(settings)
            .map_err(|_| ProviderError::new("config could not be serialized as JSON"))?,
        ConfigFormat::Yaml => serde_yaml_ng::to_string(settings)
            .map_err(|_| ProviderError::new("config could not be serialized as YAML"))?,
    };
    if !text.ends_with('\n') {
        text.push('\n');
    }
    let bytes = text.into_bytes();
    parse_config_bytes(format, &bytes)?;
    Ok(bytes)
}

/// Atomically writes a configuration document.
///
/// `expectation` decides whether the write may create or must replace known bytes.
pub fn save_config(
    path: &Path,
    settings: &ProvidersConfig,
    format: ConfigFormat,
    expectation: &Expectation,
) -> Result<(), ProviderError> {
    let bytes = encode_config(format, settings)?;
    write_atomic(path, &bytes, expectation)
}

/// Creates the parent directory of a configuration file when it is missing.
///
/// The directory is made private on Unix so a fresh install never starts out with a
/// world-readable credentials directory.
pub fn ensure_parent_dir(path: &Path) -> Result<(), ProviderError> {
    let Some(parent) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) else {
        return Ok(());
    };
    if parent.is_dir() {
        return Ok(());
    }
    fs::create_dir_all(parent).map_err(|_| {
        ProviderError::new(format!(
            "config directory could not be created: {}",
            parent.display()
        ))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

/// Redacted JSON view of a configuration, safe to print.
pub fn redacted_config(settings: &ProvidersConfig) -> Result<Value, ProviderError> {
    let mut value = serde_json::to_value(settings)
        .map_err(|_| ProviderError::new("config could not be rendered for display"))?;
    redact_value(&mut value);
    Ok(value)
}

/// Redacts a generic configuration value in place.
pub fn redact_value(value: &mut Value) {
    redact_node(value, None, false);
}

/// Sanitized diagnostic for a schema mismatch.
///
/// Field names and expected variants are safe to show; offending values are not,
/// because an enum typo can be a pasted key.
pub fn schema_error(error: serde_json::Error) -> ProviderError {
    let message = error.to_string();
    let position = format!("line {} column {}", error.line(), error.column());
    if message.starts_with("unknown field")
        || message.starts_with("missing field")
        || message.starts_with("duplicate field")
        || message.starts_with("invalid length")
    {
        let category = message
            .split(" at line ")
            .next()
            .unwrap_or("invalid schema");
        let category = category
            .split('`')
            .next()
            .unwrap_or("invalid schema")
            .trim();
        return ProviderError::new(format!(
            "config schema mismatch at {position}: {category} (details withheld)"
        ));
    }
    if message.contains("unknown variant") {
        return match message.find("expected ") {
            Some(index) => ProviderError::new(format!(
                "config schema mismatch at {position}: unsupported value; {}",
                message[index..].trim_end_matches('.')
            )),
            None => ProviderError::new(format!(
                "config schema mismatch at {position}: unsupported value"
            )),
        };
    }
    ProviderError::new(format!(
        "config schema mismatch at {position} (details withheld)"
    ))
}

fn strict_value(format: ConfigFormat, text: &str) -> Result<Value, ProviderError> {
    match format {
        ConfigFormat::Json => serde_json::from_str::<StrictDocument>(text)
            .map(|document| document.0)
            .map_err(|error| sanitized_error(format, &error.to_string())),
        ConfigFormat::Yaml => serde_yaml_ng::from_str::<StrictDocument>(text)
            .map(|document| document.0)
            .map_err(|error| sanitized_error(format, &error.to_string())),
    }
}

fn sanitized_error(format: ConfigFormat, raw: &str) -> ProviderError {
    // Even a diagnostic marker can occur in attacker-controlled YAML/tag text.
    // Only copy one of our static categories, never a suffix from parser output.
    for category in [
        "duplicate key (name withheld)",
        "nesting deeper than 64 levels",
        "non-finite number is not allowed",
        "tagged values are not allowed",
    ] {
        if raw.contains(&format!("{MARKER} {category}")) {
            return ProviderError::new(format!("invalid config document: {category}"));
        }
    }
    match position_of(raw) {
        Some(position) => ProviderError::new(format!(
            "invalid {} config document at {position} (details withheld)",
            format.label()
        )),
        None => ProviderError::new(format!(
            "invalid {} config document (details withheld)",
            format.label()
        )),
    }
}

fn position_of(raw: &str) -> Option<String> {
    let marker = " at line ";
    let index = raw.rfind(marker)?;
    let tail = &raw[index + marker.len()..];
    let mut parts = tail.splitn(2, " column ");
    let line = parts.next()?.trim();
    let column = parts.next()?.trim();
    if line.parse::<u64>().is_ok() && column.parse::<u64>().is_ok() {
        Some(format!("line {line} column {column}"))
    } else {
        None
    }
}

fn write_atomic(path: &Path, bytes: &[u8], expectation: &Expectation) -> Result<(), ProviderError> {
    let parent = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let Some(name) = path.file_name() else {
        return Err(ProviderError::new("config path has no file name"));
    };
    let _writer_lock = lock_writer(&parent, name)?;

    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                return Err(ProviderError::new(format!(
                    "refusing to write through a symlink: {}",
                    path.display()
                )));
            }
            if !metadata.is_file() {
                return Err(ProviderError::new(format!(
                    "config path is not a regular file: {}",
                    path.display()
                )));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => {
            return Err(ProviderError::new(format!(
                "config path could not be inspected: {}",
                path.display()
            )))
        }
    }

    match expectation {
        Expectation::Create => {
            if fs::symlink_metadata(path).is_ok() {
                return Err(ProviderError::new(format!(
                    "config already exists, refusing to overwrite: {}",
                    path.display()
                )));
            }
        }
        Expectation::Replace(expected) => {
            let current = ConfigDocument::read(path).map_err(|_| {
                ProviderError::new(format!(
                    "config disappeared or became unreadable: {}",
                    path.display()
                ))
            })?;
            if current.bytes() != expected.as_slice() {
                return Err(ProviderError::new(format!(
                    "config changed on disk since it was read; re-run the command: {}",
                    path.display()
                )));
            }
        }
    }

    let temporary = parent.join(format!(
        ".{}.{}.{:016x}.tmp",
        name.to_string_lossy(),
        std::process::id(),
        fastrand::u64(..)
    ));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;

        options.mode(0o600);
    }
    let mut file = options.open(&temporary).map_err(|_| {
        ProviderError::new(format!(
            "temporary config file could not be created in {}",
            parent.display()
        ))
    })?;
    let written = file
        .write_all(bytes)
        .and_then(|()| file.flush())
        .and_then(|()| file.sync_all());
    if written.is_err() {
        drop(file);
        let _ = fs::remove_file(&temporary);
        return Err(ProviderError::new(format!(
            "config file could not be written: {}",
            path.display()
        )));
    }
    drop(file);
    // Check again after writing/syncing, while cooperating writers stay locked.
    if let Expectation::Replace(expected) = expectation {
        let current = ConfigDocument::read(path);
        if !current
            .as_ref()
            .is_ok_and(|document| document.bytes() == expected.as_slice())
            || fs::symlink_metadata(path).map_or(true, |metadata| metadata.file_type().is_symlink())
        {
            let _ = fs::remove_file(&temporary);
            return Err(ProviderError::new(
                "config changed on disk while preparing the update",
            ));
        }
    }
    let published = match expectation {
        // hard_link is atomic and never replaces an existing destination. On a
        // filesystem without no-clobber publication support, fail safely.
        Expectation::Create => fs::hard_link(&temporary, path),
        Expectation::Replace(_) => fs::rename(&temporary, path),
    };
    if published.is_err() {
        let _ = fs::remove_file(&temporary);
        return Err(ProviderError::new(format!(
            "config file could not be replaced atomically: {}",
            path.display()
        )));
    }
    if matches!(expectation, Expectation::Create) {
        let _ = fs::remove_file(&temporary);
    }
    #[cfg(unix)]
    {
        if let Ok(directory) = File::open(&parent) {
            let _ = directory.sync_all();
        }
    }
    Ok(())
}

/// Stable advisory lock: never unlink its inode while other writers may use it.
/// External editors that ignore it are detected on a best-effort byte recheck.
fn lock_writer(parent: &Path, name: &std::ffi::OsStr) -> Result<File, ProviderError> {
    let mut filename = std::ffi::OsString::from(".");
    filename.push(name);
    filename.push(".lock");
    let path = parent.join(filename);
    if fs::symlink_metadata(&path)
        .is_ok_and(|metadata| metadata.file_type().is_symlink() || !metadata.is_file())
    {
        return Err(ProviderError::new(
            "config lock must be a regular non-symlink file",
        ));
    }
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options
        .open(path)
        .map_err(|_| ProviderError::new("config lock could not be opened"))?;
    if !file.metadata().is_ok_and(|metadata| metadata.is_file()) {
        return Err(ProviderError::new("config lock is not a regular file"));
    }
    fs2::FileExt::try_lock_exclusive(&file).map_err(|_| {
        ProviderError::new("config is busy or filesystem locking is unavailable; retry the command")
    })?;
    Ok(file)
}

/// Depth-first, context-aware redaction.
///
/// `field` is the key that owns `value`; `in_headers` marks the immediate members of a
/// `headers` map. Route candidate selector lists (`candidates[].keys`) are strings, not
/// maps, so they walk through untouched while `keys[]` entries (key definitions) are
/// redacted further down.
fn redact_node(value: &mut Value, field: Option<&str>, in_headers: bool) {
    match value {
        Value::Object(map) => {
            if map.get("source").and_then(Value::as_str) == Some("inline")
                && map.contains_key("value")
            {
                map.insert("value".to_string(), Value::String(REDACTED.to_string()));
            }
            let names: Vec<String> = map.keys().cloned().collect();
            for name in names {
                let lower = name.to_ascii_lowercase();
                let headers = lower == "headers" || lower == "header";
                let Some(child) = map.get_mut(&name) else {
                    continue;
                };
                if in_headers {
                    *child = Value::String(REDACTED.to_string());
                    continue;
                }
                if lower == "url" || lower == "base_url" || lower == "baseurl" {
                    if let Value::String(raw) = child {
                        *raw = scrub_url_credentials(raw);
                    }
                    continue;
                }
                if SENSITIVE_FIELDS.contains(&lower.as_str()) && !child.is_object() {
                    *child = Value::String(REDACTED.to_string());
                    continue;
                }
                redact_node(child, Some(name.as_str()), headers);
            }
        }
        Value::Array(items) => {
            for item in items {
                redact_node(item, field, in_headers);
            }
        }
        _ => {}
    }
}

fn scrub_url_credentials(raw: &str) -> String {
    let Some(scheme_end) = raw.find("://") else {
        return raw.to_string();
    };
    let (scheme, rest) = raw.split_at(scheme_end + 3);
    let Some(at) = rest.find('@') else {
        return raw.to_string();
    };
    let path_start = rest.find('/').unwrap_or(rest.len());
    if at == 0 || at > path_start {
        return raw.to_string();
    }
    format!("{scheme}{REDACTED}@{}", &rest[at + 1..])
}

struct StrictSeed {
    depth: usize,
}

impl<'de> DeserializeSeed<'de> for StrictSeed {
    type Value = Value;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(StrictVisitor { depth: self.depth })
    }
}

struct StrictVisitor {
    depth: usize,
}

fn too_deep<T, E: de::Error>() -> Result<T, E> {
    Err(de::Error::custom(format!(
        "{MARKER} nesting deeper than {MAX_CONFIG_DEPTH} levels"
    )))
}

fn duplicate<T, E: de::Error>(_key: &str) -> Result<T, E> {
    Err(de::Error::custom(format!(
        "{MARKER} duplicate key (name withheld)"
    )))
}

impl<'de> Visitor<'de> for StrictVisitor {
    type Value = Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a bounded configuration document")
    }

    fn visit_bool<E: de::Error>(self, value: bool) -> Result<Self::Value, E> {
        Ok(Value::Bool(value))
    }

    fn visit_i64<E: de::Error>(self, value: i64) -> Result<Self::Value, E> {
        Ok(Value::from(value))
    }

    fn visit_u64<E: de::Error>(self, value: u64) -> Result<Self::Value, E> {
        Ok(Value::from(value))
    }

    fn visit_f64<E: de::Error>(self, value: f64) -> Result<Self::Value, E> {
        match Number::from_f64(value) {
            Some(number) => Ok(Value::Number(number)),
            None => Err(de::Error::custom(format!(
                "{MARKER} non-finite number is not allowed"
            ))),
        }
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
        Ok(Value::String(value.to_string()))
    }

    fn visit_string<E: de::Error>(self, value: String) -> Result<Self::Value, E> {
        Ok(Value::String(value))
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(Value::Null)
    }

    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(Value::Null)
    }

    fn visit_some<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        if self.depth >= MAX_CONFIG_DEPTH {
            return too_deep();
        }
        StrictSeed {
            depth: self.depth + 1,
        }
        .deserialize(deserializer)
    }

    fn visit_seq<A>(self, mut access: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        if self.depth >= MAX_CONFIG_DEPTH {
            return too_deep();
        }
        let mut items = Vec::new();
        while let Some(item) = access.next_element_seed(StrictSeed {
            depth: self.depth + 1,
        })? {
            items.push(item);
        }
        Ok(Value::Array(items))
    }

    fn visit_map<A>(self, mut access: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        if self.depth >= MAX_CONFIG_DEPTH {
            return too_deep();
        }
        let mut map = Map::new();
        let mut seen: BTreeSet<String> = BTreeSet::new();
        while let Some(key) = access.next_key::<String>()? {
            if !seen.insert(key.clone()) {
                return duplicate(&key);
            }
            let value = access.next_value_seed(StrictSeed {
                depth: self.depth + 1,
            })?;
            map.insert(key, value);
        }
        Ok(Value::Object(map))
    }

    fn visit_enum<A>(self, _access: A) -> Result<Self::Value, A::Error>
    where
        A: de::EnumAccess<'de>,
    {
        Err(de::Error::custom(format!(
            "{MARKER} tagged values are not allowed"
        )))
    }
}

struct StrictDocument(Value);

impl<'de> Deserialize<'de> for StrictDocument {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        StrictSeed { depth: 0 }
            .deserialize(deserializer)
            .map(StrictDocument)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "lll-agent-store-{tag}-{}-{:016x}",
                std::process::id(),
                fastrand::u64(..)
            ));
            fs::create_dir_all(&path).expect("temp dir");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;

                let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o700));
            }
            Self(path)
        }

        fn join(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn sample_json() -> Value {
        serde_json::json!({
            "version": 1,
            "default_route": "primary",
            "providers": [{
                "id": "alpha",
                "protocol": "openai_chat",
                "base_url": "https://alpha.invalid/v1",
                "headers": {
                    "Authorization": "Bearer sk-sample-inline-header",
                    "Content-Type": "application/json"
                },
                "proxy": {
                    "mode": "proxy",
                    "url": "http://user:pass@proxy.invalid:8080",
                    "username": "proxy-user",
                    "password": "proxy-secret"
                },
                "keys": [{
                    "id": "primary",
                    "secret": {"source": "inline", "value": "sk-sample-inline-key"},
                    "enabled": true,
                    "weight": 1,
                    "max_in_flight": 4
                }]
            }],
            "routes": {
                "primary": {
                    "strategy": "ordered",
                    "max_attempts": 2,
                    "total_timeout_millis": 60000,
                    "cooldown_millis": 15000,
                    "max_tokens": 512,
                    "candidates": [{
                        "provider": "alpha",
                        "model": "alpha-small",
                        "keys": ["primary"],
                        "priority": 0,
                        "weight": 1
                    }]
                }
            },
            "network": {}
        })
    }

    fn sample_config() -> ProvidersConfig {
        serde_json::from_value(sample_json()).expect("sample config matches the schema")
    }

    fn write_loose(path: &Path, bytes: &[u8]) {
        fs::write(path, bytes).expect("write fixture");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o644));
        }
    }

    #[test]
    fn json_and_yaml_share_one_schema() {
        let settings = sample_config();
        let json = encode_config(ConfigFormat::Json, &settings).expect("json");
        let yaml = encode_config(ConfigFormat::Yaml, &settings).expect("yaml");
        let from_json = parse_config_bytes(ConfigFormat::Json, &json).expect("json parse");
        let from_yaml = parse_config_bytes(ConfigFormat::Yaml, &yaml).expect("yaml parse");
        assert_eq!(
            redacted_config(&from_json).expect("redacted"),
            redacted_config(&from_yaml).expect("redacted")
        );
        assert_eq!(from_json.providers.len(), 1);
        assert_eq!(from_json.default_route, "primary");
    }

    #[test]
    fn duplicate_keys_are_rejected_at_any_depth() {
        let json = br#"{"version": 1, "version": 2}"#;
        let error = parse_value_bytes(Some(ConfigFormat::Json), json).unwrap_err();
        assert!(
            error.to_string().contains("duplicate key"),
            "unexpected error: {error}"
        );

        let yaml = b"providers:\n  - id: alpha\n    id: beta\n";
        let error = parse_value_bytes(Some(ConfigFormat::Yaml), yaml).unwrap_err();
        assert!(
            error.to_string().contains("duplicate key"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn over_deep_documents_are_rejected() {
        let mut document = String::new();
        for _ in 0..(MAX_CONFIG_DEPTH + 8) {
            document.push_str("{\"a\":");
        }
        document.push_str("1");
        for _ in 0..(MAX_CONFIG_DEPTH + 8) {
            document.push('}');
        }
        let error = parse_value_bytes(Some(ConfigFormat::Json), document.as_bytes()).unwrap_err();
        assert!(
            error.to_string().contains("nesting"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn oversized_documents_are_rejected() {
        let bytes = vec![b' '; MAX_CONFIG_BYTES + 1];
        let error = parse_value_bytes(None, &bytes).unwrap_err();
        assert!(
            error.to_string().contains("larger than"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn unknown_schema_fields_are_rejected() {
        let mut value = sample_json();
        value["providers"][0]["extra_field"] = Value::Bool(true);
        let canonical = serde_json::to_string(&value).expect("json");
        let error = parse_config_bytes(ConfigFormat::Json, canonical.as_bytes()).unwrap_err();
        assert!(
            error.to_string().contains("unknown field"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn parser_errors_do_not_echo_document_content() {
        let document = br#"{"providers": [{"secret": "sk-live-should-never-surface"}"#;
        let error = parse_value_bytes(Some(ConfigFormat::Json), document).unwrap_err();
        assert!(
            !error.to_string().contains("sk-live-should-never-surface"),
            "parser text leaked: {error}"
        );

        let yaml = b"providers:\n  - secret: sk-live-should-never-surface\n   bad: [\n";
        let error = parse_value_bytes(Some(ConfigFormat::Yaml), yaml).unwrap_err();
        assert!(
            !error.to_string().contains("sk-live-should-never-surface"),
            "parser text leaked: {error}"
        );
    }

    #[test]
    fn create_refuses_to_overwrite() {
        let dir = TempDir::new("create");
        let path = dir.join("providers.json");
        let settings = sample_config();
        save_config(&path, &settings, ConfigFormat::Json, &Expectation::Create).expect("first");
        let error = save_config(&path, &settings, ConfigFormat::Json, &Expectation::Create)
            .expect_err("second create must fail");
        assert!(
            error.to_string().contains("refusing to overwrite"),
            "unexpected error: {error}"
        );
        assert_eq!(
            fs::read(&path).expect("readable").len(),
            encode_config(ConfigFormat::Json, &settings)
                .expect("encode")
                .len()
        );
    }

    #[test]
    fn optimistic_replace_rejects_changed_bytes() {
        let dir = TempDir::new("optimistic");
        let path = dir.join("providers.json");
        let settings = sample_config();
        save_config(&path, &settings, ConfigFormat::Json, &Expectation::Create).expect("create");
        let stale = fs::read(&path).expect("read");
        let mut other = settings.clone();
        other.default_route = "primary".to_string();
        other.version = 2;
        save_config(
            &path,
            &other,
            ConfigFormat::Json,
            &Expectation::Replace(stale.clone()),
        )
        .expect("fresh bytes are accepted");
        let error = save_config(
            &path,
            &settings,
            ConfigFormat::Json,
            &Expectation::Replace(stale),
        )
        .expect_err("stale bytes must be rejected");
        assert!(
            error.to_string().contains("changed on disk"),
            "unexpected error: {error}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlink_destination_is_refused() {
        let dir = TempDir::new("symlink");
        let real = dir.join("real.json");
        save_config(
            &real,
            &sample_config(),
            ConfigFormat::Json,
            &Expectation::Create,
        )
        .expect("create");
        let link = dir.join("link.json");
        std::os::unix::fs::symlink(&real, &link).expect("symlink");
        let error = save_config(
            &link,
            &sample_config(),
            ConfigFormat::Json,
            &Expectation::Create,
        )
        .expect_err("symlink must be refused");
        assert!(
            error.to_string().contains("symlink"),
            "unexpected error: {error}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn loose_permissions_with_inline_secret_are_rejected() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new("perms");
        let path = dir.join("providers.json");
        let bytes = encode_config(ConfigFormat::Json, &sample_config()).expect("encode");
        write_loose(&path, &bytes);
        let error = load_config(&path).expect_err("loose permissions must be rejected");
        assert!(
            error.to_string().contains("readable by other users"),
            "unexpected error: {error}"
        );

        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("chmod");
        let (settings, _) = load_config(&path).expect("tight permissions are accepted");
        assert!(has_inline_secret(&settings));
    }

    #[cfg(unix)]
    #[test]
    fn saved_files_are_private() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new("mode");
        let path = dir.join("providers.json");
        save_config(
            &path,
            &sample_config(),
            ConfigFormat::Json,
            &Expectation::Create,
        )
        .expect("create");
        let mode = fs::metadata(&path).expect("metadata").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "unexpected mode {mode:03o}");
    }

    #[test]
    fn redaction_hides_secrets_and_keeps_route_selectors() {
        let redacted = redacted_config(&sample_config()).expect("redacted");
        let provider = &redacted["providers"][0];
        assert_eq!(provider["headers"]["Authorization"], REDACTED);
        assert_eq!(provider["headers"]["Content-Type"], REDACTED);
        assert_eq!(provider["keys"][0]["secret"]["value"], REDACTED);
        assert_eq!(provider["proxy"]["password"], REDACTED);
        assert_eq!(provider["proxy"]["username"], REDACTED);
        assert_eq!(provider["base_url"], "https://alpha.invalid/v1");
        assert_eq!(provider["id"], "alpha");
        assert_eq!(
            redacted["routes"]["primary"]["candidates"][0]["keys"][0],
            "primary"
        );
        assert_eq!(
            redacted["routes"]["primary"]["candidates"][0]["model"],
            "alpha-small"
        );
        let text = redacted.to_string();
        assert!(!text.contains("sk-sample-inline-header"), "{text}");
        assert!(!text.contains("sk-sample-inline-key"), "{text}");
        assert!(!text.contains("proxy-secret"), "{text}");
        assert!(!text.contains("user:pass"), "{text}");
    }
}
