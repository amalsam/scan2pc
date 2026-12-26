//! The little that is remembered between runs.

use std::{fs, io, path::PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
pub struct Settings {
    pub folder: PathBuf,
}

impl Settings {
    /// Falls back to `Downloads/scan2pc` if there is nothing usable saved.
    #[must_use]
    pub fn load() -> Self {
        let saved = path()
            .and_then(|path| fs::read_to_string(path).ok())
            .and_then(|text| serde_json::from_str(&text).ok());
        saved.unwrap_or_else(|| Self {
            folder: default_folder(),
        })
    }

    /// # Errors
    /// If the settings file cannot be written.
    pub fn save(&self) -> io::Result<()> {
        let path = path().ok_or(io::ErrorKind::NotFound)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, serde_json::to_string_pretty(self)?)
    }
}

fn path() -> Option<PathBuf> {
    let dirs = directories::ProjectDirs::from("", "", "scan2pc")?;
    Some(dirs.config_dir().join("settings.json"))
}

fn default_folder() -> PathBuf {
    directories::UserDirs::new()
        .map(|dirs| match dirs.download_dir() {
            Some(downloads) => downloads.to_owned(),
            None => dirs.home_dir().join("Downloads"),
        })
        .unwrap_or_default()
        .join("scan2pc")
}
