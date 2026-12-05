use super::{ProviderError, SecretSource};
use std::fs::File;
use std::io::Read;
use std::path::Path;
use zeroize::Zeroizing;

pub(super) struct Credential(Option<Zeroizing<String>>);

impl Credential {
    pub(super) fn expose(&self) -> Option<&str> {
        self.0.as_ref().map(|value| value.as_str())
    }
}

impl std::fmt::Debug for Credential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Credential(<redacted>)")
    }
}

pub(crate) fn validate_secret(value: &str) -> Result<(), ProviderError> {
    if value.is_empty()
        || value.len() > 16_384
        || value.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(ProviderError::new(
            "credential must be nonempty and contain no whitespace or control characters",
        ));
    }
    Ok(())
}

pub(super) fn resolve(source: &SecretSource, base_dir: &Path) -> Result<Credential, ProviderError> {
    let value = match source {
        SecretSource::None => return Ok(Credential(None)),
        SecretSource::Inline { value } => Zeroizing::new(value.clone()),
        SecretSource::Env { name } => Zeroizing::new(std::env::var(name).map_err(|_| {
            ProviderError::new("credential environment variable is absent or not Unicode")
        })?),
        SecretSource::File { path } => {
            let path = if path.is_absolute() {
                path.clone()
            } else {
                base_dir.join(path)
            };
            let before = std::fs::symlink_metadata(&path)
                .map_err(|_| ProviderError::new("credential file cannot be inspected"))?;
            if !before.is_file() || before.file_type().is_symlink() {
                return Err(ProviderError::new(
                    "credential source must be a regular non-symlink file",
                ));
            }
            let file = File::open(&path)
                .map_err(|_| ProviderError::new("credential file cannot be opened"))?;
            let metadata = file
                .metadata()
                .map_err(|_| ProviderError::new("credential file cannot be inspected"))?;
            if !metadata.is_file() || metadata.len() > 16_386 {
                return Err(ProviderError::new(
                    "credential file is not regular or is too large",
                ));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::{MetadataExt, PermissionsExt};
                if metadata.permissions().mode() & 0o077 != 0 {
                    return Err(ProviderError::new(
                        "credential file must not be accessible to group or others",
                    ));
                }
                if before.ino() != metadata.ino() || before.dev() != metadata.dev() {
                    return Err(ProviderError::new("credential file changed while opening"));
                }
            }
            let mut text = Zeroizing::new(String::new());
            file.take(16_387)
                .read_to_string(&mut text)
                .map_err(|_| ProviderError::new("credential file could not be read as UTF-8"))?;
            if text.len() > 16_386 {
                return Err(ProviderError::new("credential file is too large"));
            }
            // Accept one conventional trailing newline, not arbitrary whitespace.
            if text.ends_with('\n') {
                text.pop();
                if text.ends_with('\r') {
                    text.pop();
                }
            }
            text
        }
    };
    validate_secret(&value)?;
    Ok(Credential(Some(value)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_anonymous_credentials_are_distinct_from_missing_keys() {
        assert!(resolve(&SecretSource::None, Path::new("."))
            .unwrap()
            .expose()
            .is_none());
        assert!(resolve(
            &SecretSource::Inline {
                value: String::new()
            },
            Path::new(".")
        )
        .is_err());
        assert!(validate_secret("header\ninjection").is_err());
        let key = resolve(
            &SecretSource::Inline {
                value: "private-value".into(),
            },
            Path::new("."),
        )
        .unwrap();
        assert_eq!(key.expose(), Some("private-value"));
        assert!(!format!("{key:?}").contains("private-value"));
    }
}
