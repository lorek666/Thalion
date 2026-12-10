use std::path::Path;

use rusqlite::{Connection, OptionalExtension, params, types::ValueRef};
use serde::{Deserialize, Serialize};

use super::{StoreError, lock_database_open, open_and_migrate};

/// A language the desktop ships translations for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UiLanguage {
    #[serde(rename = "en")]
    English,
    #[serde(rename = "zh-CN")]
    Chinese,
}

impl UiLanguage {
    /// Project a system locale onto a language shipped by the application.
    pub fn from_locale(raw: &str) -> Option<Self> {
        let language = raw.trim().split(['-', '_', '.', '@']).next()?;
        if language.is_empty() {
            None
        } else if language.eq_ignore_ascii_case("zh") {
            Some(Self::Chinese)
        } else {
            Some(Self::English)
        }
    }

    /// Canonical tag used by both translation catalogs and model replies.
    pub fn tag(self) -> &'static str {
        match self {
            Self::English => "en",
            Self::Chinese => "zh-CN",
        }
    }
}

/// Unsupported records are opaque and cannot be replaced by this client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "locale", rename_all = "snake_case")]
pub enum SavedLanguage {
    Missing,
    Present(UiLanguage),
    Unsupported,
}

/// A settings-only connection; it does not own or recover agent tasks.
pub struct LanguagePreferences {
    conn: Connection,
}

impl LanguagePreferences {
    /// Open preferences under the home chosen by the native host.
    pub fn open_at(home: &Path) -> Result<Self, StoreError> {
        let _opening = lock_database_open(home)?;
        let (conn, _) = open_and_migrate(home)?;
        Ok(Self { conn })
    }

    /// Return a typed selection, never the raw bytes of an unsupported record.
    pub fn read(&self) -> Result<SavedLanguage, StoreError> {
        let record = self
            .conn
            .query_row(
                "SELECT record_version, locale FROM ui_language_preference WHERE id = 1",
                [],
                |row| {
                    Ok(match (row.get_ref(0)?, row.get_ref(1)?) {
                        (ValueRef::Integer(1), ValueRef::Text(b"en")) => {
                            SavedLanguage::Present(UiLanguage::English)
                        }
                        (ValueRef::Integer(1), ValueRef::Text(b"zh-CN")) => {
                            SavedLanguage::Present(UiLanguage::Chinese)
                        }
                        _ => SavedLanguage::Unsupported,
                    })
                },
            )
            .optional()?;
        Ok(record.unwrap_or(SavedLanguage::Missing))
    }

    /// Save only if the expected v1 value still matches, or insert into an empty slot.
    pub fn compare_and_swap(
        &self,
        expected: Option<UiLanguage>,
        next: UiLanguage,
    ) -> Result<bool, StoreError> {
        let changed = match expected {
            Some(previous) => self.conn.execute(
                "UPDATE ui_language_preference SET locale = ?1
                 WHERE id = 1 AND record_version = 1 AND locale = ?2",
                params![next.tag(), previous.tag()],
            )?,
            None => self.conn.execute(
                "INSERT INTO ui_language_preference (id, record_version, locale) VALUES (1, 1, ?1)
                 ON CONFLICT(id) DO NOTHING",
                [next.tag()],
            )?,
        };
        Ok(changed == 1)
    }
}

#[cfg(test)]
mod tests;
