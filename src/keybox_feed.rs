//! Online Keybox feed.
//!
//! The module does not own this service: it is an optional vendor endpoint the
//! user reaches from the WebUI or enables for a bounded automatic refresh.
//! Every request uses the shared hardened downloader (`webui_http`), with
//! HTTPS-only, allowlisted, size-limited, redirect-bounded rules. Feed state is
//! not consulted during KeyMint request processing. A fetched Keybox is
//! installed through [`keybox::install_keybox_xml`], which revalidates the XML.

use std::{
    fs,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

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
const AUTO_UPDATE_WINDOW_SECS: i64 = 30 * 24 * 60 * 60;
const AUTO_UPDATE_STATE_PATH: &str = "/data/misc/keystore/omk/data/auto_keybox.json";
const MAX_AUTO_UPDATE_STATE_BYTES: usize = 1024;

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

#[derive(Serialize)]
struct AutoUpdateView {
    updated: bool,
    reason: &'static str,
    channel_id: Option<i64>,
    name: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AutoUpdateState {
    enabled: bool,
    generation: u64,
    #[serde(default, rename = "last_attempt_at")]
    _last_attempt_at: u64,
}

fn auto_update_enabled(generation: u64) -> bool {
    let Ok(metadata) = fs::symlink_metadata(AUTO_UPDATE_STATE_PATH) else {
        return false;
    };
    if !metadata.file_type().is_file() || metadata.len() > MAX_AUTO_UPDATE_STATE_BYTES as u64 {
        return false;
    }
    let Ok(contents) = fs::read(AUTO_UPDATE_STATE_PATH) else {
        return false;
    };
    if contents.len() > MAX_AUTO_UPDATE_STATE_BYTES {
        return false;
    }
    let Ok(state) = serde_json::from_slice::<AutoUpdateState>(&contents) else {
        return false;
    };
    state.enabled && state.generation == generation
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
    if parts.next().is_some()
        || !(1970..=9999).contains(&year)
        || !(1..=12).contains(&month)
        || day < 1
        || day > days_in_month(year, month)
    {
        return (String::new(), None);
    }
    let date = format!("{year:04}-{month:02}-{day:02}");
    let (hour, minute) = time.split_once(':').unwrap_or((time, "0"));
    let (Ok(hour), Ok(minute)) = (hour.trim().parse::<i64>(), minute.trim().parse::<i64>()) else {
        return (date, None);
    };
    if !(0..24).contains(&hour) || !(0..60).contains(&minute) {
        return (date, None);
    }
    let seconds = days_from_civil(year, month, day) * 86_400 + hour * 3_600 + minute * 60;
    (date, Some(seconds * 1_000))
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if year % 400 == 0 || (year % 4 == 0 && year % 100 != 0) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let shifted_month = (month + 9) % 12;
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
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
    let mut ids = std::collections::BTreeSet::new();
    if parsed.channels.iter().any(|channel| channel.id <= 0 || !ids.insert(channel.id)) {
        bail!("Keybox feed contains an invalid or duplicate channel id");
    }
    Ok(parsed)
}

fn select_auto_update_channel(channels: &[FeedStatusChannel], minimum_expiry: i64) -> Option<i64> {
    channels
        .iter()
        .filter(|channel| !channel.incomplete.unwrap_or(false))
        .filter_map(|channel| {
            let (_, expiry_ms) = parse_expiry(&channel.expires);
            let expiry = expiry_ms? / 1_000;
            (expiry >= minimum_expiry).then_some((expiry, channel.id))
        })
        .max()
        .map(|(_, id)| id)
}

fn auto_update_view(
    updated: bool,
    reason: &'static str,
    channel_id: Option<i64>,
    name: Option<String>,
) -> Result<String> {
    serde_json::to_string(&AutoUpdateView { updated, reason, channel_id, name })
        .context("failed to serialize the automatic Keybox update result")
}

/// Refresh an invalid Keybox or one whose earliest certificate expires within
/// 30 days. Stale feeds, incomplete channels, and candidates without enough
/// remaining certificate validity are never installed.
pub fn auto_update_json(generation: u64) -> Result<String> {
    if unsafe { libc::geteuid() } != 0 {
        bail!("automatic Keybox update requires root");
    }
    if !auto_update_enabled(generation) {
        return auto_update_view(false, "disabled", None, None);
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("system clock is before the Unix epoch")?
        .as_secs() as i64;
    let minimum_expiry = now.saturating_add(AUTO_UPDATE_WINDOW_SECS);
    let current_contents = match fs::read(keybox::KEYBOX_PATH) {
        Ok(contents) => Some(contents),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error).context("failed to read the active Keybox"),
    };
    let current_expiry = current_contents
        .as_deref()
        .and_then(|contents| keybox::minimum_keybox_certificate_expiry(contents).ok().flatten());
    if current_expiry.is_some_and(|expiry| expiry > minimum_expiry) {
        return auto_update_view(false, "not_due", None, None);
    }

    let (_, body) = fetch(FEED_STATUS_ROUTE, "Keybox feed status", MAX_FEED_BYTES)?;
    let status = parse_status(&body)?;
    if status.stale {
        return auto_update_view(false, "stale_feed", None, None);
    }
    let channel_id = select_auto_update_channel(&status.channels, minimum_expiry)
        .context("Keybox feed has no complete channel with a sufficiently long validity")?;
    let (row, contents) = download_channel(channel_id)?;
    let actual_expiry = keybox::minimum_keybox_certificate_expiry(contents.as_bytes())?
        .context("automatically selected Keybox has no certificates")?;
    if actual_expiry < minimum_expiry {
        bail!("automatically selected Keybox certificate expiry does not match the feed");
    }
    keybox::validate_auto_update_keybox(contents.as_bytes(), minimum_expiry)?;

    if current_contents.as_deref().is_some_and(|current| sha256_hex(current) == row.sha256) {
        return auto_update_view(false, "unchanged", Some(channel_id), Some(row.name));
    }

    if !auto_update_enabled(generation) {
        return auto_update_view(false, "disabled", None, None);
    }

    if !keybox::install_keybox_xml_if_unchanged(
        contents.as_bytes(),
        current_contents.as_deref(),
        || auto_update_enabled(generation),
    )? {
        return auto_update_view(false, "active_keybox_changed", None, None);
    }
    auto_update_view(true, "updated", Some(channel_id), Some(row.name))
}

/// Split the list response into its `key=value` header block and its rows.
fn parse_list(body: &str) -> Result<Vec<FeedRow>> {
    let mut status = None;
    let mut rows = Vec::new();
    let mut ids = std::collections::BTreeSet::new();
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
        if id <= 0 || !ids.insert(id) {
            bail!("Keybox feed list contains an invalid or duplicate channel id");
        }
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
    let (row, contents) = download_channel(id)?;
    let digest = row.sha256;

    keybox::install_keybox_xml(contents.as_bytes())
        .context("failed to install the fetched Keybox")?;
    serde_json::to_string(&FeedInstallView {
        name: row.name,
        sha256: digest,
        bytes: contents.len(),
    })
    .context("failed to serialize the Keybox install result")
}

fn download_channel(id: i64) -> Result<(FeedRow, String)> {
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
    if sha256_hex(contents.as_bytes()) != row.sha256 {
        bail!("Keybox file digest does not match the published sha256");
    }
    Ok((row, contents))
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
        assert_eq!(parse_expiry("2026-02-30 12:00"), (String::new(), None));
        assert_eq!(parse_expiry("2024-02-29 12:00").0, "2024-02-29");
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
    fn list_parsing_rejects_duplicate_channel_ids() {
        let digest = "d764901b863c9d6b59941fed7accab275a81805c3a040e15b1dba7920e790429";
        let body = format!(
            "status=0\n\n1|first|https://hq1026.top/one|{digest}\n1|second|https://hq1026.top/two|{digest}\n"
        );
        assert!(parse_list(&body).is_err());
    }

    #[test]
    fn automatic_selection_skips_incomplete_and_short_lived_channels() {
        let channels: Vec<FeedStatusChannel> = serde_json::from_str(
            r#"[
                {"id":1,"expires":"2026-12-11 02:05","incomplete":true},
                {"id":2,"expires":"2026-12-20 02:05"},
                {"id":3,"expires":"2027-01-01 02:05"},
                {"id":4,"expires":"2027-02-01 02:05"}
            ]"#,
        )
        .unwrap();
        let (_, minimum_expiry) = parse_expiry("2026-12-01 00:00");
        assert_eq!(select_auto_update_channel(&channels, minimum_expiry.unwrap() / 1_000), Some(4));
    }

    #[test]
    fn status_rejects_duplicate_channel_ids() {
        let body = r#"{"status":0,"channels":[{"id":1},{"id":1}]}"#;
        assert!(parse_status(body).is_err());
    }

    #[test]
    fn feed_uris_are_restricted_to_the_configured_hosts() {
        assert!(is_feed_uri(&"https://hq1026.top/cobalt/v1/keyboxes".parse().unwrap()));
        assert!(!is_feed_uri(&"http://hq1026.top/cobalt/v1/keyboxes".parse().unwrap()));
        assert!(!is_feed_uri(&"https://example.com/cobalt/v1/keyboxes".parse().unwrap()));
    }
}
