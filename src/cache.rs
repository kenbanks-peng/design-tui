use std::{
    fs,
    io::Write,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

use color_eyre::eyre::{Context, Result};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::catalog::Catalog;

pub const INDEX_TTL_SECONDS: u64 = 24 * 60 * 60;

/// XDG paths must be absolute. Invalid/empty overrides fall back to ~/.cache,
/// including on macOS; never fall back to the platform's native cache folder.
fn cache_root(xdg_cache_home: Option<PathBuf>, home: Option<PathBuf>) -> Option<PathBuf> {
    xdg_cache_home
        .filter(|path| path.is_absolute())
        .or_else(|| {
            home.filter(|path| path.is_absolute())
                .map(|path| path.join(".cache"))
        })
        .map(|path| path.join("design-tui").join("v1"))
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Index {
    pub catalog: Catalog,
    pub checked_at: u64,
    pub etag: Option<String>,
}

impl Index {
    pub fn fresh(&self) -> bool {
        let now = now();
        self.checked_at <= now && now - self.checked_at < INDEX_TTL_SECONDS
    }
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[derive(Clone)]
pub struct Cache {
    root: Option<PathBuf>,
}

impl Cache {
    pub fn new() -> Self {
        Self {
            root: cache_root(
                std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from),
                dirs::home_dir(),
            ),
        }
    }

    #[cfg(test)]
    pub fn at(root: PathBuf) -> Self {
        Self { root: Some(root) }
    }

    pub fn index(&self) -> Option<Index> {
        let bytes = fs::read(self.root.as_ref()?.join("index.json")).ok()?;
        let index: Index = serde_json::from_slice(&bytes).ok()?;
        index.catalog.valid().then_some(index)
    }

    pub fn save_index(&self, index: &Index) -> Result<()> {
        self.save("index.json", &serde_json::to_vec(index)?)
    }

    pub fn document(&self, blob: &str) -> Option<String> {
        fs::read_to_string(self.root.as_ref()?.join(format!("documents/{blob}.md")))
            .ok()
            .filter(|text| !text.is_empty() && text.len() <= 4 * 1024 * 1024)
    }

    pub fn save_document(&self, blob: &str, contents: &str) -> Result<()> {
        self.save(&format!("documents/{blob}.md"), contents.as_bytes())
    }

    fn save(&self, relative: &str, bytes: &[u8]) -> Result<()> {
        let root = self.root.as_ref().ok_or_else(|| {
            color_eyre::eyre::eyre!("No absolute XDG cache directory or home directory available")
        })?;
        let destination = root.join(relative);
        let parent = destination.parent().expect("cache file has a parent");
        fs::create_dir_all(parent).wrap_err("Could not create cache directory")?;
        let mut staged = NamedTempFile::new_in(parent)?;
        staged.write_all(bytes)?;
        staged.persist(destination).map_err(|error| error.error)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::Design;

    fn index() -> Index {
        Index {
            catalog: Catalog {
                revision: "a".repeat(40),
                designs: vec![Design {
                    slug: "test".into(),
                    path: "design-md/test/DESIGN.md".into(),
                    blob: "b".repeat(40),
                }],
            },
            checked_at: now(),
            etag: Some("\"etag\"".into()),
        }
    }

    #[test]
    fn absolute_xdg_override_takes_precedence_over_home() {
        let dir = tempfile::tempdir().unwrap();
        let xdg = dir.path().join("custom-cache");
        let home = dir.path().join("home");
        assert_eq!(
            cache_root(Some(xdg.clone()), Some(home)),
            Some(xdg.join("design-tui/v1"))
        );
        assert_eq!(
            cache_root(Some(xdg.clone()), None),
            Some(xdg.join("design-tui/v1"))
        );
    }

    #[test]
    fn missing_empty_or_relative_xdg_override_uses_dot_cache() {
        let dir = tempfile::tempdir().unwrap();
        for xdg in [
            None,
            Some(PathBuf::new()),
            Some(PathBuf::from("relative/cache")),
        ] {
            assert_eq!(
                cache_root(xdg, Some(dir.path().to_owned())),
                Some(dir.path().join(".cache/design-tui/v1"))
            );
        }
    }

    #[test]
    fn missing_home_and_invalid_xdg_disable_caching() {
        assert_eq!(cache_root(None, None), None);
        assert_eq!(cache_root(Some(PathBuf::from("relative")), None), None);
        assert_eq!(cache_root(None, Some(PathBuf::from("relative-home"))), None);
    }

    #[test]
    fn expires_after_a_day_and_rejects_future_timestamps() {
        let mut index = index();
        assert!(index.fresh());
        index.checked_at = now() - INDEX_TTL_SECONDS;
        assert!(!index.fresh());
        index.checked_at = now() + 100;
        assert!(!index.fresh());
    }

    #[test]
    fn persists_index_and_content_addressed_documents() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache {
            root: Some(dir.path().to_owned()),
        };
        assert!(cache.index().is_none());
        cache.save_index(&index()).unwrap();
        assert_eq!(cache.index().unwrap().etag.as_deref(), Some("\"etag\""));
        cache
            .save_document(&"a".repeat(40), "# Original\r\n")
            .unwrap();
        assert_eq!(
            cache.document(&"a".repeat(40)).as_deref(),
            Some("# Original\r\n")
        );
        assert!(cache.document(&"b".repeat(40)).is_none());
        fs::write(dir.path().join("index.json"), "broken").unwrap();
        assert!(cache.index().is_none());
    }

    #[test]
    fn ignores_cache_with_unsafe_paths() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache {
            root: Some(dir.path().to_owned()),
        };
        let mut index = index();
        index.catalog.designs[0].slug = "../bad".into();
        cache.save_index(&index).unwrap();
        assert!(cache.index().is_none());
    }
}
