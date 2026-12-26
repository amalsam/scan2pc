//! Turning untrusted names and bytes into files in the receive folder.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use tokio::io::{AsyncSeekExt as _, AsyncWriteExt as _};

use crate::secret::Secret;

/// Leaves room for " (123)" within the 255 units that file systems allow.
const MAX_NAME_BYTES: usize = 200;
const PART_SUFFIX: &str = ".scan2pc-part";

/// A single file name that is valid on Windows and cannot leave its folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileName(String);

impl FileName {
    /// Builds a safe name out of whatever the phone sent.
    #[must_use]
    pub fn sanitize(raw: &str) -> Self {
        let last = raw.rsplit(['/', '\\']).next().unwrap_or_default();
        let cleaned: String = last
            .chars()
            .map(|c| match c {
                '<' | '>' | ':' | '"' | '|' | '?' | '*' => '_',
                c if c.is_control() || is_direction_override(c) => '_',
                c => c,
            })
            .collect();
        // Windows silently drops trailing dots and spaces.
        let cleaned = cleaned.trim().trim_end_matches(['.', ' ']);
        if cleaned.is_empty() {
            return Self("file".to_owned());
        }

        let (stem, extension) = split_extension(cleaned);
        let extension = if extension.len() > 32 { "" } else { extension };
        let stem = truncate(stem, MAX_NAME_BYTES - extension.len()).trim_end_matches(['.', ' ']);
        // "CON.tar.gz" is as reserved as "CON" is.
        let device = stem.split('.').next().unwrap_or_default().trim_end();
        let prefix = if is_reserved(device) { "_" } else { "" };
        Self(format!("{prefix}{stem}{extension}"))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// `photo.jpg`, then `photo (1).jpg`, `photo (2).jpg` and so on.
    fn candidates(&self) -> impl Iterator<Item = String> {
        let (stem, extension) = split_extension(&self.0);
        std::iter::once(self.0.clone())
            .chain((1_u32..).map(move |n| format!("{stem} ({n}){extension}")))
    }
}

/// The extension includes its dot, and is empty for names like `.profile`.
fn split_extension(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(dot) if dot > 0 => name.split_at(dot),
        _ => (name, ""),
    }
}

fn truncate(text: &str, max_bytes: usize) -> &str {
    &text[..text.floor_char_boundary(max_bytes)]
}

/// Characters that can make `gpj.exe` read as `exe.jpg`.
const fn is_direction_override(c: char) -> bool {
    matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

fn is_reserved(stem: &str) -> bool {
    let upper = stem.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    upper
        .strip_prefix("COM")
        .or_else(|| upper.strip_prefix("LPT"))
        .is_some_and(|rest| {
            let mut chars = rest.chars();
            matches!(chars.next(), Some('0'..='9' | '¹' | '²' | '³')) && chars.next().is_none()
        })
}

/// A file being received. It is deleted on drop unless it was finished.
#[derive(Debug)]
pub struct PartFile {
    /// `None` only while finishing or dropping.
    file: Option<tokio::fs::File>,
    path: PathBuf,
    written: u64,
    /// Set while a write is under way, so that a cancelled write is redone
    /// from the last known good position.
    interrupted: bool,
}

impl PartFile {
    /// Creates the folder if needed, and an empty partial file in it.
    ///
    /// # Errors
    /// If the folder or the file cannot be created.
    pub async fn create(folder: &Path) -> io::Result<Self> {
        tokio::fs::create_dir_all(folder).await?;
        let path = folder.join(format!("{}{PART_SUFFIX}", Secret::random().as_str()));
        let file = tokio::fs::File::create_new(&path).await?;
        Ok(Self {
            file: Some(file),
            path,
            written: 0,
            interrupted: false,
        })
    }

    #[must_use]
    pub const fn written(&self) -> u64 {
        self.written
    }

    /// Adds bytes to the end.
    ///
    /// # Errors
    /// If the disk refuses the write, for example because it is full.
    pub async fn append(&mut self, bytes: &[u8]) -> io::Result<()> {
        let file = self.file.as_mut().ok_or(io::ErrorKind::NotFound)?;
        if self.interrupted {
            file.seek(io::SeekFrom::Start(self.written)).await?;
        }
        self.interrupted = true;
        file.write_all(bytes).await?;
        // Tokio reports a failed write only on the next call or on flush.
        file.flush().await?;
        self.interrupted = false;
        self.written += bytes.len() as u64;
        Ok(())
    }

    /// Gives the file its real name, without replacing any existing file.
    ///
    /// # Errors
    /// If the file cannot be renamed.
    pub async fn finish(mut self, name: &FileName) -> io::Result<PathBuf> {
        if let Some(file) = self.file.take() {
            drop(file.into_std().await);
        }
        let name = name.clone();
        tokio::task::spawn_blocking(move || {
            let folder = self.path.parent().unwrap_or(Path::new(".")).to_owned();
            for candidate in name.candidates() {
                let target = folder.join(candidate);
                // Claiming the name first keeps two phones from sharing it.
                match fs::File::create_new(&target) {
                    Ok(claim) => drop(claim),
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(error) => return Err(error),
                }
                if let Err(error) = fs::rename(&self.path, &target) {
                    let _ = fs::remove_file(&target);
                    return Err(error);
                }
                return Ok(target);
            }
            Err(io::ErrorKind::AlreadyExists.into())
        })
        .await?
    }
}

impl Drop for PartFile {
    fn drop(&mut self) {
        self.file.take();
        // After `finish` there is nothing left at this path.
        let _ = fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean(raw: &str) -> String {
        FileName::sanitize(raw).0
    }

    #[test]
    fn names_cannot_leave_the_folder() {
        assert_eq!(clean("../../etc/passwd"), "passwd");
        assert_eq!(clean(r"..\..\Windows\evil.dll"), "evil.dll");
        assert_eq!(clean(r"C:\boot.ini"), "boot.ini");
        assert_eq!(clean(".."), "file");
        assert_eq!(clean("a/"), "file");
        assert_eq!(clean(""), "file");
    }

    #[test]
    fn names_are_valid_on_windows() {
        assert_eq!(clean("a:b?.txt"), "a_b_.txt");
        assert_eq!(clean("photo.jpg:stream"), "photo.jpg_stream");
        assert_eq!(clean("trailing. . "), "trailing");
        assert_eq!(clean("con"), "_con");
        assert_eq!(clean("NUL.tar.gz"), "_NUL.tar.gz");
        assert_eq!(clean("com1.txt"), "_com1.txt");
        assert_eq!(clean("console.txt"), "console.txt");
        assert_eq!(clean("tab\there"), "tab_here");
        assert_eq!(clean("photo\u{202e}gpj.exe"), "photo_gpj.exe");
    }

    #[test]
    fn ordinary_and_unicode_names_survive() {
        assert_eq!(clean("IMG_0001.HEIC"), "IMG_0001.HEIC");
        assert_eq!(clean("കൗതുകം 🎬.mov"), "കൗതുകം 🎬.mov");
        assert_eq!(clean(".profile"), ".profile");
    }

    #[test]
    fn long_names_keep_their_extension() {
        let name = clean(&format!("{}.mov", "ക".repeat(300)));
        assert!(name.len() <= MAX_NAME_BYTES);
        assert!(Path::new(&name).extension().is_some_and(|e| e == "mov"));
    }

    #[tokio::test]
    async fn finishing_never_replaces_a_file() {
        let dir = tempfile::tempdir().expect("temp dir");
        let name = FileName::sanitize("image.jpg");
        for content in ["one", "two", "three"] {
            let mut part = PartFile::create(dir.path()).await.expect("create");
            part.append(content.as_bytes()).await.expect("append");
            part.finish(&name).await.expect("finish");
        }
        let read = |name| fs::read_to_string(dir.path().join(name)).expect("read");
        assert_eq!(read("image.jpg"), "one");
        assert_eq!(read("image (1).jpg"), "two");
        assert_eq!(read("image (2).jpg"), "three");
        assert_eq!(fs::read_dir(dir.path()).expect("list").count(), 3);
    }

    #[tokio::test]
    async fn dropping_removes_the_partial_file() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut part = PartFile::create(dir.path()).await.expect("create");
        part.append(b"half").await.expect("append");
        drop(part);
        assert_eq!(fs::read_dir(dir.path()).expect("list").count(), 0);
    }

    #[tokio::test]
    async fn an_interrupted_write_is_redone_in_place() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut part = PartFile::create(dir.path()).await.expect("create");
        part.append(b"good").await.expect("append");
        // As if a write had stopped halfway because its connection was dropped.
        let file = part.file.as_mut().expect("open");
        file.write_all(b"ha").await.expect("write");
        file.flush().await.expect("flush");
        part.interrupted = true;

        part.append(b"half").await.expect("append");
        let path = part
            .finish(&FileName::sanitize("a.txt"))
            .await
            .expect("finish");
        assert_eq!(fs::read_to_string(path).expect("read"), "goodhalf");
    }
}
