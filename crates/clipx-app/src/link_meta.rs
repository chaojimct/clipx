//! 链接预览元数据：按需抓取 OG/title/description/favicon，落盘缓存。
//!
//! 不进 payloads 表，避免 schema/检索牵连。内存只在预览帧持有当前条目的一份。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::logic::AppEvt;

const TTL_OK_SECS: u64 = 7 * 24 * 3600;
const TTL_FAIL_SECS: u64 = 6 * 3600;
const HTML_CAP: usize = 256 * 1024;
const IMG_CAP: usize = 512 * 1024;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct LinkMeta {
    pub url: String,
    pub title: String,
    pub description: String,
    pub image_url: String,
    pub favicon_url: String,
    pub site_name: String,
    /// 本地缩略图路径；空=无图。
    pub image_path: String,
    pub favicon_path: String,
    pub fetched_unix: u64,
    pub ok: bool,
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn url_key(url: &str) -> String {
    let mut h = Sha256::new();
    h.update(url.trim().as_bytes());
    format!("{:x}", h.finalize())
}

pub fn cache_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("link-meta")
}

fn meta_path(dir: &Path, key: &str) -> PathBuf {
    dir.join(format!("{key}.json"))
}

fn load_cached(dir: &Path, url: &str) -> Option<LinkMeta> {
    let key = url_key(url);
    let path = meta_path(dir, &key);
    let raw = fs::read_to_string(path).ok()?;
    let meta: LinkMeta = serde_json::from_str(&raw).ok()?;
    let age = now_unix().saturating_sub(meta.fetched_unix);
    let ttl = if meta.ok { TTL_OK_SECS } else { TTL_FAIL_SECS };
    if age > ttl {
        return None;
    }
    Some(meta)
}

fn save_cached(dir: &Path, meta: &LinkMeta) {
    let _ = fs::create_dir_all(dir);
    let key = url_key(&meta.url);
    let path = meta_path(dir, &key);
    if let Ok(raw) = serde_json::to_string_pretty(meta) {
        let _ = fs::write(path, raw);
    }
}

/// 规范化待抓 URL（补 https、去空白）。
pub fn normalize_url(raw: &str) -> Option<String> {
    let line = raw
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())?;
    if line.len() > 2048 {
        return None;
    }
    let lower = line.to_ascii_lowercase();
    if lower.starts_with("https://") || lower.starts_with("http://") {
        Some(line.to_string())
    } else if lower.starts_with("www.") {
        Some(format!("https://{line}"))
    } else {
        None
    }
}

/// 预览打开时调用：有缓存直接回；否则后台抓，结果经 channel 回逻辑线程。
pub fn request(data_dir: PathBuf, url_raw: &str, tx: mpsc::Sender<AppEvt>) {
    let Some(url) = normalize_url(url_raw) else {
        return;
    };
    let dir = cache_dir(&data_dir);
    if let Some(meta) = load_cached(&dir, &url) {
        let _ = tx.send(AppEvt::LinkMetaReady {
            url: url.clone(),
            meta,
        });
        return;
    }
    let _ = tx.send(AppEvt::LinkMetaLoading { url: url.clone() });
    let fetch_url = url.clone();
    let _ = std::thread::Builder::new()
        .name("clipx-link-meta".into())
        .spawn(move || {
            let meta = fetch_one(&dir, &fetch_url);
            save_cached(&dir, &meta);
            let _ = tx.send(AppEvt::LinkMetaReady {
                url: fetch_url,
                meta,
            });
        });
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(5)))
        .max_redirects(4)
        .http_status_as_error(false)
        .build()
        .into()
}

fn fetch_one(dir: &Path, url: &str) -> LinkMeta {
    let mut meta = LinkMeta {
        url: url.to_string(),
        fetched_unix: now_unix(),
        ok: false,
        ..LinkMeta::default()
    };
    let agent = agent();
    let Ok(resp) = agent.get(url).call() else {
        return meta;
    };
    if !(200..400).contains(&resp.status().as_u16()) {
        return meta;
    }
    let Ok(body) = resp.into_body().read_to_string() else {
        return meta;
    };
    let html = if body.len() > HTML_CAP {
        &body[..HTML_CAP]
    } else {
        &body
    };
    meta.title = meta_prop(html, "og:title")
        .or_else(|| meta_name(html, "title"))
        .or_else(|| title_tag(html))
        .unwrap_or_default();
    meta.description = meta_prop(html, "og:description")
        .or_else(|| meta_name(html, "description"))
        .unwrap_or_default();
    meta.image_url = meta_prop(html, "og:image").unwrap_or_default();
    meta.site_name = meta_prop(html, "og:site_name").unwrap_or_default();
    meta.favicon_url = favicon_href(html).unwrap_or_default();
    if meta.favicon_url.is_empty() {
        if let Some(origin) = origin_of(url) {
            meta.favicon_url = format!("{origin}/favicon.ico");
        }
    } else if let Some(abs) = absolutize(url, &meta.favicon_url) {
        meta.favicon_url = abs;
    }
    if let Some(abs) = absolutize(url, &meta.image_url) {
        meta.image_url = abs;
    }

    let key = url_key(url);
    let _ = fs::create_dir_all(dir);
    if !meta.image_url.is_empty() {
        let dest = dir.join(format!("{key}-og.bin"));
        if download_bytes(&agent, &meta.image_url, &dest) {
            meta.image_path = dest.to_string_lossy().into_owned();
        }
    }
    if !meta.favicon_url.is_empty() {
        let dest = dir.join(format!("{key}-ico.bin"));
        if download_bytes(&agent, &meta.favicon_url, &dest) {
            meta.favicon_path = dest.to_string_lossy().into_owned();
        }
    }
    meta.ok = !meta.title.is_empty() || !meta.description.is_empty() || !meta.image_path.is_empty();
    meta
}

fn download_bytes(agent: &ureq::Agent, url: &str, dest: &Path) -> bool {
    let Ok(resp) = agent.get(url).call() else {
        return false;
    };
    if !(200..300).contains(&resp.status().as_u16()) {
        return false;
    }
    let Ok(bytes) = resp.into_body().read_to_vec() else {
        return false;
    };
    if bytes.is_empty() || bytes.len() > IMG_CAP {
        return false;
    }
    fs::write(dest, bytes).is_ok()
}

fn origin_of(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let host = rest.split('/').next().unwrap_or("");
    if host.is_empty() {
        return None;
    }
    let scheme = if url.starts_with("http://") {
        "http"
    } else {
        "https"
    };
    Some(format!("{scheme}://{host}"))
}

fn absolutize(base: &str, href: &str) -> Option<String> {
    let href = href.trim();
    if href.is_empty() {
        return None;
    }
    if href.starts_with("https://") || href.starts_with("http://") {
        return Some(href.to_string());
    }
    if href.starts_with("//") {
        let scheme = if base.starts_with("http://") {
            "http:"
        } else {
            "https:"
        };
        return Some(format!("{scheme}{href}"));
    }
    let origin = origin_of(base)?;
    if href.starts_with('/') {
        Some(format!("{origin}{href}"))
    } else {
        Some(format!("{origin}/{href}"))
    }
}

fn meta_prop(html: &str, prop: &str) -> Option<String> {
    meta_attr(html, "property", prop).or_else(|| meta_attr(html, "name", prop))
}

fn meta_name(html: &str, name: &str) -> Option<String> {
    meta_attr(html, "name", name)
}

fn meta_attr(html: &str, key: &str, want: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let needle = format!("{key}=\"{want}\"");
    let needle2 = format!("{key}='{want}'");
    let idx = lower.find(&needle).or_else(|| lower.find(&needle2))?;
    let window = &html[idx..html.len().min(idx + 400)];
    content_attr(window)
}

fn content_attr(tagish: &str) -> Option<String> {
    let lower = tagish.to_ascii_lowercase();
    let key = "content=";
    let at = lower.find(key)?;
    let rest = &tagish[at + key.len()..];
    let quote = rest.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let body = &rest[1..];
    let end = body.find(quote)?;
    let val = html_decode(&body[..end]).trim().to_string();
    if val.is_empty() {
        None
    } else {
        Some(val)
    }
}

fn title_tag(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let start = lower.find("<title")?;
    let after = &html[start..];
    let gt = after.find('>')?;
    let rest = &after[gt + 1..];
    let end_rel = rest.to_ascii_lowercase().find("</title>")?;
    let val = html_decode(&rest[..end_rel]).trim().to_string();
    if val.is_empty() {
        None
    } else {
        Some(val)
    }
}

fn favicon_href(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    for marker in [
        "rel=\"icon\"",
        "rel='icon'",
        "rel=\"shortcut icon\"",
        "rel='shortcut icon'",
        "rel=\"apple-touch-icon\"",
    ] {
        if let Some(idx) = lower.find(marker) {
            let from = idx.saturating_sub(80);
            let window = &html[from..html.len().min(idx + 220)];
            if let Some(href) = href_attr(window) {
                return Some(href);
            }
        }
    }
    None
}

fn href_attr(tagish: &str) -> Option<String> {
    let lower = tagish.to_ascii_lowercase();
    let key = "href=";
    let at = lower.find(key)?;
    let rest = &tagish[at + key.len()..];
    let quote = rest.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let body = &rest[1..];
    let end = body.find(quote)?;
    let val = html_decode(&body[..end]).trim().to_string();
    if val.is_empty() {
        None
    } else {
        Some(val)
    }
}

fn html_decode(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_adds_https_for_www() {
        assert_eq!(
            normalize_url("www.example.com/a").as_deref(),
            Some("https://www.example.com/a")
        );
    }

    #[test]
    fn parse_og_title() {
        let html = r#"<html><head>
            <meta property="og:title" content="Hello &amp; Co" />
            <meta property="og:description" content="desc" />
            <title>Fallback</title>
            </head></html>"#;
        assert_eq!(meta_prop(html, "og:title").as_deref(), Some("Hello & Co"));
        assert_eq!(meta_prop(html, "og:description").as_deref(), Some("desc"));
    }
}
