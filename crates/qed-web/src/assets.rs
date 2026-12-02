//! Static files from `web/static`, embedded in the binary. Each file is served at a hashed name
//! (`/static/site.3f2a9c1e.css`) with a year-long immutable cache, and at its plain name with a
//! short cache for links that must not change (the IndexNow key, licences).

use std::collections::HashMap;

use rust_embed::RustEmbed;

#[derive(RustEmbed)]
#[folder = "../../web/static/"]
struct Static;

/// One embedded file.
#[derive(Debug, Clone)]
pub struct Asset {
    pub bytes: Vec<u8>,
    pub mime: String,
    pub hashed: String,
}

/// All embedded files by plain name, and the plain name of each hashed name.
#[derive(Debug, Default)]
pub struct Assets {
    by_name: HashMap<String, Asset>,
    by_hashed: HashMap<String, String>,
}

impl Assets {
    /// Load and hash every embedded file.
    pub fn load() -> Assets {
        let mut a = Assets::default();
        let mut names: Vec<String> = Static::iter().map(|n| n.to_string()).collect();
        // Stylesheets last, so that the URLs they reference can be rewritten to hashed names.
        names.sort_by_key(|n| (n.ends_with(".css"), n.clone()));
        for name in names {
            let Some(file) = Static::get(&name) else {
                continue;
            };
            let mut bytes = file.data.to_vec();
            if name.ends_with(".css") {
                let mut css = String::from_utf8_lossy(&bytes).to_string();
                for (plain, asset) in &a.by_name {
                    css = css.replace(
                        &format!("/static/{plain}\""),
                        &format!("/static/{}\"", asset.hashed),
                    );
                }
                bytes = css.into_bytes();
            }
            let digest = qed_core::sha256_hex(&bytes);
            let hashed = match name.rsplit_once('.') {
                Some((stem, ext)) => format!("{stem}.{}.{ext}", &digest[..10]),
                None => format!("{name}.{}", &digest[..10]),
            };
            let mime = mime_guess::from_path(&name)
                .first_or_octet_stream()
                .essence_str()
                .to_string();
            let mime = if mime.starts_with("text/") || mime == "application/javascript" {
                format!("{mime}; charset=utf-8")
            } else {
                mime
            };
            a.by_hashed.insert(hashed.clone(), name.clone());
            a.by_name.insert(
                name,
                Asset {
                    bytes,
                    mime,
                    hashed,
                },
            );
        }
        a
    }

    /// The URL of an asset, with its hash: `/static/site.3f2a9c1e40.css`.
    pub fn url(&self, name: &str) -> String {
        match self.by_name.get(name) {
            Some(a) => format!("/static/{}", a.hashed),
            None => format!("/static/{name}"),
        }
    }

    /// Look up a request path under `/static/`. The bool is true for a hashed name.
    pub fn get(&self, path: &str) -> Option<(&Asset, bool)> {
        if let Some(plain) = self.by_hashed.get(path) {
            return self.by_name.get(plain).map(|a| (a, true));
        }
        self.by_name.get(path).map(|a| (a, false))
    }

    /// The raw bytes of an asset by plain name.
    pub fn bytes(&self, name: &str) -> Option<&[u8]> {
        self.by_name.get(name).map(|a| a.bytes.as_slice())
    }
}
