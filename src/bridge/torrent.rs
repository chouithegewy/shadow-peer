//! Shadow-peer torrent mechanics: download selected video files through the SOCKS
//! egress with DHT/UPnP disabled, and locate the resulting playable file.

use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use librqbit::{
    AddTorrent, AddTorrentOptions, Session, SessionOptions, TorrentMetaV1Info, TorrentMetaV1Owned,
};
use reqwest::Url;
use tokio::fs::File;
use tokio::io::AsyncWriteExt;
use tokio::runtime::Builder as TokioRuntimeBuilder;
use tokio::time;

use crate::overlay::sha1::sha1;

const VIDEO_EXTENSIONS: &[&str] = &["mp4", "webm", "m4v", "mov", "mkv", "ogv"];
const VIDEO_ONLY_REGEX: &str = r"(?i)\.(mp4|webm|m4v|mov|mkv|ogv)$";

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

pub struct ActiveSession {
    pub torrent: Arc<librqbit::ManagedTorrent>,
    pub video_file_id: usize,
}

pub static ACTIVE_SESSIONS: OnceLock<Mutex<HashMap<String, ActiveSession>>> = OnceLock::new();

pub fn get_sessions() -> &'static Mutex<HashMap<String, ActiveSession>> {
    ACTIVE_SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn has_active_session(job_id: &str) -> bool {
    get_sessions()
        .lock()
        .map(|sessions| sessions.contains_key(job_id))
        .unwrap_or(false)
}

pub(crate) fn download_with_rqbit(
    job_id: &str,
    source: &str,
    dir: &Path,
    socks_addr: SocketAddr,
    timeout: Duration,
    cancel_flag: Arc<AtomicBool>,
) -> Result<crate::bridge::job::JobTorrentMetadata, String> {
    let runtime = TokioRuntimeBuilder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("failed to create tokio runtime: {error}"))?;
    let source = source.to_string();
    let output_dir = dir.to_path_buf();
    let proxy_url = socks_proxy_url(socks_addr);
    let job_id_str = job_id.to_string();

    let (metadata, session, torrent, video_file_id) = runtime.block_on(async move {
        time::timeout(timeout, async move {
            let session_options = SessionOptions {
                disable_dht: true,
                disable_dht_persistence: true,
                listen_port_range: None,
                enable_upnp_port_forwarding: false,
                socks_proxy_url: Some(proxy_url),
                ..Default::default()
            };

            let session = Session::new_with_opts(output_dir.clone(), session_options)
                .await
                .map_err(|error| format!("failed to create rqbit session: {error:#}"))?;

            let torrent_options = AddTorrentOptions {
                only_files_regex: Some(VIDEO_ONLY_REGEX.to_string()),
                overwrite: true,
                output_folder: Some(output_dir.display().to_string()),
                ..Default::default()
            };

            let response = session
                .add_torrent(AddTorrent::from_url(&source), Some(torrent_options))
                .await
                .map_err(|error| format!("failed to add torrent: {error:#}"))?;

            let torrent = response
                .into_handle()
                .ok_or_else(|| "rqbit did not return a managed torrent handle".to_string())?;

            let metadata = torrent
                .with_metadata(|m| job_torrent_metadata_from_rqbit(&m.info, m.name.as_deref()))
                .map_err(|e| format!("failed to read metadata: {e:#}"))??;

            let video_file_id = torrent
                .with_metadata(|m| Ok::<usize, String>(video_file_index_from_rqbit(&m.info)))
                .map_err(|e| format!("failed to find video file index: {e:#}"))??;

            Ok::<
                (
                    crate::bridge::job::JobTorrentMetadata,
                    Arc<librqbit::Session>,
                    Arc<librqbit::ManagedTorrent>,
                    usize,
                ),
                String,
            >((metadata, session, torrent, video_file_id))
        })
        .await
        .map_err(|_| {
            format!(
                "torrent did not initialize within {} seconds",
                timeout.as_secs()
            )
        })?
    })?;

    if let Ok(mut sessions) = get_sessions().lock() {
        sessions.insert(
            job_id_str.clone(),
            ActiveSession {
                torrent: torrent.clone(),
                video_file_id,
            },
        );
    }

    thread::spawn(move || {
        let job_id_for_cleanup = job_id_str;
        let job_id_for_log = job_id_for_cleanup.clone();
        runtime.block_on(async move {
            let completion = async {
                tokio::select! {
                    res = torrent.wait_until_completed() => {
                        res.map_err(|error| format!("torrent did not complete: {error:#}"))
                    }
                    _ = async {
                        loop {
                            if cancel_flag.load(Ordering::Relaxed) {
                                break;
                            }
                            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                        }
                    } => {
                        Err("download canceled".to_string())
                    }
                }
            };
            let result = time::timeout(timeout, completion)
                .await
                .unwrap_or_else(|_| Err("download timed out".to_string()));

            if let Err(error) = result {
                println!("Background download for job {job_id_for_log} finished: {error}");
            } else {
                println!("Background download for job {job_id_for_log} completed");
            }

            session.stop().await;
        });
        if let Ok(mut sessions) = get_sessions().lock() {
            sessions.remove(&job_id_for_cleanup);
        }
    });

    Ok(metadata)
}

pub(crate) fn download_with_webseed(
    torrent_url: &str,
    web_seed_base: &str,
    dir: &Path,
    socks_addr: SocketAddr,
    timeout: Duration,
    cancel_flag: Arc<AtomicBool>,
) -> Result<crate::bridge::job::JobTorrentMetadata, String> {
    let runtime = TokioRuntimeBuilder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("failed to create tokio runtime: {error}"))?;
    let torrent_url = torrent_url.to_string();
    let web_seed_base = web_seed_base.to_string();
    let output_dir = dir.to_path_buf();

    runtime.block_on(async move {
        time::timeout(
            timeout,
            download_with_webseed_async(
                &torrent_url,
                &web_seed_base,
                &output_dir,
                socks_addr,
                cancel_flag,
            ),
        )
        .await
        .map_err(|_| {
            format!(
                "webseed download did not complete within {} seconds",
                timeout.as_secs()
            )
        })?
    })
}

async fn download_with_webseed_async(
    torrent_url: &str,
    web_seed_base: &str,
    dir: &Path,
    socks_addr: SocketAddr,
    cancel_flag: Arc<AtomicBool>,
) -> Result<crate::bridge::job::JobTorrentMetadata, String> {
    let client = reqwest::Client::builder()
        .proxy(
            reqwest::Proxy::all(format!("socks5h://{socks_addr}"))
                .map_err(|error| format!("failed to configure SOCKS proxy: {error}"))?,
        )
        .build()
        .map_err(|error| format!("failed to create webseed HTTP client: {error}"))?;

    let torrent_bytes = client
        .get(torrent_url)
        .send()
        .await
        .map_err(|error| format!("failed to fetch torrent metadata: {error}"))?
        .error_for_status()
        .map_err(|error| format!("torrent metadata request failed: {error}"))?
        .bytes()
        .await
        .map_err(|error| format!("failed to read torrent metadata: {error}"))?;

    let metadata: TorrentMetaV1Owned = librqbit::torrent_from_bytes(&torrent_bytes)
        .map_err(|error| format!("failed to parse torrent metadata: {error:#}"))?;
    let torrent_name = torrent_name(&metadata)?;
    let is_multi_file = metadata.info.files.is_some();
    let files = torrent_files(&metadata)?;
    if !files.iter().any(|file| is_video_path(&file.path)) {
        return Err("torrent metadata does not contain a playable video file".to_string());
    }

    let mut verifier = PieceStreamVerifier::new(
        metadata.info.piece_length as usize,
        metadata.info.pieces.as_ref(),
    )?;

    for file in &files {
        if cancel_flag.load(Ordering::Relaxed) {
            return Err("download canceled".to_string());
        }
        let source_url = webseed_file_url(
            web_seed_base,
            is_multi_file.then_some(&torrent_name),
            &file.path,
        )?;
        if !file.path.components().all(|component| {
            matches!(component, std::path::Component::Normal(_))
        }) {
            return Err(format!(
                "refusing to write torrent file with unsafe path {}",
                file.path.display()
            ));
        }
        let destination = dir.join(&file.path);
        if let Some(parent) = destination.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|error| format!("failed to create {}: {error}", parent.display()))?;
        }

        let mut response = client
            .get(source_url.clone())
            .send()
            .await
            .map_err(|error| format!("failed to fetch webseed file {source_url}: {error}"))?
            .error_for_status()
            .map_err(|error| format!("webseed file request failed for {source_url}: {error}"))?;
        let mut output = File::create(&destination)
            .await
            .map_err(|error| format!("failed to create {}: {error}", destination.display()))?;
        let mut received = 0u64;

        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| format!("failed reading webseed file {source_url}: {error}"))?
        {
            if cancel_flag.load(Ordering::Relaxed) {
                return Err("download canceled".to_string());
            }
            output
                .write_all(&chunk)
                .await
                .map_err(|error| format!("failed writing {}: {error}", destination.display()))?;
            verifier.push(&chunk)?;
            received += chunk.len() as u64;
        }

        output
            .flush()
            .await
            .map_err(|error| format!("failed flushing {}: {error}", destination.display()))?;

        if received != file.len {
            return Err(format!(
                "webseed file {} length mismatch: got {}, expected {}",
                destination.display(),
                received,
                file.len
            ));
        }
    }

    verifier.finish()?;

    let piece_hashes = metadata
        .info
        .pieces
        .as_ref()
        .chunks_exact(20)
        .map(|c| c.iter().map(|b| format!("{:02x}", b)).collect::<String>())
        .collect();

    Ok(crate::bridge::job::JobTorrentMetadata {
        name: torrent_name.clone(),
        piece_length: metadata.info.piece_length,
        piece_hashes,
        files: files
            .into_iter()
            .map(|f| crate::bridge::worker::FileInfo {
                path: f.path.to_string_lossy().to_string(),
                length: f.len,
            })
            .collect(),
    })
}

/// SOCKS proxy URL for librqbit's session.
///
/// The scheme must be exactly `socks5`: librqbit's `SocksProxyConfig::parse`
/// (stream_connect.rs) rejects anything else — including curl's `socks5h` remote-DNS
/// variant — which fails `Session::new_with_opts` before any I/O. librqbit resolves each
/// target to a `SocketAddr` and dials it through the proxy, so there is no `socks5h`
/// (proxy-side DNS) mode to select here; DNS handling is a separate concern (see egress).
fn socks_proxy_url(socks_addr: SocketAddr) -> String {
    format!("socks5://{socks_addr}")
}

pub(crate) fn find_video_file(dir: &Path) -> Option<PathBuf> {
    let mut stack = vec![dir.to_path_buf()];

    while let Some(path) = stack.pop() {
        let entries = fs::read_dir(path).ok()?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if is_video_path(&path) {
                return Some(path);
            }
        }
    }

    None
}

pub(crate) fn video_path_from_metadata(
    dir: &Path,
    metadata: &crate::bridge::job::JobTorrentMetadata,
) -> Option<PathBuf> {
    metadata
        .files
        .iter()
        .find(|file| is_video_path(Path::new(&file.path)))
        .map(|file| dir.join(&file.path))
}

fn is_video_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| {
            let extension = extension.to_ascii_lowercase();
            VIDEO_EXTENSIONS.contains(&extension.as_str())
        })
        .unwrap_or(false)
}

fn job_torrent_metadata_from_rqbit<ByteBuf: AsRef<[u8]>>(
    info: &TorrentMetaV1Info<ByteBuf>,
    name: Option<&str>,
) -> Result<crate::bridge::job::JobTorrentMetadata, String> {
    let piece_hashes = info
        .pieces
        .as_ref()
        .chunks_exact(20)
        .map(|c| c.iter().map(|b| format!("{:02x}", b)).collect::<String>())
        .collect();

    let files = info
        .files
        .as_ref()
        .map(|fs| {
            fs.iter()
                .map(|f| crate::bridge::worker::FileInfo {
                    path: f
                        .path
                        .iter()
                        .map(|p| String::from_utf8_lossy(p.as_ref()).into_owned())
                        .collect::<Vec<_>>()
                        .join("/"),
                    length: f.length,
                })
                .collect()
        })
        .unwrap_or_else(|| {
            vec![crate::bridge::worker::FileInfo {
                path: name.unwrap_or_default().to_string(),
                length: info.length.unwrap_or_default(),
            }]
        });

    Ok(crate::bridge::job::JobTorrentMetadata {
        name: name.unwrap_or_default().to_string(),
        piece_length: info.piece_length,
        piece_hashes,
        files,
    })
}

fn video_file_index_from_rqbit<ByteBuf: AsRef<[u8]>>(info: &TorrentMetaV1Info<ByteBuf>) -> usize {
    info.files
        .as_ref()
        .and_then(|fs| {
            fs.iter().position(|f| {
                let path = f
                    .path
                    .iter()
                    .map(|p| String::from_utf8_lossy(p.as_ref()).into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                is_video_path(Path::new(&path))
            })
        })
        .unwrap_or(0)
}

#[derive(Clone, Debug)]
struct TorrentFile {
    path: PathBuf,
    len: u64,
}

fn torrent_name(metadata: &TorrentMetaV1Owned) -> Result<String, String> {
    let Some(name) = metadata.info.name.as_ref() else {
        return Ok("torrent-content".to_string());
    };
    std::str::from_utf8(name.as_ref())
        .map(|name| name.to_string())
        .map_err(|error| format!("torrent name is not valid UTF-8: {error}"))
}

fn torrent_files(metadata: &TorrentMetaV1Owned) -> Result<Vec<TorrentFile>, String> {
    metadata
        .info
        .iter_file_details()
        .map_err(|error| format!("failed to read torrent file list: {error:#}"))?
        .map(|details| {
            let path = details
                .filename
                .to_pathbuf()
                .map_err(|error| format!("invalid torrent file path: {error:#}"))?;
            Ok(TorrentFile {
                path,
                len: details.len,
            })
        })
        .collect()
}

fn webseed_file_url(
    web_seed_base: &str,
    torrent_name: Option<&str>,
    file_path: &Path,
) -> Result<Url, String> {
    let base = if web_seed_base.ends_with('/') {
        web_seed_base.to_string()
    } else {
        format!("{web_seed_base}/")
    };
    let mut url = Url::parse(&base)
        .map_err(|error| format!("invalid webseed URL {web_seed_base}: {error}"))?;
    {
        let mut segments = url
            .path_segments_mut()
            .map_err(|_| format!("webseed URL cannot be a base URL: {web_seed_base}"))?;
        segments.pop_if_empty();
        if let Some(name) = torrent_name {
            segments.push(name);
        }
        for component in file_path.components() {
            let std::path::Component::Normal(segment) = component else {
                return Err(format!(
                    "invalid webseed file path component in {}",
                    file_path.display()
                ));
            };
            let segment = segment.to_str().ok_or_else(|| {
                format!("webseed file path is not UTF-8: {}", file_path.display())
            })?;
            segments.push(segment);
        }
    }
    Ok(url)
}

struct PieceStreamVerifier<'a> {
    piece_len: usize,
    expected_hashes: &'a [u8],
    piece_index: usize,
    pending: Vec<u8>,
}

impl<'a> PieceStreamVerifier<'a> {
    fn new(piece_len: usize, expected_hashes: &'a [u8]) -> Result<Self, String> {
        if piece_len == 0 {
            return Err("torrent piece length is zero".to_string());
        }
        if !expected_hashes.len().is_multiple_of(20) {
            return Err("torrent piece hash list has invalid length".to_string());
        }
        Ok(Self {
            piece_len,
            expected_hashes,
            piece_index: 0,
            pending: Vec::with_capacity(piece_len),
        })
    }

    fn push(&mut self, mut bytes: &[u8]) -> Result<(), String> {
        while !bytes.is_empty() {
            let remaining = self.piece_len - self.pending.len();
            let take = remaining.min(bytes.len());
            self.pending.extend_from_slice(&bytes[..take]);
            bytes = &bytes[take..];

            if self.pending.len() == self.piece_len {
                self.verify_pending_piece()?;
            }
        }
        Ok(())
    }

    fn finish(mut self) -> Result<(), String> {
        if !self.pending.is_empty() {
            self.verify_pending_piece()?;
        }
        let expected_pieces = self.expected_hashes.len() / 20;
        if self.piece_index != expected_pieces {
            return Err(format!(
                "torrent piece count mismatch: verified {}, expected {}",
                self.piece_index, expected_pieces
            ));
        }
        Ok(())
    }

    fn verify_pending_piece(&mut self) -> Result<(), String> {
        let expected_start = self.piece_index * 20;
        let expected = self
            .expected_hashes
            .get(expected_start..expected_start + 20)
            .ok_or_else(|| format!("received extra piece {}", self.piece_index))?;
        let actual = sha1(&self.pending);
        if actual != expected {
            return Err(format!(
                "webseed piece {} failed SHA-1 verification",
                self.piece_index
            ));
        }
        self.piece_index += 1;
        self.pending.clear();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_video_extensions_case_insensitively() {
        assert!(is_video_path(Path::new("/x/movie.MP4")));
        assert!(is_video_path(Path::new("/x/clip.mkv")));
        assert!(!is_video_path(Path::new("/x/readme.txt")));
        assert!(!is_video_path(Path::new("/x/noext")));
    }

    #[test]
    fn socks_proxy_url_uses_scheme_librqbit_accepts() {
        let url = socks_proxy_url("127.0.0.1:9050".parse().unwrap());
        // librqbit's SocksProxyConfig::parse rejects any scheme != "socks5"
        // (including curl's "socks5h"), failing Session::new_with_opts.
        assert_eq!(url, "socks5://127.0.0.1:9050");
        assert!(!url.starts_with("socks5h://"));
    }

    #[test]
    fn webseed_urls_include_torrent_name_for_multi_file_torrents() {
        let url = webseed_file_url(
            "https://webtorrent.io/torrents/",
            Some("Sintel"),
            Path::new("Sintel.mp4"),
        )
        .unwrap();

        assert_eq!(
            url.as_str(),
            "https://webtorrent.io/torrents/Sintel/Sintel.mp4"
        );
    }

    #[test]
    fn piece_stream_verifier_accepts_expected_piece_hashes() {
        let first = b"abcd";
        let second = b"ef";
        let mut hashes = Vec::new();
        hashes.extend_from_slice(&sha1(first));
        hashes.extend_from_slice(&sha1(second));
        let mut verifier = PieceStreamVerifier::new(4, &hashes).unwrap();

        verifier.push(b"abc").unwrap();
        verifier.push(b"def").unwrap();

        verifier.finish().unwrap();
    }

    #[test]
    fn piece_stream_verifier_rejects_corrupt_piece() {
        let expected = sha1(b"abcd");
        let mut verifier = PieceStreamVerifier::new(4, &expected).unwrap();

        assert!(verifier.push(b"abce").unwrap_err().contains("failed SHA-1"));
    }

    #[test]
    fn rqbit_metadata_conversion_keeps_piece_hashes_and_files() {
        let metadata = TorrentMetaV1Owned {
            announce: None,
            announce_list: vec![],
            info: TorrentMetaV1Info {
                name: Some("sample.mp4".as_bytes().into()),
                pieces: {
                    let mut pieces = Vec::new();
                    pieces.extend_from_slice(&sha1(b"piece-0"));
                    pieces.extend_from_slice(&sha1(b"piece-1"));
                    pieces.into()
                },
                piece_length: 1024,
                length: Some(2048),
                md5sum: None,
                files: None,
                attr: None,
                sha1: None,
                symlink_path: None,
                private: false,
            },
            comment: None,
            created_by: None,
            encoding: None,
            publisher: None,
            publisher_url: None,
            creation_date: None,
            info_hash: Default::default(),
        };

        let job_metadata = job_torrent_metadata_from_rqbit(
            &metadata.info,
            metadata
                .info
                .name
                .as_ref()
                .and_then(|n| std::str::from_utf8(n.as_ref()).ok()),
        )
        .unwrap();

        assert_eq!(job_metadata.name, "sample.mp4");
        assert_eq!(job_metadata.piece_length, 1024);
        assert_eq!(job_metadata.files.len(), 1);
        assert_eq!(job_metadata.files[0].path, "sample.mp4");
        assert_eq!(job_metadata.files[0].length, 2048);
        assert_eq!(job_metadata.piece_hashes.len(), 2);
    }
}
