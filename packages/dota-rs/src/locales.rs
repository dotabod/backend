//! Loads the chat translations from a folder and notices changed files. Port of
//! `setupTranslations` in `index.ts`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use std::{fs, io};

use dotabod_common::i18n::I18n;
use dotabod_common::{log, Object};
use serde_json::json;

pub const CHECK_EVERY: Duration = Duration::from_secs(5);

pub struct Locales {
    folder: PathBuf,
    resources: Object,
    changed: HashMap<String, SystemTime>,
}

impl Locales {
    /// Fails if the folder cannot be read. A single broken file is skipped, and that language
    /// then falls back to English.
    pub fn load(folder: impl Into<PathBuf>) -> io::Result<Self> {
        let folder = folder.into();
        let mut locales = Self { folder, resources: Object::new(), changed: HashMap::new() };
        fs::read_dir(&locales.folder)?;
        locales.update();
        Ok(locales)
    }

    pub fn translations(&self) -> I18n {
        I18n::new(&self.resources)
    }

    /// Reads the files that changed since the last call. Returns whether there were any.
    pub fn update(&mut self) -> bool {
        let mut updated = false;
        for entry in fs::read_dir(&self.folder).into_iter().flatten().flatten() {
            let language = entry.file_name().to_string_lossy().into_owned();
            let path = entry.path().join("translation.json");
            let Ok(changed) = fs::metadata(&path).and_then(|file| file.modified()) else {
                continue;
            };
            if self.changed.insert(language.clone(), changed) == Some(changed) {
                continue;
            }
            // A file that is still being written keeps the old text until the next change.
            match read(&path) {
                Ok(messages) => {
                    self.resources.insert(language, messages.into());
                    updated = true;
                }
                Err(error) => {
                    let fields = json!({ "error": error.to_string(), "filePath": path });
                    log::info("Translation error on reloading", fields);
                }
            }
        }
        updated
    }
}

fn read(path: &Path) -> io::Result<Object> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn reads_changed_files_again_and_survives_a_broken_one() {
        let folder = std::env::temp_dir().join(format!("dotabod-locales-{}", std::process::id()));
        let write = |language: &str, text: &str, seconds: u64| {
            let path = folder.join(language).join("translation.json");
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
            let at = SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
            fs::File::options().write(true).open(&path).unwrap().set_modified(at).unwrap();
        };
        write("en", r#"{"hi":"Hello"}"#, 1);
        write("de-DE", "{", 1);
        let mut locales = Locales::load(&folder).unwrap();
        let hi = |locales: &Locales| locales.translations().t("de-DE", "hi", &Value::Null);
        assert_eq!(hi(&locales), "Hello");
        assert!(!locales.update());
        write("de-DE", r#"{"hi":"Hallo"}"#, 2);
        assert!(locales.update());
        assert_eq!(hi(&locales), "Hallo");
        write("de-DE", "{", 3);
        assert!(!locales.update());
        assert_eq!(hi(&locales), "Hallo");
        fs::remove_dir_all(&folder).unwrap();
        assert!(Locales::load(&folder).is_err());
    }
}
