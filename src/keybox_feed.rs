//! Online Keybox feed.
//!
//! The module does not own this service: it is an optional vendor endpoint the
//! user reaches explicitly from the WebUI. Every request goes through the
//! shared hardened downloader (`webui_http`), so the same HTTPS-only,
//! allowlisted, size-limited, redirect-bounded rules apply. Nothing here is
//! consulted by KeyMint itself; a fetched Keybox is installed through
//! [`keybox::install_keybox_xml`], which re-validates the XML.

use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use ureq::http::Uri;

use crate::{
    keybox,
    webui_http::{self, DownloadPolicy},
};

/// Feed hosts, tried in order. The second entry is a fallback mirror.
const FEED_HOSTS: [&str; 2] = ["hq1026.top", "ts32-fallback.pages.dev"];
const FEED_PREFIX: &str = "/cobalt/v1";
const FEED_TOKEN_HEADER: &str = "X-TS32-Token";
/// Public read token the feed service hands to every client; it authorizes
/// listing and downloading, nothing else.
const FEED_TOKEN: &str = "21ae6e8330fc0d28825fda54625b0f8e";

const FEED_STATUS_ROUTE: &str = "keyboxes-status";
const FEED_LIST_ROUTE: &str = "keyboxes";

const MAX_FEED_BYTES: usize = 64 * 1024;
const MAX_FEED_CHANNELS: usize = 64;
const FEED_TIMEOUT: Duration = Duration::from_secs(20);
const FEED_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Deserialize)]
struct FeedStatus {
    status: i64,
    #[serde(default)]
    updated: String,
    #[serde(default)]
    stale: bool,
    #[serde(default)]
    channels: Vec<FeedStatusChannel>,
}

#[derive(Debug, Deserialize)]
struct FeedStatusChannel {
    id: i64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    brand: String,
    #[serde(default)]
    serial: String,
    #[serde(default)]
    expires: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    incomplete: Option<bool>,
}

#[derive(Debug, Serialize)]
struct FeedView {
    host: String,
    updated: String,
    stale: bool,
    channels: Vec<FeedChannelView>,
}

#[derive(Debug, Serialize)]
struct FeedChannelView {
    id: i64,
    name: String,
    brand: String,
    serial: String,
    /// Wall-clock text exactly as the service publishes it (`YYYY-MM-DD HH:MM`).
    expires: String,
    /// Calendar date part, so the WebUI can filter on a plain date input.
    expires_date: String,
    /// Milliseconds since the Unix epoch, or `null` when the text is unusable.
    expires_at: Option<i64>,
    status: String,
    incomplete: bool,
}

#[derive(Debug, Serialize)]
struct FeedInstallView {
    name: String,
    sha256: String,
    bytes: usize,
}

/// One `{id}|{name}|{url}|{sha256}|{flag}` row of the list response.
#[derive(Debug)]
struct FeedRow {
    id: i64,
    name: String,
    url: String,
    sha256: String,
}

fn policy(resource: &'static str, max_bytes: usize) -> DownloadPolicy {
    DownloadPolicy {
        resource,
        redirect_allowlist: "the Keybox feed hosts",
        max_bytes,
        max_size_label: "64 KiB",
        max_redirects: 0,
        timeout: FEED_TIMEOUT,
        connect_timeout: FEED_CONNECT_TIMEOUT,
    }
}

fn is_feed_uri(uri: &Uri) -> bool {
    uri.scheme_str() == Some("https")
        && uri.host().is_some_and(|host| FEED_HOSTS.contains(&host.to_ascii_lowercase().as_str()))
}

fn feed_uri(host: &str, route: &str) -> Result<Uri> {
    format!("https://{host}{FEED_PREFIX}/{route}").parse().context("Keybox feed URL is invalid")
}

/// Fetch from the first host that answers. A failure on one host does not stop
/// the next one from being tried, and the last error is reported.
fn fetch(route: &str, resource: &'static str, max_bytes: usize) -> Result<(String, String)> {
    let mut last_error = None;
    for host in FEED_HOSTS {
        let requested = match feed_uri(host, route) {
            Ok(uri) => uri,
            Err(error) => {
                last_error = Some(error);
                continue;
            }
        };
        match webui_http::download_https_utf8_with_headers(
            requested,
            &policy(resource, max_bytes),
            is_feed_uri,
            &[(FEED_TOKEN_HEADER, FEED_TOKEN)],
        ) {
            Ok(body) => return Ok((host.to_string(), body)),
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.unwrap_or_else(|| anyhow::anyhow!("no Keybox feed host is configured")))
}

fn parse_expiry(text: &str) -> (String, Option<i64>) {
    let trimmed = text.trim();
    let (date, time) = trimmed.split_once(' ').unwrap_or((trimmed, ""));
    let mut parts = date.split('-');
    let (Some(year), Some(month), Some(day)) = (parts.next(), parts.next(), parts.next()) else {
        return (String::new(), None);
    };
    let (Ok(year), Ok(month), Ok(day)) =
        (year.parse::<i64>(), month.parse::<i64>(), day.parse::<i64>())
    else {
        return (String::new(), None);
    };
    if !(1970..=9999).contains(&year) || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return (String::new(), None);
    }
    let date = format!("{year:04}-{month:02}-{day:02}");
    let (hour, minute) = time.split_once(':').unwrap_or((time, "0"));
    let (Ok(hour), Ok(minute)) =
        (hour.trim().parse::<i64>(), minute.trim().parse::<i64>())
    else {
        return (date, None);
    };
    if !(0..24).contains(&hour) || !(0..60).contains(&minute) {
        return (date, None);
    }
    let seconds = days_from_civil(year, month, day) * 86_400 + hour * 3_600 + minute * 60;
    (date, Some(seconds * 1_000))
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let shifted_month = (month + 9) % 12;
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era =
        year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn parse_status(body: &str) -> Result<FeedStatus> {
    let parsed: FeedStatus =
        serde_json::from_str(body).context("Keybox feed status response is not valid JSON")?;
    if parsed.status != 0 {
        bail!("Keybox feed status returned {}", parsed.status);
    }
    if parsed.channels.len() > MAX_FEED_CHANNELS {
        bail!("Keybox feed returned too many channels");
    }
    Ok(parsed)
}

/// Split the list response into its `key=value` header block and its rows.
fn parse_list(body: &str) -> Result<Vec<FeedRow>> {
    let mut status = None;
    let mut rows = Vec::new();
    let mut in_body = false;
    for line in body.lines() {
        if !in_body {
            if line.trim().is_empty() {
                in_body = true;
                continue;
            }
            if let Some((key, value)) = line.split_once('=') {
                if key.trim() == "status" {
                    status = value.trim().parse::<i64>().ok();
                }
            }
            continue;
        }
        let fields: Vec<&str> = line.split('|').collect();
        if fields.len() < 4 {
            continue;
        }
        let Ok(id) = fields[0].trim().parse::<i64>() else {
            continue;
        };
        let url = fields[2].trim();
        let sha256 = fields[3].trim().to_ascii_lowercase();
        if url.is_empty() || sha256.len() != 64 || !sha256.chars().all(|c| c.is_ascii_hexdigit()) {
            continue;
        }
        if rows.len() >= MAX_FEED_CHANNELS {
            bail!("Keybox feed list contains too many entries");
        }
        rows.push(FeedRow { id, name: fields[1].trim().to_string(), url: url.to_string(), sha256 });
    }
    match status {
        Some(0) => {}
        Some(code) => bail!("Keybox feed list returned {code}"),
        None => bail!("Keybox feed list has no status line"),
    }
    Ok(rows)
}

fn sha256_hex(contents: &[u8]) -> String {
    hex::encode(ring::digest::digest(&ring::digest::SHA256, contents).as_ref())
}

/// WebUI: list the channels the feed advertises.
pub fn feed_json() -> Result<String> {
    let (host, body) = fetch(FEED_STATUS_ROUTE, "Keybox feed status", MAX_FEED_BYTES)?;
    let status = parse_status(&body)?;
    let channels = status
        .channels
        .into_iter()
        .map(|channel| {
            let (expires_date, expires_at) = parse_expiry(&channel.expires);
            FeedChannelView {
                id: channel.id,
                name: channel.name,
                brand: channel.brand,
                serial: channel.serial,
                expires: channel.expires,
                expires_date,
                expires_at,
                status: channel.status,
                incomplete: channel.incomplete.unwrap_or(false),
            }
        })
        .collect();
    let view = FeedView { host, updated: status.updated, stale: status.stale, channels };
    serde_json::to_string(&view).context("failed to serialize the Keybox feed")
}

/// WebUI: download one channel's Keybox, verify its digest, install it.
pub fn install_json(id: i64) -> Result<String> {
    if id <= 0 {
        bail!("Keybox channel id must be positive");
    }
    let route = format!("{FEED_LIST_ROUTE}?id={id}");
    let (_, body) = fetch(&route, "Keybox feed list", MAX_FEED_BYTES)?;
    let row = parse_list(&body)?
        .into_iter()
        .find(|row| row.id == id)
        .with_context(|| format!("Keybox feed has no channel {id}"))?;

    let requested: Uri = row.url.parse().context("Keybox feed download URL is invalid")?;
    let contents = webui_http::download_https_utf8_with_headers(
        requested,
        &policy("Keybox file", keybox::MAX_KEYBOX_XML_BYTES),
        is_feed_uri,
        &[(FEED_TOKEN_HEADER, FEED_TOKEN)],
    )?;

    let digest = sha256_hex(contents.as_bytes());
    if digest != row.sha256 {
        bail!("Keybox file digest does not match the published sha256");
    }

    keybox::install_keybox_xml(contents.as_bytes())
        .context("failed to install the fetched Keybox")?;
    serde_json::to_string(&FeedInstallView {
        name: row.name,
        sha256: digest,
        bytes: contents.len(),
    })
    .context("failed to serialize the Keybox install result")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expiry_parsing_accepts_the_published_format() {
        let (date, at) = parse_expiry("2026-12-11 02:05");
        assert_eq!(date, "2026-12-11");
        // 2026-12-11T02:05:00Z
        assert_eq!(at, Some(1_796_954_700_000));
    }

    #[test]
    fn expiry_parsing_keeps_the_date_when_the_clock_is_unusable() {
        assert_eq!(parse_expiry("2026-12-11"), ("2026-12-11".to_string(), None));
        assert_eq!(parse_expiry("2026-12-11 25:00"), ("2026-12-11".to_string(), None));
        assert_eq!(parse_expiry("not a date"), (String::new(), None));
    }

    #[test]
    fn civil_day_conversion_matches_known_epochs() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
        assert_eq!(days_from_civil(2026, 12, 11), 20_798);
    }

    #[test]
    fn list_parsing_reads_rows_and_rejects_a_bad_status() {
        let body = "status=0\ncount=1\ndigest=sha256\n\n1|k1|https://hq1026.top/f/keybox.xml|\
                    d764901b863c9d6b59941fed7accab275a81805c3a040e15b1dba7920e790429|1\n";
        let rows = parse_list(body).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, 1);
        assert_eq!(rows[0].name, "k1");

        assert!(parse_list("status=5\n\n").is_err());
        assert!(parse_list("count=1\n\n").is_err());
    }

    #[test]
    fn list_parsing_skips_rows_without_a_usable_digest() {
        let body = "status=0\n\n1|k1|https://hq1026.top/f/keybox.xml|deadbeef|1\n";
        assert!(parse_list(body).unwrap().is_empty());
    }

    #[test]
    fn feed_uris_are_restricted_to_the_configured_hosts() {
        assert!(is_feed_uri(&"https://hq1026.top/cobalt/v1/keyboxes".parse().unwrap()));
        assert!(!is_feed_uri(&"http://hq1026.top/cobalt/v1/keyboxes".parse().unwrap()));
        assert!(!is_feed_uri(&"https://example.com/cobalt/v1/keyboxes".parse().unwrap()));
    }
}
