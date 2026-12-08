use askama::Template;

use crate::service::{DownloadItem, DownloadStatus, SourceInfo};

pub const MANIFEST_NAME: &str = "Local Cache";
pub const MANIFEST_DESCRIPTION: &str = "Your computer downloads and caches torrents from your Stremio addons, then streams them to your TV over your local network.";

const DOCUMENTATION: &str = "Installation guide";
const CACHED: &str = "Cached";
const DOWNLOADING: &str = "Downloading";
const METADATA: &str = "Fetching metadata";
const VERIFYING: &str = "Verifying cached data";
const PAUSED: &str = "Paused";
const DOWNLOAD_FAILED: &str = "Download failed";
const FOREIGN_TORRENT: &str = "This torrent already exists outside stremio-debrief. Remove it from qBittorrent or pick another source.";
const GIB: f64 = 1_073_741_824.0;

pub fn error_message(key: &str) -> &str {
    match key {
        "notFound" => "Not found.",
        "invalidMethod" => "Invalid method.",
        "invalidSource" => "Invalid source.",
        "invalidTorrent" => "Invalid torrent.",
        "unsafePath" => "Invalid file path.",
        "missingVideo" => "Video file not found.",
        "invalidRange" => "Invalid byte range.",
        "torrentPaused" => {
            "This torrent is paused. Resume it from the dashboard before playing an incomplete file."
        }
        "torrentBusy" => "This torrent is actively streaming. Stop playback before pausing it.",
        "evictBusy" => {
            "This torrent is in use. Stop playback or wait for the current operation to finish, then try again."
        }
        "torrentStopped" => "The torrent was stopped before it became ready.",
        "metadataTimeout" => "Could not obtain torrent metadata. Try another source.",
        "cacheFull" => "Cache full or insufficient free space on the computer.",
        "noDisk" => "Insufficient free disk space.",
        "foreignTorrent" => FOREIGN_TORRENT,
        other => other,
    }
}

#[derive(Clone, Copy)]
struct ActionButton {
    action: &'static str,
    label: &'static str,
    path: &'static str,
    stroke_width: u8,
}

const PAUSE_ACTION: ActionButton = ActionButton {
    action: "pause",
    label: "Pause torrent",
    path: "M8 5v14M16 5v14",
    stroke_width: 4,
};

const RESUME_ACTION: ActionButton = ActionButton {
    action: "resume",
    label: "Resume torrent",
    path: "M7 4l12 8-12 8z",
    stroke_width: 2,
};

const EVICT_ACTION: ActionButton = ActionButton {
    action: "evict",
    label: "Evict torrent from cache",
    path: "M3 6h18M9 6V3h6v3M6 6l1 15h10l1-15M10 10v7m4-7v7",
    stroke_width: 2,
};

struct DownloadRow {
    filename: String,
    status: String,
    progress: String,
    info_hash: String,
    actions: [ActionButton; 2],
}

fn status_label(item: &DownloadItem) -> String {
    match item.status {
        DownloadStatus::Complete => CACHED.into(),
        DownloadStatus::Error => item
            .error
            .as_deref()
            .map(error_message)
            .unwrap_or(DOWNLOAD_FAILED)
            .into(),
        DownloadStatus::Paused => PAUSED.into(),
        DownloadStatus::Metadata => METADATA.into(),
        DownloadStatus::Verifying => VERIFYING.into(),
        DownloadStatus::Downloading => DOWNLOADING.into(),
    }
}

fn download_row(item: &DownloadItem) -> DownloadRow {
    let primary = if item.paused {
        RESUME_ACTION
    } else {
        PAUSE_ACTION
    };
    DownloadRow {
        filename: item.filename.clone(),
        status: status_label(item),
        progress: format!("{:.1}%", item.progress * 100.0),
        info_hash: item.info_hash.to_string(),
        actions: [primary, EVICT_ACTION],
    }
}

fn install_link(addon_url: &str) -> String {
    if let Some(rest) = addon_url
        .strip_prefix("https:")
        .or_else(|| addon_url.strip_prefix("http:"))
    {
        format!("stremio:{rest}")
    } else {
        addon_url.to_string()
    }
}

#[derive(Template)]
#[template(path = "dashboard.html")]
struct DashboardTemplate<'a> {
    title: &'static str,
    description: &'static str,
    addon_base: &'a str,
    addon_url: String,
    install_url: String,
    error: Option<&'a str>,
    cache_usage: String,
    rows: Vec<DownloadRow>,
    sources: Vec<&'a str>,
}

pub fn render_dashboard(
    addon_base: &str,
    downloads: &[DownloadItem],
    sources: &[SourceInfo],
    cache_bytes: u64,
    cache_limit: u64,
    error: Option<&str>,
) -> String {
    let addon_url = format!("{addon_base}/manifest.json");
    DashboardTemplate {
        title: MANIFEST_NAME,
        description: MANIFEST_DESCRIPTION,
        addon_base,
        install_url: install_link(&addon_url),
        addon_url,
        error,
        cache_usage: format!(
            "{:.1} / {:.0} GiB",
            cache_bytes as f64 / GIB,
            cache_limit as f64 / GIB
        ),
        rows: downloads.iter().map(download_row).collect(),
        sources: sources.iter().map(|source| source.name.as_str()).collect(),
    }
    .render()
    .expect("rendering to a String cannot fail")
}

struct GuideSection {
    title: &'static str,
    body: &'static str,
}

const GUIDE_SECTIONS: &[GuideSection] = &[
    GuideSection {
        title: "Why this exists",
        body: "A slow TV can struggle to find torrent peers, download pieces and play video at the same time. Stremio Local Debrid moves torrent downloading and storage to your computer. The TV receives an HTTP video stream over your home network. You keep control of your cache without a paid cloud debrid account.",
    },
    GuideSection {
        title: "How it works",
        body: "The server reads your installed addon list, preserves each addon's configured address and asks compatible addons for streams. Torrent hashes, magnets and .torrent links become Local Cache sources. Selecting one starts the download on the computer and streams the requested file to the TV. Duplicate files share a cache and their trackers are combined. Direct video links and external services are not converted.",
    },
    GuideSection {
        title: "Requirements",
        body: "Use the stremio-debrief server, enough free disk space and a computer and TV on the same reachable network. Linux can run the server with a manual addon list. Android TV, Google TV and Fire TV are the primary playback targets; other clients may require HTTPS and compatible codecs.",
    },
    GuideSection {
        title: "Connect the TV",
        body: "Open the address saved in state/status-url.txt on the computer. Click Install in Stremio, or copy the addon address into Stremio's addon installation field. Refresh addons or restart Stremio on the TV using the same account. Open a movie or episode and choose a Local Cache source. Original addon sources still use the device that opens them. New or removed account addons are synchronized every 60 seconds.",
    },
    GuideSection {
        title: "Cache and playback",
        body: "Downloads continue after closing the player and resume after a server restart. Only the selected file in a torrent is downloaded. Defaults are a 100 GiB cache and 10 GiB of free disk space reserved; completed, least recently used torrents are removed when space is needed. The first play depends on available peers and network speed. The TV still decodes the video: there is no transcoding. Keep the computer awake and reachable. If its IP changes, update baseUrl and reinstall the addon.",
    },
    GuideSection {
        title: "Privacy and license",
        body: "The addon URL contains an access token: keep it private and do not publish it in issues or screenshots. Configured addon addresses are stored privately. This project includes no media catalog and no telemetry. BitTorrent peers can see the computer's IP. Use content you are entitled to access. The code uses MIT-PoU, which adds usage recording and credit requirements for automated systems.",
    },
];

#[derive(Template)]
#[template(path = "guide.html")]
struct GuideTemplate<'a> {
    title: &'static str,
    name: &'static str,
    addon_base: &'a str,
    sections: &'a [GuideSection],
}

pub fn render_guide(addon_base: &str) -> String {
    GuideTemplate {
        title: DOCUMENTATION,
        name: MANIFEST_NAME,
        addon_base,
        sections: GUIDE_SECTIONS,
    }
    .render()
    .expect("rendering to a String cannot fail")
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::str::FromStr;

    use super::*;
    use crate::core::torrent::InfoHash;

    fn item(status: DownloadStatus, paused: bool, filename: &str) -> DownloadItem {
        DownloadItem {
            info_hash: InfoHash::from_str("0123456789abcdef0123456789abcdef01234567")
                .expect("valid hash"),
            paused,
            filename: filename.into(),
            status,
            prefetch: false,
            bytes: 100,
            downloaded: 50,
            progress: 0.5,
            peers: 0,
            speed: 0,
            path: PathBuf::from("video.mkv"),
            error: None,
        }
    }

    #[test]
    fn dashboard_escapes_names_and_matches_node_buttons() {
        let hostile = "<script>alert(\"x\")</script>";
        let rows = [
            (DownloadStatus::Paused, true, "resume"),
            (DownloadStatus::Complete, false, "pause"),
            (DownloadStatus::Metadata, false, "pause"),
            (DownloadStatus::Verifying, false, "pause"),
            (DownloadStatus::Downloading, false, "pause"),
            (DownloadStatus::Error, false, "pause"),
        ];
        for (status, paused, expected) in rows {
            let downloads = [item(status, paused, hostile)];
            let html = render_dashboard(
                "http://127.0.0.1:7810/token",
                &downloads,
                &[],
                0,
                1024,
                None,
            );
            assert!(!html.contains(hostile), "raw filename leaked into {html}");
            assert!(html.contains("&#60;script&#62;"), "filename not escaped");
            assert!(html.contains(&format!(
                "/torrents/0123456789abcdef0123456789abcdef01234567/{expected}"
            )));
            assert!(html.contains("/torrents/0123456789abcdef0123456789abcdef01234567/evict"));
            let other = if expected == "pause" {
                "resume"
            } else {
                "pause"
            };
            assert!(!html.contains(&format!(
                "/torrents/0123456789abcdef0123456789abcdef01234567/{other}"
            )));
        }
    }
}
