//! A local stand-in for the parts of Bandcamp that bcsync talks to. Shapes follow
//! the saved answers in tests/samples/.

#![allow(dead_code)]

use std::io::{BufRead, BufReader, Cursor, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};

pub const COOKIE: &str = "7%09madeUPcookie%3D%3D%09%7B%22id%22%3A1%7D";
const FAN_ID: u64 = 3950257;

#[derive(Clone, Default)]
pub struct Item {
    pub id: u64,
    pub artist: String,
    pub title: String,
    pub track: bool,
    pub hidden: bool,
    pub no_link: bool,
    /// Bandcamp's format names; empty list offers nothing.
    pub formats: Vec<String>,
    /// statdownload answers "not ready" this many times.
    pub not_ready: u32,
    /// The download page answers 503 this many times.
    pub busy: u32,
    /// The file answers 429 this many times.
    pub limited: u32,
    /// The file breaks off halfway this many times.
    pub short: u32,
    /// The file stops halfway and keeps the connection open, this many times.
    pub stall: u32,
    pub corrupt: bool,
    /// The file claims to be a petabyte.
    pub huge: bool,
    /// The file server answers with this status, content type and body instead.
    pub file_page: Option<(u16, &'static str, &'static str)>,
    /// statdownload answers with this web page instead.
    pub stat_page: Option<&'static str>,
    /// Names inside the zip; two songs and a cover when empty.
    pub entries: Vec<String>,
}

pub fn item(id: u64, artist: &str, title: &str) -> Item {
    Item {
        id,
        artist: artist.into(),
        title: title.into(),
        formats: ["flac", "mp3-320", "vorbis"].map(String::from).to_vec(),
        ..Item::default()
    }
}

pub fn track(id: u64, artist: &str, title: &str) -> Item {
    Item {
        track: true,
        ..item(id, artist, title)
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
pub enum Login {
    #[default]
    Good,
    Unauthorized,
    ErrorBody,
    Challenge,
}

#[derive(Default)]
pub struct Fake {
    /// Purchases, newest first. Sale id is `id + 1000`.
    pub items: Vec<Item>,
    pub login: Login,
    pub page_size: usize,
    /// Send files through a redirect to this address.
    pub files_at: Option<String>,
    /// "METHOD path" of every request, and whether it carried a cookie.
    pub requests: Vec<(String, bool)>,
    base: String,
}

#[derive(Clone)]
pub struct Server {
    pub url: String,
    pub fake: Arc<Mutex<Fake>>,
}

impl Server {
    pub fn count(&self, prefix: &str) -> usize {
        let fake = self.fake.lock().unwrap();
        fake.requests
            .iter()
            .filter(|(r, _)| r.starts_with(prefix))
            .count()
    }
    pub fn with<T>(&self, change: impl FnOnce(&mut Fake) -> T) -> T {
        change(&mut self.fake.lock().unwrap())
    }
}

pub fn serve(items: Vec<Item>, port: u16) -> Server {
    let listener = TcpListener::bind(("127.0.0.1", port)).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let fake = Arc::new(Mutex::new(Fake {
        items,
        page_size: 100,
        base: url.clone(),
        ..Fake::default()
    }));
    let server = Server {
        url,
        fake: fake.clone(),
    };
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let fake = fake.clone();
            std::thread::spawn(move || {
                let _ = handle(stream, &fake);
            });
        }
    });
    server
}

struct Reply {
    status: u16,
    kind: &'static str,
    headers: Vec<String>,
    body: Vec<u8>,
    /// Claimed length, when it isn't the body's.
    length: Option<u64>,
    stall: bool,
}

fn reply(status: u16, kind: &'static str, body: impl Into<Vec<u8>>) -> Reply {
    Reply {
        status,
        kind,
        headers: Vec::new(),
        body: body.into(),
        length: None,
        stall: false,
    }
}

fn json_reply(value: Value) -> Reply {
    reply(200, "application/json", value.to_string())
}

fn handle(stream: TcpStream, fake: &Mutex<Fake>) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let (Some(method), Some(target)) = (parts.next(), parts.next()) else {
        return Ok(());
    };
    let (mut cookie, mut length) = (String::new(), 0);
    loop {
        let mut header = String::new();
        reader.read_line(&mut header)?;
        let Some((name, value)) = header.trim_end().split_once(':') else {
            break;
        };
        match name.to_ascii_lowercase().as_str() {
            "cookie" => cookie = value.trim().into(),
            "content-length" => length = value.trim().parse().unwrap_or(0),
            _ => {}
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let answer = {
        let mut fake = fake.lock().unwrap();
        fake.requests
            .push((format!("{method} {path}"), !cookie.is_empty()));
        let logged_in = cookie == format!("identity={COOKIE}");
        route(&mut fake, path, query, &body, logged_in)
    };
    let mut out = stream;
    let claimed = answer.length.unwrap_or(answer.body.len() as u64);
    let mut head = format!(
        "HTTP/1.1 {} X\r\nContent-Type: {}\r\nContent-Length: {claimed}\r\nConnection: close\r\n",
        answer.status, answer.kind
    );
    for h in &answer.headers {
        head.push_str(h);
        head.push_str("\r\n");
    }
    out.write_all(head.as_bytes())?;
    out.write_all(b"\r\n")?;
    out.write_all(&answer.body)?;
    out.flush()?;
    if answer.stall {
        std::thread::sleep(Duration::from_secs(600));
    }
    Ok(())
}

fn param<'a>(query: &'a str, name: &str) -> &'a str {
    query
        .split('&')
        .find_map(|pair| pair.strip_prefix(name)?.strip_prefix('='))
        .unwrap_or("")
}

fn route(fake: &mut Fake, path: &str, query: &str, body: &[u8], logged_in: bool) -> Reply {
    let base = fake.base.clone();
    let login = if logged_in {
        fake.login
    } else if fake.login == Login::Good {
        Login::ErrorBody
    } else {
        fake.login
    };
    // For the demo: log the account out from outside.
    if path == "/control/expire" {
        fake.login = Login::Unauthorized;
        return reply(200, "text/plain", "expired");
    }
    if path.starts_with("/api/") || path == "/download" {
        match login {
            Login::Good => {}
            Login::Unauthorized => return reply(401, "text/plain", "unauthorized"),
            Login::ErrorBody => {
                return json_reply(
                    json!({"error": true, "error_message": "You must be logged in to do that"}),
                )
            }
            Login::Challenge => {
                return reply(
                    403,
                    "text/html",
                    "<html><title>Just a moment...</title></html>",
                )
            }
        }
    }
    if path == "/api/fan/2/collection_summary" {
        return json_reply(
            json!({"fan_id": FAN_ID, "collection_summary": {"fan_id": FAN_ID, "username": "madeup"}}),
        );
    }
    if let Some(name) = path.strip_prefix("/api/fancollection/1/") {
        return listing(fake, name == "hidden_items", body);
    }
    if path == "/download" {
        let sale: u64 = param(query, "sitem_id").parse().unwrap();
        let item = fake.items.iter_mut().find(|i| i.id + 1000 == sale).unwrap();
        if item.busy > 0 {
            item.busy -= 1;
            return reply(503, "text/plain", "busy");
        }
        return download_page(item, &base);
    }
    let id: u64 = match path.strip_prefix("/files/") {
        Some(id) => id.parse().unwrap(),
        None => param(query, "id").parse().unwrap_or(0),
    };
    let files_at = fake.files_at.clone();
    let Some(item) = fake.items.iter_mut().find(|i| i.id == id) else {
        return reply(404, "text/plain", "not found");
    };
    if path.starts_with("/statdownload/") {
        if let Some(page) = item.stat_page {
            return reply(200, "text/html; charset=utf-8", page);
        }
        let result = if item.not_ready > 0 {
            item.not_ready -= 1;
            json!({"result": "err", "errortype": "ExpiredFile"})
        } else {
            json!({"result": "ok", "download_url": format!("{base}/files/{id}?enc={}", param(query, "enc"))})
        };
        let text = format!("if ( window.Downloads ) {{ Downloads.statResult ( {result} ) }};");
        return reply(200, "text/javascript", text);
    }
    if let Some(other) = files_at {
        let mut moved = reply(302, "text/plain", "");
        moved.headers.push(format!("Location: {other}/files/{id}"));
        return moved;
    }
    file(item)
}

fn listing(fake: &Fake, hidden: bool, body: &[u8]) -> Reply {
    let request: Value = serde_json::from_slice(body).unwrap();
    assert_eq!(request["fan_id"], FAN_ID);
    let token = request["older_than_token"].as_str().unwrap();
    let start: usize = token
        .strip_prefix("page:")
        .map_or(0, |n| n.parse().unwrap());
    let count = (request["count"].as_u64().unwrap() as usize).min(fake.page_size);
    let pool: Vec<&Item> = fake.items.iter().filter(|i| i.hidden == hidden).collect();
    let page = &pool[start.min(pool.len())..(start + count).min(pool.len())];
    let sample: Value =
        serde_json::from_str(include_str!("../samples/collection_item.json")).unwrap();
    let mut items = Vec::new();
    let mut urls = serde_json::Map::new();
    for item in page {
        let mut value = sample.clone();
        let kind = if item.track { "t" } else { "a" };
        value["band_name"] = item.artist.clone().into();
        value["item_title"] = item.title.clone().into();
        value["item_id"] = item.id.into();
        value["tralbum_id"] = item.id.into();
        value["tralbum_type"] = kind.into();
        value["item_type"] = if item.track { "track" } else { "album" }.into();
        value["sale_item_id"] = (item.id + 1000).into();
        items.push(value);
        if !item.no_link {
            let sale = item.id + 1000;
            let link = format!(
                "{}/download?from=collection&payment_id={sale}&sig=s&sitem_id={sale}",
                fake.base
            );
            urls.insert(format!("p{sale}"), link.into());
        }
    }
    let more = start + count < pool.len();
    json_reply(json!({
        "items": items,
        "more_available": more,
        "last_token": more.then(|| format!("page:{}", start + count)),
        "redownload_urls": urls,
    }))
}

fn download_page(item: &Item, base: &str) -> Reply {
    let mut blob: Value =
        serde_json::from_str(include_str!("../samples/redownload_pagedata.json")).unwrap();
    let kind = if item.track { "track" } else { "album" };
    let downloads: serde_json::Map<String, Value> = item
        .formats
        .iter()
        .map(|format| {
            let url = format!(
                "{base}/download/{kind}?enc={format}&fsig=abc&id={}&ts=1700000000.0",
                item.id
            );
            (format.clone(), json!({"size_mb": "1MB", "url": url}))
        })
        .collect();
    blob["digital_items"][0]["downloads"] = downloads.into();
    let escaped = blob
        .to_string()
        .replace('&', "&amp;")
        .replace('"', "&quot;");
    reply(
        200,
        "text/html; charset=utf-8",
        format!(
            r#"<!DOCTYPE html><html><body><div id="pagedata" data-blob="{escaped}"></div></body></html>"#
        ),
    )
}

pub fn zip_of(names: &[String]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for name in names {
        writer.start_file(name.as_str(), options).unwrap();
        writer
            .write_all(format!("audio of {name}").as_bytes())
            .unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn file(item: &mut Item) -> Reply {
    if item.limited > 0 {
        item.limited -= 1;
        let mut slow = reply(429, "text/plain", "slow down");
        slow.headers.push("Retry-After: 1".into());
        return slow;
    }
    if let Some((status, kind, body)) = item.file_page {
        return reply(status, kind, body);
    }
    let (mut body, name) = if item.track && item.entries.is_empty() {
        let body = format!("audio of {}", item.title).repeat(100).into_bytes();
        (body, "track.flac")
    } else {
        let mut names = item.entries.clone();
        if names.is_empty() {
            names = vec![
                format!("{} - {} - 01 One.flac", item.artist, item.title),
                format!("{} - {} - 02 Two.flac", item.artist, item.title),
                "cover.jpg".into(),
            ];
        }
        (zip_of(&names), "album.zip")
    };
    if item.corrupt {
        body.truncate(body.len() / 2);
    }
    let mut answer = reply(200, "application/octet-stream", body);
    answer.headers.push(format!(
        "Content-Disposition: attachment; filename=\"{name}\""
    ));
    if item.huge {
        answer.length = Some(1 << 50);
    } else if item.short > 0 || item.stall > 0 {
        answer.length = Some(answer.body.len() as u64);
        answer.body.truncate(answer.body.len() / 2);
        answer.stall = item.stall > 0;
        item.short = item.short.saturating_sub(1);
        item.stall = item.stall.saturating_sub(1);
    }
    answer
}
