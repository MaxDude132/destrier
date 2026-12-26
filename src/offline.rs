//! What makes a page more than a page: shown without a network, installed
//! like an app, and sent notifications. `[web]` in the project's
//! `destrier.toml` asks for the first two:
//!
//! ```toml
//! [web]
//! offline = true
//! name = "Tasks"        # else [bundle]'s, else the page's title
//! icon = "icon.png"     # else [bundle]'s
//! color = "#2d6cdf"     # of the window around the installed page
//! share_target = "/new" # the route that gets what other apps share
//! ```
//!
//! Every built page has a `service-worker.js` (`runtime/service-worker.js`
//! and what it needs to know); the page registers it when it is kept for
//! offline, or once it asks for notifications (`ask_push`).

use crate::head::PageHead;
use serde_json::json;
use std::path::{Path, PathBuf};

const WORKER: &str = include_str!("../runtime/service-worker.js");
/// The names of the files, beside the page's own.
pub const WORKER_FILE: &str = "service-worker.js";
pub const MANIFEST_FILE: &str = "manifest.webmanifest";
pub const ICON_FILE: &str = "app-icon.png";

/// `[web]`, for a page kept for offline.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Offline {
    pub name: Option<String>,
    /// The icon's bytes, a PNG.
    pub icon: Option<Vec<u8>>,
    pub color: Option<String>,
    /// The path of the page that takes what other apps share, `/new`.
    pub share_target: Option<String>,
}

impl Offline {
    /// Checks that `share_target` is one of the page's `routes`, if it has
    /// any (else the page looks at its URL by itself).
    pub fn check(&self, routes: &[String]) -> Result<(), String> {
        fn parts(path: &str) -> Vec<&str> {
            path.split('/').filter(|part| !part.is_empty()).collect()
        }
        let Some(target) = self.share_target.as_deref() else {
            return Ok(());
        };
        let wanted = parts(target);
        let fits = |route: &String| {
            let route = parts(route);
            let rest = route.last().is_some_and(|last| last.ends_with("...}"));
            (route.len() == wanted.len() || rest && route.len() <= wanted.len())
                && route
                    .iter()
                    .zip(&wanted)
                    .all(|(part, given)| part.starts_with('{') || part == given)
        };
        if routes.is_empty() || routes.iter().any(fits) {
            return Ok(());
        }
        Err(format!(
            "error: `share_target` in `[web]` is `{target}`, which is no route of the page: it has {}\n",
            routes
                .iter()
                .map(|route| format!("`{route}`"))
                .collect::<Vec<_>>()
                .join(", ")
        ))
    }
}

/// Reads `[web]` of the `destrier.toml` beside the page or above it: none
/// unless it says `offline = true`.
pub fn read(page: &Path) -> Result<Option<Offline>, String> {
    let start = page
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let Some(project) = crate::packages::find_manifest(start) else {
        return Ok(None);
    };
    let manifest = project.join(crate::packages::MANIFEST);
    let shown = crate::source::shown_path(&manifest);
    let text = std::fs::read_to_string(&manifest)
        .map_err(|error| format!("error: cannot read `{shown}`: {error}\n"))?;
    let document = text
        .parse::<toml_edit::DocumentMut>()
        .map_err(|error| format!("error: {shown}: {error}\n"))?;
    let Some(web) = document.get("web") else {
        return Ok(None);
    };
    let web = web
        .as_table_like()
        .ok_or_else(|| format!("error: {shown}: `web` must be a section: `[web]`\n"))?;
    if let Some((key, _)) = web
        .iter()
        .find(|(key, _)| !["offline", "name", "icon", "color", "share_target"].contains(key))
    {
        return Err(format!(
            "error: {shown}: `[web]` has no `{key}`: it takes `offline`, `name`, `icon`, `color` and `share_target`\n"
        ));
    }
    let offline = match web.get("offline") {
        None => false,
        Some(item) => item
            .as_bool()
            .ok_or_else(|| format!("error: {shown}: `offline` in `[web]` is true or false\n"))?,
    };
    if !offline {
        if web.contains_key("share_target") {
            return Err(format!(
                "error: {shown}: `share_target` in `[web]` needs `offline = true`: only an installed page is shared to\n"
            ));
        }
        return Ok(None);
    }
    let bundle = document
        .get("bundle")
        .and_then(|bundle| bundle.as_table_like());
    let text_of = |key: &str| -> Result<Option<String>, String> {
        let Some(item) = web
            .get(key)
            .or_else(|| bundle.and_then(|bundle| bundle.get(key)))
        else {
            return Ok(None);
        };
        item.as_str()
            .map(|text| Some(text.to_string()))
            .ok_or_else(|| format!("error: {shown}: `{key}` in `[web]` must be text\n"))
    };
    let icon = match text_of("icon")? {
        Some(path) => {
            let path = project.join(PathBuf::from(path));
            let bytes = std::fs::read(&path).map_err(|error| {
                format!(
                    "error: cannot read the icon `{}`: {error}\n",
                    crate::source::shown_path(&path)
                )
            })?;
            if size(&bytes).is_none() {
                return Err(format!(
                    "error: the icon `{}` is not a PNG\n",
                    crate::source::shown_path(&path)
                ));
            }
            Some(bytes)
        }
        None => None,
    };
    let share_target = match web.get("share_target") {
        None => None,
        Some(item) => Some(
            item.as_str()
                .filter(|path| path.starts_with('/') && !path.contains(['?', '#', '{']))
                .ok_or_else(|| {
                    format!(
                        "error: {shown}: `share_target` in `[web]` is the path of a route, such as \"/new\"\n"
                    )
                })?
                .to_string(),
        ),
    };
    Ok(Some(Offline {
        name: text_of("name")?,
        icon,
        color: text_of("color")?,
        share_target,
    }))
}

/// The width and height of a PNG.
fn size(png: &[u8]) -> Option<(u32, u32)> {
    let number = |at: usize| Some(u32::from_be_bytes(png.get(at..at + 4)?.try_into().ok()?));
    png.starts_with(b"\x89PNG\r\n\x1a\n")
        .then(|| Some((number(16)?, number(20)?)))?
}

/// The files beside the page's own, by name: the worker, and for a page kept
/// for offline its manifest and icon. `built` are the page's own (its
/// program, script and fonts); `shell` is the page without content, with
/// `\u{1}` for the site's address.
pub fn files(
    page: &str,
    head: &PageHead,
    built: &[(String, Vec<u8>)],
    shell: &str,
) -> Vec<(String, Vec<u8>)> {
    let title = if head.title.is_empty() {
        page
    } else {
        &head.title
    };
    let mut made = Vec::new();
    let mut kept: Vec<String> = Vec::new();
    let mut title = title.to_string();
    let mut icon = "";
    if let Some(offline) = &head.offline {
        if let Some(name) = &offline.name {
            title = name.clone();
        }
        let mut manifest = json!({
            "name": title,
            "short_name": title,
            "start_url": "./",
            "scope": "./",
            "display": "standalone",
        });
        if let Some(color) = &offline.color {
            manifest["theme_color"] = json!(color);
            manifest["background_color"] = json!(color);
        }
        // The browser opens this path with what was shared in its query.
        if let Some(target) = &offline.share_target {
            manifest["share_target"] = json!({
                "action": format!(".{target}"),
                "method": "GET",
                "params": {"title": "title", "text": "text", "url": "url"},
            });
        }
        if let Some(bytes) = &offline.icon {
            icon = ICON_FILE;
            let (width, height) = size(bytes).unwrap_or_default();
            manifest["icons"] = json!([{
                "src": ICON_FILE,
                "sizes": format!("{width}x{height}"),
                "type": "image/png",
            }]);
            made.push((ICON_FILE.to_string(), bytes.clone()));
        }
        let text = serde_json::to_string_pretty(&manifest).expect("a manifest is JSON");
        made.push((MANIFEST_FILE.to_string(), (text + "\n").into_bytes()));
        kept = built
            .iter()
            .chain(&made)
            .map(|(name, _)| name.clone())
            .collect();
    }
    // Another version for any other file: the browser then takes the new
    // worker, which takes the new files.
    let mut parts: Vec<&[u8]> = vec![shell.as_bytes()];
    for (name, bytes) in built.iter().chain(&made) {
        parts.push(name.as_bytes());
        parts.push(bytes);
    }
    let version = format!("{:016x}", crate::driver::cache_key(&parts));
    let shell = if head.offline.is_some() { shell } else { "" };
    let known = [
        ("VERSION", json!(version)),
        ("FILES", json!(kept)),
        ("TITLE", json!(title)),
        ("ICON", json!(icon)),
        ("SHELL", json!(shell)),
    ];
    let mut worker = String::new();
    for (name, value) in known {
        worker.push_str(&format!("const {name} = {value};\n"));
    }
    worker.push_str(WORKER);
    made.push((WORKER_FILE.to_string(), worker.into_bytes()));
    made
}
