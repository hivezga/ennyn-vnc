//! Changing `config.toml` from the settings window or `setup` while keeping the user's
//! comments and layout. A key set to its default is removed, so the file stays short.

use std::path::Path;

use anyhow::{Context, Result};
use toml_edit::{Array, DocumentMut, Item, Value, value};

/// `config.toml` as text, ready to change and save.
pub struct ConfigFile {
    doc: DocumentMut,
}

impl ConfigFile {
    pub fn load(dir: &Path) -> Result<Self> {
        let path = dir.join("config.toml");
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        Self::parse(&text)
    }

    pub fn parse(text: &str) -> Result<Self> {
        Ok(Self {
            doc: text.parse().context("config.toml is not valid TOML")?,
        })
    }

    /// Checks the result still loads as settings, then writes it.
    pub fn save(&self, dir: &Path) -> Result<()> {
        let text = self.doc.to_string();
        toml::from_str::<crate::config::Settings>(&text).context("the new settings")?;
        crate::config::ensure_dir(dir)?;
        crate::config::write_private(&dir.join("config.toml"), text.as_bytes())
    }

    pub fn text(&self) -> String {
        self.doc.to_string()
    }

    /// Sets a top-level `key`; `None` removes it (back to the default).
    pub fn set_str(&mut self, key: &str, v: Option<&str>) {
        match v {
            Some(v) => self.doc[key] = value(v),
            None => {
                self.doc.remove(key);
            }
        }
    }

    /// Sets a boolean, removing it when it equals `default`.
    pub fn set_bool(&mut self, key: &str, v: bool, default: bool) {
        if v == default {
            self.doc.remove(key);
        } else {
            self.doc[key] = value(v);
        }
    }

    /// Sets a list of strings; an empty list removes the key.
    pub fn set_list(&mut self, key: &str, items: &[String]) {
        if items.is_empty() {
            self.doc.remove(key);
            return;
        }
        let mut a = Array::new();
        for i in items {
            a.push(i.as_str());
        }
        self.doc[key] = Item::Value(Value::Array(a));
    }

    /// Sets `[table] key`; `None` removes it.
    pub fn set_table_str(&mut self, table: &str, key: &str, v: Option<&str>) {
        match v {
            Some(v) => {
                if !self.doc.contains_table(table) {
                    self.doc[table] = toml_edit::table();
                }
                self.doc[table][key] = value(v);
            }
            None => {
                if let Some(t) = self.doc.get_mut(table).and_then(Item::as_table_mut) {
                    t.remove(key);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_comments_and_drops_defaults() {
        let mut c = ConfigFile::parse(
            "# my notes\noutput = \"DP-3\" # the big one\ninput = false\n\n[keyboard]\nlayout = \"latam\"\n",
        )
        .unwrap();
        c.set_str("output", Some("DP-1"));
        c.set_bool("input", true, true);
        c.set_bool("approve", true, false);
        c.set_list("rfb_listen", &["[::]:5900".into()]);
        c.set_table_str("keyboard", "variant", Some("deadtilde"));
        let t = c.text();
        assert!(t.starts_with("# my notes\n"), "{t}");
        assert!(t.contains("output = \"DP-1\""), "{t}");
        assert!(!t.contains("input"), "{t}");
        assert!(t.contains("approve = true"), "{t}");
        assert!(t.contains("rfb_listen = [\"[::]:5900\"]"), "{t}");
        assert!(t.contains("layout = \"latam\""), "{t}");
        assert!(t.contains("variant = \"deadtilde\""), "{t}");
        let s: crate::config::Settings = toml::from_str(&t).unwrap();
        assert!(s.approve && s.input);
        c.set_list("rfb_listen", &[]);
        c.set_str("output", None);
        assert!(!c.text().contains("rfb_listen") && !c.text().contains("output"));
    }

    #[test]
    fn refuses_to_save_settings_that_do_not_load() {
        let dir = std::env::temp_dir().join(format!("ennyn-cfgedit-{}", std::process::id()));
        let mut c = ConfigFile::parse("").unwrap();
        c.set_str("desktop", Some("windows"));
        assert!(c.save(&dir).is_err());
        c.set_str("desktop", Some("kde"));
        c.save(&dir).unwrap();
        let s = crate::config::Settings::load(&dir).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(s.desktop, Some(crate::backend::Desktop::Kde));
    }
}
