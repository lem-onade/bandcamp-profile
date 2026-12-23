//! The few Bandcamp pages and endpoints a sync needs.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use url::Url;

use crate::net::{Error, Fail, Http};

const PAGE_SIZE: u32 = 100;
const PAGE_LIMIT: u64 = 16 << 20;
/// Polls, five seconds apart: ten minutes.
const PREPARE_POLLS: u32 = 120;
pub const GB: u64 = 1 << 30;

pub struct Purchase {
    /// Release type and item id (`a123`, `t456`): what the state file is keyed by.
    pub key: String,
    /// The number in the key, for telling two releases of the same name apart.
    pub id: String,
    pub artist: String,
    pub title: String,
    pub track: bool,
    pub url: Option<String>,
}

struct Page {
    status: u16,
    body: String,
    challenge: bool,
}

fn get(http: &mut Http, url: &Url, body: Option<&Value>) -> Result<Page, Error> {
    http.request(url, body, read_page)
}

/// An answer meant to be read, and whether it is a bot challenge.
fn read_page(response: ureq::Response) -> Result<Page, Fail> {
    let status = response.status();
    let mitigated = response.header("cf-mitigated").is_some();
    let html = response.content_type().contains("html");
    let mut bytes = Vec::new();
    response
        .into_reader()
        .take(PAGE_LIMIT)
        .read_to_end(&mut bytes)
        .map_err(Fail::reading)?;
    let body = String::from_utf8_lossy(&bytes).into_owned();
    let challenge = mitigated
        || (html
            && [
                "captcha",
                "Just a moment",
                "challenge-platform",
                "cf-challenge",
                "Client Challenge",
            ]
            .iter()
            .any(|mark| body.contains(mark)));
    Ok(Page {
        status,
        body,
        challenge,
    })
}

fn endpoint(http: &Http, path: &str) -> Url {
    let mut url = http.base.clone();
    url.set_path(path);
    url
}

fn api(http: &mut Http, path: &str, body: Option<&Value>) -> Result<Value, Error> {
    let url = endpoint(http, path);
    let page = get(http, &url, body)?;
    match page.status {
        _ if page.challenge => return Err(Error::Blocked),
        401 | 403 => return Err(Error::Expired),
        200 => {}
        s => return Err(Error::Item(format!("Bandcamp answered HTTP {s}"))),
    }
    let data: Value = serde_json::from_str(&page.body).map_err(|_| Error::Blocked)?;
    if data["error"] == true {
        return Err(Error::Expired);
    }
    Ok(data)
}

/// The account behind the cookie; also the check that the login still works.
pub fn fan_id(http: &mut Http) -> Result<u64, Error> {
    let data = api(http, "/api/fan/2/collection_summary", None)?;
    data["fan_id"]
        .as_u64()
        .or_else(|| data["collection_summary"]["fan_id"].as_u64())
        .ok_or_else(|| Error::Item("Bandcamp's answer didn't name an account".into()))
}

/// Every purchase, hidden ones included, each release once.
pub fn purchases(http: &mut Http, fan_id: u64) -> Result<Vec<Purchase>, Error> {
    let mut items = Vec::new();
    let mut urls = HashMap::new();
    for name in ["collection_items", "hidden_items"] {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let mut token = format!("{now}::a::");
        let mut seen = HashSet::new();
        loop {
            let body = json!({"fan_id": fan_id, "older_than_token": token, "count": PAGE_SIZE});
            let mut data = api(http, &format!("/api/fancollection/1/{name}"), Some(&body))?;
            if let Some(page) = data["items"].as_array_mut() {
                items.append(page);
            }
            if let Some(links) = data["redownload_urls"].as_object() {
                for (key, link) in links {
                    if let Some(link) = link.as_str() {
                        urls.insert(key.clone(), link.to_string());
                    }
                }
            }
            if data["more_available"] != true {
                break;
            }
            seen.insert(token);
            token = data["last_token"]
                .as_str()
                .filter(|t| !seen.contains(*t))
                .ok_or_else(|| {
                    Error::Item("Bandcamp's purchase list stopped moving forward".into())
                })?
                .to_string();
        }
    }
    Ok(merge(&items, &urls))
}

fn merge(items: &[Value], urls: &HashMap<String, String>) -> Vec<Purchase> {
    let mut result: Vec<Purchase> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for item in items {
        let text = |name: &str, or: &str| {
            item[name]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or(or)
                .to_string()
        };
        let number = |name: &str| item[name].as_u64().filter(|n| *n != 0);
        let kind = text("tralbum_type", "");
        let track = kind == "t" || item["item_type"] == "track";
        let sale = format!(
            "{}{}",
            text("sale_item_type", ""),
            number("sale_item_id").unwrap_or(0)
        );
        let letter = if track { "t" } else { "a" };
        let (key, id) = match number("tralbum_id").or_else(|| number("item_id")) {
            Some(id) => (format!("{letter}{id}"), id.to_string()),
            None => (format!("s{sale}"), sale.clone()),
        };
        let url = urls.get(&sale).cloned();
        match index.get(&key) {
            // Bought twice: keep whichever sale can be downloaded.
            Some(&i) => result[i].url = result[i].url.take().or(url),
            None => {
                index.insert(key.clone(), result.len());
                result.push(Purchase {
                    key,
                    id,
                    artist: text("band_name", "Unknown artist"),
                    title: text("item_title", "Untitled"),
                    track,
                    url,
                });
            }
        }
    }
    result
}

/// A refused or unreadable download page: find out whether the login is the reason.
fn refused(http: &mut Http, page: &Page, what: &str) -> Error {
    if page.challenge {
        return Error::Blocked;
    }
    match fan_id(http) {
        Ok(_) => Error::Item(format!("{what} (HTTP {})", page.status)),
        Err(e) => e,
    }
}

fn link(base: &Url, text: &str) -> Result<Url, Error> {
    base.join(text)
        .map_err(|_| Error::Item("Bandcamp sent a link that can't be used".into()))
}

fn blob(html: &str) -> Option<Value> {
    const ATTRIBUTE: &str = "data-blob=\"";
    // Titles inside the blob may hold `<`, so look around the id rather than splitting tags.
    let at = html.find("id=\"pagedata\"")?;
    let start = match html[at..].find(ATTRIBUTE) {
        Some(i) if !html[at..at + i].contains('>') => at + i,
        _ => html[..at].rfind(ATTRIBUTE)?,
    };
    let value = html[start + ATTRIBUTE.len()..].split_once('"')?.0;
    serde_json::from_str(&html_escape::decode_html_entities(value)).ok()
}

/// Format name to download link, from a purchase's download page.
pub fn formats(http: &mut Http, page_url: &str) -> Result<BTreeMap<String, String>, Error> {
    let url = link(&http.base, page_url)?;
    let page = get(http, &url, None)?;
    let data = (page.status == 200).then(|| blob(&page.body)).flatten();
    let Some(data) = data else {
        return Err(refused(http, &page, "couldn't read the download page"));
    };
    let items = ["digital_items", "download_items"]
        .iter()
        .find_map(|name| data[name].as_array().filter(|a| !a.is_empty()))
        .ok_or_else(|| Error::Item("the download page lists nothing".into()))?;
    Ok(items[0]["downloads"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(name, d)| Some((name.clone(), d["url"].as_str()?.to_string())))
        .collect())
}

/// The first JSON object in the text; statdownload sometimes wraps it in a callback.
fn first_object(text: &str) -> Option<Value> {
    text.match_indices('{')
        .filter(|(i, _)| text[i + 1..].trim_start().starts_with('"'))
        .find_map(|(i, _)| {
            serde_json::Deserializer::from_str(&text[i..])
                .into_iter::<Value>()
                .next()?
                .ok()
        })
}

/// Wait while Bandcamp prepares the file, then return where to fetch it.
pub fn prepare(http: &mut Http, download_url: &str) -> Result<Url, Error> {
    let download = link(&http.base, download_url)?;
    for _ in 0..PREPARE_POLLS {
        let mut stat = download.clone();
        stat.set_path(&download.path().replacen("/download/", "/statdownload/", 1));
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        stat.query_pairs_mut()
            .append_pair(".rand", &millis.to_string())
            .append_pair(".vrs", "1");
        let page = get(http, &stat, None)?;
        // A challenge page can hold JSON of its own, so this comes before looking for any.
        if page.status != 200 || page.challenge {
            return Err(refused(http, &page, "Bandcamp wouldn't prepare the file"));
        }
        let answer = first_object(&page.body).ok_or(Error::Blocked)?;
        if answer["result"] == "ok" {
            return match answer["download_url"].as_str() {
                Some(url) => link(&http.base, url),
                None => Ok(download),
            };
        }
        http.sleep(Duration::from_secs(5));
    }
    Err(Error::Item(
        "Bandcamp didn't finish preparing the file".into(),
    ))
}

/// Stream the file to `to`, from zero on every try. `progress` gets bytes so far and the total.
pub fn fetch(
    http: &mut Http,
    url: &Url,
    to: &Path,
    album: bool,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<(), Error> {
    http.request(url, None, |response| {
        let stop = |e: Error| Fail::Stop(e);
        // Music is never text, whatever the status says. No type at all is let through.
        let kind = response.header("content-type").unwrap_or("");
        let kind = kind.trim().to_ascii_lowercase();
        let text = kind.starts_with("text/") || ["html", "json"].iter().any(|t| kind.contains(t));
        if response.status() != 200 || text {
            let page = read_page(response)?;
            return Err(stop(match page.status {
                _ if page.challenge => Error::Blocked,
                200 => Error::Item("the file server sent a message instead of the file".into()),
                s => Error::Item(format!("the file server answered HTTP {s}")),
            }));
        }
        let length: Option<u64> = response
            .header("content-length")
            .and_then(|v| v.parse().ok());
        let zip = album
            || response
                .header("content-disposition")
                .is_some_and(|d| d.to_ascii_lowercase().contains(".zip"));
        let needed = length.map_or(0, |n| n.saturating_mul(if zip { 2 } else { 1 }));
        need_space(to, needed.saturating_add(GB)).map_err(stop)?;
        let mut file = File::create(to).map_err(|e| stop(e.into()))?;
        let mut reader = response.into_reader();
        let mut buffer = vec![0; 1 << 16];
        let mut done = 0;
        loop {
            let n = reader.read(&mut buffer).map_err(Fail::reading)?;
            if n == 0 {
                break;
            }
            file.write_all(&buffer[..n]).map_err(|e| stop(e.into()))?;
            done += n as u64;
            progress(done, length);
        }
        if length.is_some_and(|n| n != done) {
            return Err(Fail::Broken);
        }
        if done == 0 {
            let why = "the file server sent an empty file";
            return Err(stop(Error::Item(why.into())));
        }
        crate::store::sync_file(&file).map_err(|e| stop(e.into()))
    })
}

pub fn need_space(at: &Path, bytes: u64) -> Result<(), Error> {
    let folder = at.ancestors().find(|p| p.is_dir()).unwrap_or(at);
    // Some network shares can't say; a full disk still stops the write.
    match fs4::available_space(folder) {
        Ok(free) if free < bytes => Err(Error::DiskFull),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_download_page_blob() {
        let sample = include_str!("../tests/samples/redownload_pagedata.json");
        let page = format!(
            r#"<html><div class="x" id="pagedata" data-blob="{}"></div></html>"#,
            html_escape::encode_double_quoted_attribute(sample)
        );
        assert_eq!(blob(&page).unwrap()["digital_items"][0]["type"], "album");
        assert!(blob("<html></html>").is_none());
        for page in [
            r#"<div id="pagedata" data-blob="{&quot;t&quot;:&quot;<3>&quot;}"></div>"#,
            r#"<div data-blob="{&quot;t&quot;:&quot;<3>&quot;}" id="pagedata"></div>"#,
        ] {
            assert_eq!(blob(page).unwrap()["t"], "<3>");
        }
    }

    #[test]
    fn finds_json_inside_a_callback() {
        let text =
            r#"if ( window.Downloads ) { Downloads.statResult ( {"result":"ok","a":{}} ) };"#;
        assert_eq!(first_object(text).unwrap()["result"], "ok");
        assert!(first_object("<html>{ nope }</html>").is_none());
    }

    #[test]
    fn same_release_bought_twice_counts_once() {
        let item = |sale: u64, id: u64| {
            let mut v: Value =
                serde_json::from_str(include_str!("../tests/samples/collection_item.json"))
                    .unwrap();
            v["sale_item_id"] = sale.into();
            v["tralbum_id"] = id.into();
            v
        };
        let urls = HashMap::from([("p2".to_string(), "u".to_string())]);
        let got = merge(&[item(1, 7), item(2, 7), item(3, 0)], &urls);
        let keys: Vec<_> = got.iter().map(|p| p.key.as_str()).collect();
        assert_eq!(keys, ["a7", "sp3"]);
        assert_eq!(got[0].url.as_deref(), Some("u"));
    }
}
