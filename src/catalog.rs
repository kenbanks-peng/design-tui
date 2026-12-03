use std::time::Duration;

use color_eyre::eyre::{Context, Result, bail, eyre};
use reqwest::{StatusCode, blocking::Client};
use serde::{Deserialize, Serialize};

use crate::cache::{self, Cache, Index};

const TREE_URL: &str =
    "https://api.github.com/repos/VoltAgent/awesome-design-md/git/trees/main?recursive=1";
const RAW_URL: &str = "https://raw.githubusercontent.com/VoltAgent/awesome-design-md";
const MAX_DOCUMENT_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Design {
    pub slug: String,
    pub path: String,
    pub blob: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Catalog {
    pub revision: String,
    pub designs: Vec<Design>,
}

#[derive(Deserialize)]
struct Tree {
    sha: String,
    #[serde(default)]
    truncated: bool,
    tree: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    path: String,
    #[serde(rename = "type")]
    kind: String,
    sha: String,
}

fn valid_hash(hash: &str) -> bool {
    hash.len() == 40 && hash.bytes().all(|b| b.is_ascii_hexdigit())
}

fn safe_slug(slug: &str) -> bool {
    !slug.is_empty()
        && !matches!(slug, "." | "..")
        && slug
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

impl Catalog {
    pub fn valid(&self) -> bool {
        valid_hash(&self.revision)
            && !self.designs.is_empty()
            && self.designs.iter().all(|d| {
                safe_slug(&d.slug)
                    && valid_hash(&d.blob)
                    && d.path.split('/').count() == 3
                    && d.path.starts_with(&format!("design-md/{}/", d.slug))
                    && d.path
                        .rsplit('/')
                        .next()
                        .is_some_and(|name| name.eq_ignore_ascii_case("design.md"))
            })
    }
    fn from_tree(tree: Tree) -> Result<Self> {
        if tree.truncated {
            bail!("GitHub returned an incomplete catalogue; try again later.");
        }
        // Pin previews and installs to the same repository snapshot as the catalogue.
        if !valid_hash(&tree.sha) {
            bail!("GitHub returned an invalid repository revision.");
        }
        let mut designs: Vec<_> = tree
            .tree
            .into_iter()
            .filter_map(|entry| {
                let parts: Vec<_> = entry.path.split('/').collect();
                if entry.kind != "blob"
                    || !valid_hash(&entry.sha)
                    || parts.len() != 3
                    || parts[0] != "design-md"
                    || !parts[2].eq_ignore_ascii_case("design.md")
                    || parts[1].is_empty()
                    || !parts[1]
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
                    || matches!(parts[1], "." | "..")
                {
                    return None;
                }
                Some(Design {
                    slug: parts[1].to_owned(),
                    path: entry.path,
                    blob: entry.sha,
                })
            })
            .collect();
        designs.sort_unstable_by_key(|design| design.slug.to_lowercase());
        designs.dedup_by(|a, b| a.slug == b.slug);
        if designs.is_empty() {
            bail!("No design files found in the upstream repository.");
        }
        Ok(Self {
            revision: tree.sha,
            designs,
        })
    }
}

pub struct CatalogLoad {
    pub catalog: Catalog,
    pub notice: String,
}

#[derive(Clone)]
pub struct Source {
    client: Client,
    cache: Cache,
}

impl Source {
    pub fn new() -> Result<Self> {
        Ok(Self {
            cache: Cache::new(),
            client: Client::builder()
                .user_agent(concat!("design-tui/", env!("CARGO_PKG_VERSION")))
                .connect_timeout(Duration::from_secs(5))
                .timeout(Duration::from_secs(20))
                .build()
                .wrap_err("Could not create the HTTP client")?,
        })
    }

    pub fn cached_document(&self, design: &Design) -> Option<String> {
        self.cache.document(&design.blob)
    }

    pub fn cached_catalog(&self) -> Option<Index> {
        self.cache.index()
    }

    /// Revalidate expired indexes with ETag; keep a usable index on network failure.
    pub fn catalog(&self, refresh: bool) -> Result<CatalogLoad> {
        self.load_catalog(refresh, TREE_URL)
    }

    fn load_catalog(&self, refresh: bool, url: &str) -> Result<CatalogLoad> {
        let cached = self.cache.index();
        if !refresh
            && let Some(index) = &cached
            && index.fresh()
        {
            return Ok(CatalogLoad {
                catalog: index.catalog.clone(),
                notice: "Catalogue cached · r to reindex".into(),
            });
        }
        match self.fetch_catalog_at(cached.as_ref(), url) {
            Ok(index) => {
                let notice = match self.cache.save_index(&index) {
                    Ok(()) => "Catalogue up to date · cached for 24 hours".into(),
                    Err(error) => {
                        format!("Catalogue updated, but cache could not be saved: {error}")
                    }
                };
                Ok(CatalogLoad {
                    catalog: index.catalog,
                    notice,
                })
            }
            Err(error) => match cached {
                Some(index) => Ok(CatalogLoad {
                    catalog: index.catalog,
                    notice: format!("Using cached catalogue · refresh failed: {error}"),
                }),
                None => Err(error),
            },
        }
    }

    fn fetch_catalog_at(&self, cached: Option<&Index>, url: &str) -> Result<Index> {
        let mut request = self.client.get(url);
        if let Some(etag) = cached.and_then(|index| index.etag.as_ref()) {
            request = request.header(reqwest::header::IF_NONE_MATCH, etag);
        }
        // Only send credentials to api.github.com, never to the raw file host.
        if url == TREE_URL
            && let Ok(token) = std::env::var("GITHUB_TOKEN")
            && !token.is_empty()
        {
            request = request.bearer_auth(token);
        }
        let response = request
            .send()
            .wrap_err("Could not reach GitHub; check your internet connection")?;
        if response.status() == StatusCode::NOT_MODIFIED {
            let mut index = cached
                .cloned()
                .ok_or_else(|| eyre!("GitHub returned 304 without a cached catalogue"))?;
            index.checked_at = cache::now();
            return Ok(index);
        }
        if matches!(
            response.status(),
            StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS
        ) {
            bail!(
                "GitHub denied the catalogue request ({}). You may have hit its rate limit; wait or set GITHUB_TOKEN.",
                response.status()
            );
        }
        let response = response
            .error_for_status()
            .wrap_err("Could not load the GitHub catalogue")?;
        let etag = response
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let tree: Tree = response
            .json()
            .wrap_err("Could not read the GitHub catalogue")?;
        Ok(Index {
            catalog: Catalog::from_tree(tree)?,
            checked_at: cache::now(),
            etag,
        })
    }

    pub fn document(&self, revision: &str, design: &Design) -> Result<String> {
        if let Some(contents) = self.cache.document(&design.blob) {
            return Ok(contents);
        }
        let contents = self.document_at(&format!("{RAW_URL}/{revision}/{}", design.path))?;
        // Cache failures should never prevent installing an otherwise valid document.
        let _ = self.cache.save_document(&design.blob, &contents);
        Ok(contents)
    }

    fn document_at(&self, url: &str) -> Result<String> {
        use std::io::Read;
        let response = self
            .client
            .get(url)
            .send()
            .wrap_err("Could not download this design; check your internet connection")?
            .error_for_status()
            .wrap_err("Could not download this design")?;
        let mut bytes = Vec::new();
        response
            .take(MAX_DOCUMENT_BYTES + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_DOCUMENT_BYTES {
            bail!("Design document exceeds the 4 MiB size limit.");
        }
        if bytes.is_empty() {
            bail!("The downloaded design is empty.");
        }
        String::from_utf8(bytes).map_err(|e| eyre!("Design is not valid UTF-8: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(entries: &str) -> Tree {
        serde_json_for_test(entries)
    }

    fn serde_json_for_test(entries: &str) -> Tree {
        let mut value: serde_json::Value = serde_json::from_str(&format!(
            r#"{{"sha":"{}","tree":[{entries}]}}"#,
            "a".repeat(40)
        ))
        .unwrap();
        for entry in value["tree"].as_array_mut().unwrap() {
            entry["sha"] = serde_json::Value::String("b".repeat(40));
        }
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn discovers_only_safe_design_files_and_sorts() {
        let catalog = Catalog::from_tree(tree(
            r#"
            {"path":"design-md/zeta/DESIGN.md","type":"blob"},
            {"path":"design-md/alpha/design.md","type":"blob"},
            {"path":"README.md","type":"blob"},
            {"path":"design-md/../DESIGN.md","type":"blob"},
            {"path":"design-md/no space/DESIGN.md","type":"blob"},
            {"path":"design-md/folder/DESIGN.md","type":"tree"},
            {"path":"design-md/nested/sub/DESIGN.md","type":"blob"}
        "#,
        ))
        .unwrap();
        assert_eq!(
            catalog
                .designs
                .iter()
                .map(|d| d.slug.as_str())
                .collect::<Vec<_>>(),
            ["alpha", "zeta"]
        );
    }

    #[test]
    fn rejects_truncated_empty_and_invalid_revisions() {
        let mut incomplete = tree("");
        incomplete.truncated = true;
        assert!(Catalog::from_tree(incomplete).is_err());
        assert!(Catalog::from_tree(tree("")).is_err());
        let mut invalid = tree("");
        invalid.sha = "main".into();
        assert!(Catalog::from_tree(invalid).is_err());
    }

    fn serve(status: &str, body: Vec<u8>) -> String {
        use std::{
            io::{Read, Write},
            net::TcpListener,
        };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let status = status.to_owned();
        std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = [0; 4096];
            assert!(socket.read(&mut request).unwrap() > 0);
            write!(
                socket,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .unwrap();
            let _ = socket.write_all(&body);
        });
        url
    }

    #[test]
    fn downloads_without_changing_bytes() {
        let text = "---\r\nlicense: keep me\r\n---\r\n# Café\n";
        let url = serve("200 OK", text.as_bytes().to_vec());
        assert_eq!(Source::new().unwrap().document_at(&url).unwrap(), text);
    }

    #[test]
    fn rejects_http_errors_empty_invalid_and_oversized_documents() {
        let source = Source::new().unwrap();
        for (status, body) in [
            ("404 Not Found", b"not found".to_vec()),
            ("200 OK", vec![]),
            ("200 OK", vec![0xff]),
            ("200 OK", vec![b'x'; MAX_DOCUMENT_BYTES as usize + 1]),
        ] {
            assert!(source.document_at(&serve(status, body)).is_err());
        }
    }
    #[test]
    fn conditional_reindex_keeps_catalogue_on_304_and_finds_new_designs() {
        use std::{
            io::{Read, Write},
            net::TcpListener,
        };
        let old = Catalog::from_tree(tree(
            r#"{"path":"design-md/alpha/DESIGN.md","type":"blob"}"#,
        ))
        .unwrap();
        let index = Index {
            catalog: old,
            checked_at: 1,
            etag: Some("\"old\"".into()),
        };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let worker = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = [0; 4096];
            let n = socket.read(&mut request).unwrap();
            let request = String::from_utf8_lossy(&request[..n]).to_lowercase();
            assert!(request.contains("if-none-match: \"old\""));
            assert!(!request.contains("authorization:"));
            socket
                .write_all(b"HTTP/1.1 304 Not Modified\r\nConnection: close\r\n\r\n")
                .unwrap();
        });
        let source = Source::new().unwrap();
        let unchanged = source.fetch_catalog_at(Some(&index), &url).unwrap();
        worker.join().unwrap();
        assert_eq!(unchanged.catalog.designs, index.catalog.designs);
        assert!(unchanged.fresh());

        let added = tree(
            r#"
            {"path":"design-md/alpha/DESIGN.md","type":"blob"},
            {"path":"design-md/beta/DESIGN.md","type":"blob"}
        "#,
        );
        let body = serde_json::json!({
            "sha": added.sha, "tree": added.tree.into_iter().map(|entry|
                serde_json::json!({"path": entry.path, "type": entry.kind, "sha": entry.sha})
            ).collect::<Vec<_>>()
        });
        let updated = source
            .fetch_catalog_at(
                Some(&index),
                &serve("200 OK", body.to_string().into_bytes()),
            )
            .unwrap();
        assert_eq!(updated.catalog.designs.len(), 2);
        assert_eq!(updated.catalog.designs[1].slug, "beta");
    }
    #[test]
    fn uses_fresh_cache_and_falls_back_to_stale_cache_when_offline() {
        let dir = tempfile::tempdir().unwrap();
        let mut source = Source::new().unwrap();
        source.cache = Cache::at(dir.path().to_owned());
        let mut index = Index {
            catalog: Catalog::from_tree(tree(
                r#"{"path":"design-md/alpha/DESIGN.md","type":"blob"}"#,
            ))
            .unwrap(),
            checked_at: cache::now(),
            etag: None,
        };
        source.cache.save_index(&index).unwrap();
        // Fresh indexes require no HTTP request at all.
        let fresh = source.load_catalog(false, "not a URL").unwrap();
        assert!(fresh.notice.contains("cached"));
        // Forced refresh attempts the request, but preserves the cache on failure.
        let forced = source.load_catalog(true, "not a URL").unwrap();
        assert!(forced.notice.contains("refresh failed"));
        index.checked_at = 1;
        source.cache.save_index(&index).unwrap();
        let offline = source.load_catalog(false, "not a URL").unwrap();
        assert_eq!(offline.catalog.designs, index.catalog.designs);
        assert!(offline.notice.contains("refresh failed"));
        assert_eq!(source.cache.index().unwrap().checked_at, 1);
        // No cache + no network is an error, not an empty catalogue.
        let empty = tempfile::tempdir().unwrap();
        source.cache = Cache::at(empty.path().to_owned());
        assert!(source.load_catalog(false, "not a URL").is_err());
    }

    #[test]
    fn unchanged_documents_are_reused_across_repository_revisions() {
        let dir = tempfile::tempdir().unwrap();
        let mut source = Source::new().unwrap();
        source.cache = Cache::at(dir.path().to_owned());
        let design = Design {
            slug: "alpha".into(),
            path: "design-md/alpha/DESIGN.md".into(),
            blob: "b".repeat(40),
        };
        source
            .cache
            .save_document(&design.blob, "# Cached design\r\n")
            .unwrap();
        assert_eq!(
            source.document(&"a".repeat(40), &design).unwrap(),
            "# Cached design\r\n"
        );
        assert_eq!(
            source.document(&"c".repeat(40), &design).unwrap(),
            "# Cached design\r\n"
        );
    }
}
