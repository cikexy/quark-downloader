use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use reqwest::header::{ACCEPT_ENCODING, CONTENT_RANGE, COOKIE, LOCATION, RANGE, REFERER, USER_AGENT};
use reqwest::{Client, Response};
use tokio::task::JoinSet;
use url::Url;

use crate::quark::{is_allowed_cdn, DownloadSource};

pub const SEGMENT_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug)]
pub enum DownloadError {
    Cancelled,
    Exists,
    Msg(String),
}

impl fmt::Display for DownloadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DownloadError::Cancelled => f.write_str("下载已暂停"),
            DownloadError::Exists => f.write_str("目标文件已存在，已跳过"),
            DownloadError::Msg(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for DownloadError {}

impl From<std::io::Error> for DownloadError {
    fn from(err: std::io::Error) -> Self {
        DownloadError::Msg(format!("本地文件操作失败：{err}"))
    }
}

fn net_error(err: reqwest::Error) -> DownloadError {
    if err.is_timeout() {
        DownloadError::Msg("网络超时，稍后会自动续传".into())
    } else if err.is_connect() {
        DownloadError::Msg("无法连接下载服务器".into())
    } else {
        DownloadError::Msg("下载连接中断".into())
    }
}

fn sanitize_component(input: &str) -> Option<String> {
    if input.is_empty() || input == "." || input == ".." {
        return None;
    }
    let mut out: String = input
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    out = out.trim_end_matches(['.', ' ']).to_string();
    if out.is_empty() || out == "." || out == ".." {
        return None;
    }
    if out.chars().count() > 180 {
        out = out.chars().take(180).collect();
    }
    let stem = out.split('.').next().unwrap_or("").to_ascii_uppercase();
    const RESERVED: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7",
        "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    if RESERVED.contains(&stem.as_str()) {
        out.insert(0, '_');
    }
    Some(out)
}

fn target_path(root: &Path, relative: &str) -> Result<PathBuf, DownloadError> {
    let parts: Vec<&str> = relative.split('/').filter(|p| !p.is_empty()).collect();
    if parts.is_empty() {
        return Err(DownloadError::Msg("无效的目标文件名".into()));
    }
    let mut path = root.to_path_buf();
    for part in parts {
        let clean =
            sanitize_component(part).ok_or_else(|| DownloadError::Msg("不安全的文件名".into()))?;
        path.push(clean);
    }
    Ok(path)
}

fn job_directory(root: &Path, fid: &str) -> PathBuf {
    let safe: String = fid
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    root.join(".quark-parts").join(safe)
}

fn segments_for(size: u64) -> Vec<(u64, u64)> {
    let mut segments = Vec::new();
    let mut start = 0u64;
    while start < size {
        let end = (start + SEGMENT_BYTES).min(size) - 1;
        segments.push((start, end));
        start = end + 1;
    }
    segments
}

fn check_content_range(raw: &str, start: u64, end: u64, total: u64) -> bool {
    let Some(rest) = raw.trim().strip_prefix("bytes ") else {
        return false;
    };
    let Some((range, total_raw)) = rest.split_once('/') else {
        return false;
    };
    let Some((a, b)) = range.split_once('-') else {
        return false;
    };
    let ok = |v: &str, expected: u64| v.trim().parse::<u64>().map(|n| n == expected) == Ok(true);
    ok(a, start) && ok(b, end) && ok(total_raw, total)
}

async fn open_range(
    http: &Client,
    source: &DownloadSource,
    start: u64,
    end: u64,
    enforce_host: bool,
) -> Result<Response, DownloadError> {
    let mut url = Url::parse(&source.url)
        .map_err(|_| DownloadError::Msg("下载地址格式异常".into()))?;
    for _ in 0..6 {
        if enforce_host && !is_allowed_cdn(url.as_str()) {
            return Err(DownloadError::Msg("下载地址不在允许范围".into()));
        }
        let mut request = http
            .get(url.clone())
            .header(USER_AGENT, &source.user_agent)
            .header(REFERER, "https://pan.quark.cn/")
            .header(RANGE, format!("bytes={start}-{end}"))
            .header(ACCEPT_ENCODING, "identity")
            .timeout(Duration::from_secs(120));
        if !source.cookie.is_empty() {
            request = request.header(COOKIE, &source.cookie);
        }
        let resp = request.send().await.map_err(net_error)?;
        if resp.status().is_redirection() {
            let location = resp
                .headers()
                .get(LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| DownloadError::Msg("下载重定向缺少目标".into()))?;
            url = url
                .join(location)
                .map_err(|_| DownloadError::Msg("下载重定向地址异常".into()))?;
            continue;
        }
        return Ok(resp);
    }
    Err(DownloadError::Msg("下载重定向次数过多".into()))
}

/// Diagnostic helper: requests up to 1 MiB at several spread offsets and
/// validates HTTP 206 + Content-Range without writing any file.
pub async fn probe_ranges(
    http: &Client,
    source: &DownloadSource,
    size: u64,
    connections: usize,
) -> Result<u64, DownloadError> {
    if size == 0 {
        return Ok(0);
    }
    let chunk = (1u64 << 20).min(size);
    let workers = connections.clamp(1, 16) as u64;
    let mut handles = Vec::new();
    for index in 0..workers {
        let start = if workers == 1 {
            0
        } else {
            (size.saturating_sub(chunk) * index) / (workers - 1)
        };
        let end = (start + chunk - 1).min(size - 1);
        let http = http.clone();
        let source = source.clone();
        handles.push(tokio::spawn(async move {
            let resp = open_range(&http, &source, start, end, true).await?;
            if resp.status() != reqwest::StatusCode::PARTIAL_CONTENT {
                return Err(DownloadError::Msg(format!(
                    "探测返回 HTTP {}",
                    resp.status().as_u16()
                )));
            }
            let range_ok = resp
                .headers()
                .get(CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .map(|v| check_content_range(v, start, end, size))
                .unwrap_or(false);
            if !range_ok {
                return Err(DownloadError::Msg("探测范围不匹配".into()));
            }
            let expected = end - start + 1;
            let mut stream = resp.bytes_stream();
            let mut total = 0u64;
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.map_err(net_error)?;
                total += chunk.len() as u64;
                if total >= expected {
                    break;
                }
            }
            if total != expected {
                return Err(DownloadError::Msg("探测数据不完整".into()));
            }
            Ok(total)
        }));
    }
    let mut total = 0u64;
    for handle in handles {
        match handle.await {
            Ok(Ok(bytes)) => total += bytes,
            Ok(Err(err)) => return Err(err),
            Err(_) => return Err(DownloadError::Msg("探测任务异常".into())),
        }
    }
    Ok(total)
}

async fn fetch_segment(
    http: Client,
    source: DownloadSource,
    start: u64,
    end: u64,
    path: PathBuf,
    total_size: u64,
    cancel: Arc<AtomicBool>,
    progress: Arc<AtomicU64>,
    enforce_host: bool,
) -> Result<(), DownloadError> {
    let expected = end - start + 1;
    let mut file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(&path)?;
    let mut position = file.metadata()?.len();
    if position > expected {
        return Err(DownloadError::Msg("分段缓存过大，请清理后重试".into()));
    }
    if position == expected {
        return Ok(());
    }
    file.seek(SeekFrom::Start(position))?;

    let mut slow_retries = 0u8;
    let mut reconnects = 0u8;

    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(DownloadError::Cancelled);
        }
        if position >= expected {
            break;
        }
        let actual_start = start + position;
        let resp = open_range(&http, &source, actual_start, end, enforce_host).await?;
        if resp.status() != reqwest::StatusCode::PARTIAL_CONTENT {
            return Err(DownloadError::Msg(format!(
                "服务器不支持分段下载（HTTP {}）",
                resp.status().as_u16()
            )));
        }
        let range_ok = resp
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .map(|v| check_content_range(v, actual_start, end, total_size))
            .unwrap_or(false);
        if !range_ok {
            return Err(DownloadError::Msg("服务器返回的下载范围不匹配".into()));
        }

        let mut stream = resp.bytes_stream();
        let mut window = Instant::now();
        let mut window_bytes = 0u64;
        let mut slow = false;

        while let Some(chunk) = stream.next().await {
            if cancel.load(Ordering::Relaxed) {
                return Err(DownloadError::Cancelled);
            }
            let chunk = chunk.map_err(net_error)?;
            if chunk.is_empty() {
                continue;
            }
            if position + chunk.len() as u64 > expected {
                return Err(DownloadError::Msg("服务器返回的数据超出预期".into()));
            }
            file.write_all(&chunk)?;
            position += chunk.len() as u64;
            progress.fetch_add(chunk.len() as u64, Ordering::Relaxed);
            window_bytes += chunk.len() as u64;
            if window.elapsed() >= Duration::from_secs(30) {
                if slow_retries < 2 && window_bytes < 12 * 1024 && position < expected {
                    slow_retries += 1;
                    slow = true;
                    break;
                }
                window = Instant::now();
                window_bytes = 0;
            }
        }
        file.flush()?;
        if slow {
            continue;
        }
        if position >= expected {
            break;
        }
        reconnects += 1;
        if reconnects > 20 {
            return Err(DownloadError::Msg("连接多次提前结束，稍后会自动续传".into()));
        }
    }

    file.sync_all()?;
    Ok(())
}

fn merge_segments(
    job_dir: &Path,
    segments: &[(u64, u64, PathBuf)],
    target: &Path,
    size: u64,
) -> Result<(), DownloadError> {
    if target.exists() {
        return Err(DownloadError::Exists);
    }
    let merged = job_dir.join("merged.part");
    if merged.exists() {
        fs::remove_file(&merged)?;
    }
    let mut output = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&merged)?;
    let mut written = 0u64;
    for (start, end, path) in segments {
        let expected = end - start + 1;
        let meta = fs::metadata(path)?;
        if meta.len() != expected {
            return Err(DownloadError::Msg("分段文件不完整，稍后会自动续传".into()));
        }
        let mut input = File::open(path)?;
        let copied = std::io::copy(&mut input, &mut output)?;
        if copied != expected {
            return Err(DownloadError::Msg("合并分段时读取不完整".into()));
        }
        written += copied;
    }
    output.sync_all()?;
    drop(output);
    if written != size {
        return Err(DownloadError::Msg("合并后大小与原文件不符".into()));
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    if target.exists() {
        let _ = fs::remove_file(&merged);
        return Err(DownloadError::Exists);
    }
    fs::rename(&merged, target).map_err(|e| DownloadError::Msg(format!("保存文件失败：{e}")))?;
    Ok(())
}

/// Downloads one file with bounded parallel range requests and resumable
/// per-segment cache files. `progress` is overwritten with the resume base.
#[allow(clippy::too_many_arguments)]
pub async fn download_file(
    http: Client,
    source: DownloadSource,
    root: &Path,
    relative: &str,
    fid: &str,
    size: u64,
    connections: usize,
    cancel: Arc<AtomicBool>,
    progress: Arc<AtomicU64>,
) -> Result<(), DownloadError> {
    download_file_impl(
        http,
        source,
        root,
        relative,
        fid,
        size,
        connections,
        cancel,
        progress,
        true,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn download_file_impl(
    http: Client,
    source: DownloadSource,
    root: &Path,
    relative: &str,
    fid: &str,
    size: u64,
    connections: usize,
    cancel: Arc<AtomicBool>,
    progress: Arc<AtomicU64>,
    enforce_host: bool,
) -> Result<(), DownloadError> {
    let target = target_path(root, relative)?;
    if target.exists() {
        return Err(DownloadError::Exists);
    }
    if size == 0 {
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut file = OpenOptions::new().create_new(true).write(true).open(&target)?;
        file.write_all(&[])?;
        return Ok(());
    }

    let job_dir = job_directory(root, fid);
    fs::create_dir_all(&job_dir)?;

    let meta_path = job_dir.join("meta.json");
    if let Ok(text) = fs::read_to_string(&meta_path) {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
            if value.get("size").and_then(|v| v.as_u64()) != Some(size) {
                return Err(DownloadError::Msg(
                    "缓存文件与原文件大小不一致，请清理 .quark-parts 后重试".into(),
                ));
            }
        }
    } else {
        fs::write(
            &meta_path,
            serde_json::json!({ "size": size, "segment_bytes": SEGMENT_BYTES }).to_string(),
        )?;
    }

    let segments: Vec<(u64, u64, PathBuf)> = segments_for(size)
        .into_iter()
        .map(|(start, end)| {
            let path = job_dir.join(format!("{start}-{end}.seg"));
            (start, end, path)
        })
        .collect();

    let mut base = 0u64;
    for (start, end, path) in &segments {
        let expected = end - start + 1;
        let have = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        if have > expected {
            return Err(DownloadError::Msg("分段缓存异常，请清理后重试".into()));
        }
        base += have;
    }
    progress.store(base, Ordering::Relaxed);

    let workers = connections.clamp(1, 16).min(segments.len().max(1));
    let stop = Arc::new(AtomicBool::new(false));
    let mut set: JoinSet<Result<(), DownloadError>> = JoinSet::new();
    let mut next = 0usize;

    loop {
        while next < segments.len() && set.len() < workers && !stop.load(Ordering::Relaxed) {
            let (start, end, path) = segments[next].clone();
            let http = http.clone();
            let source = source.clone();
            let cancel = cancel.clone();
            let progress = progress.clone();
            let stop_task = stop.clone();
            set.spawn(async move {
                if stop_task.load(Ordering::Relaxed) {
                    return Ok(());
                }
                fetch_segment(
                    http,
                    source,
                    start,
                    end,
                    path,
                    size,
                    cancel,
                    progress,
                    enforce_host,
                )
                .await
            });
            next += 1;
        }
        if set.is_empty() {
            break;
        }
        match set.join_next().await {
            Some(Ok(Ok(()))) => {}
            Some(Ok(Err(err))) => {
                stop.store(true, Ordering::Relaxed);
                set.abort_all();
                return Err(err);
            }
            Some(Err(_)) => {
                stop.store(true, Ordering::Relaxed);
                set.abort_all();
                return Err(DownloadError::Msg("下载任务异常终止".into()));
            }
            None => break,
        }
    }

    if cancel.load(Ordering::Relaxed) {
        return Err(DownloadError::Cancelled);
    }
    if next < segments.len() {
        return Err(DownloadError::Msg("下载未完成，稍后会自动续传".into()));
    }

    merge_segments(&job_dir, &segments, &target, size)?;
    let _ = fs::remove_dir_all(&job_dir);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segment_math() {
        assert_eq!(segments_for(0), vec![]);
        assert_eq!(segments_for(1), vec![(0, 0)]);
        assert_eq!(
            segments_for(SEGMENT_BYTES + 1),
            vec![(0, SEGMENT_BYTES - 1), (SEGMENT_BYTES, SEGMENT_BYTES)]
        );
    }

    #[test]
    fn sanitizes_names() {
        assert_eq!(sanitize_component("a/b"), Some("a_b".into()));
        assert_eq!(sanitize_component(".."), None);
        assert_eq!(sanitize_component("CON"), Some("_CON".into()));
    }

    #[test]
    fn parses_content_range() {
        assert!(check_content_range("bytes 0-99/100", 0, 99, 100));
        assert!(!check_content_range("bytes 0-98/100", 0, 99, 100));
        assert!(!check_content_range("bytes 0-99/*", 0, 99, 100));
    }

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "quark-dl-test-{}-{}",
            std::process::id(),
            name
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    async fn serve_ranges(data: Vec<u8>) -> std::net::SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let body = data.clone();
                tokio::spawn(async move {
                    let mut buffer = [0u8; 4096];
                    let Ok(read) = socket.read(&mut buffer).await else {
                        return;
                    };
                    let request = String::from_utf8_lossy(&buffer[..read]).to_string();
                    let range = request.lines().find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        if !name.eq_ignore_ascii_case("range") {
                            return None;
                        }
                        let (a, b) = value.trim().strip_prefix("bytes=")?.split_once('-')?;
                        Some((a.trim().parse::<u64>().ok()?, b.trim().parse::<u64>().ok()?))
                    });
                    let last = body.len() as u64 - 1;
                    let (start, end) = range.unwrap_or((0, last));
                    let start = start.min(last);
                    let end = end.min(last);
                    let slice = &body[start as usize..=end as usize];
                    let header = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nConnection: close\r\n\r\n",
                        slice.len(),
                        start,
                        end,
                        body.len()
                    );
                    let _ = socket.write_all(header.as_bytes()).await;
                    let _ = socket.write_all(slice).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        addr
    }

    fn sample_data(size: usize) -> Vec<u8> {
        (0..size).map(|i| ((i * 37 + 11) % 251) as u8).collect()
    }

    #[tokio::test]
    async fn downloads_ranges_and_merges() {
        let data = sample_data(SEGMENT_BYTES as usize + 5000);
        let addr = serve_ranges(data.clone()).await;
        let root = test_dir("merge");
        let source = DownloadSource {
            url: format!("http://{addr}/video"),
            cookie: String::new(),
            user_agent: "test".into(),
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(AtomicU64::new(0));
        download_file_impl(
            reqwest::Client::new(),
            source,
            &root,
            "sub/video.bin",
            "fid1",
            data.len() as u64,
            4,
            cancel,
            progress.clone(),
            false,
        )
        .await
        .unwrap();
        let output = fs::read(root.join("sub/video.bin")).unwrap();
        assert_eq!(output, data);
        assert_eq!(progress.load(Ordering::Relaxed), data.len() as u64);
        assert!(!root.join(".quark-parts").join("fid1").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn resumes_partial_segment() {
        let size = 2 * 1024 * 1024 + 123;
        let data = sample_data(size);
        let addr = serve_ranges(data.clone()).await;
        let root = test_dir("resume");
        let job_dir = root.join(".quark-parts").join("fid2");
        fs::create_dir_all(&job_dir).unwrap();
        fs::write(
            job_dir.join(format!("0-{}.seg", size as u64 - 1)),
            &data[..500_000],
        )
        .unwrap();
        let source = DownloadSource {
            url: format!("http://{addr}/video"),
            cookie: String::new(),
            user_agent: "test".into(),
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(AtomicU64::new(0));
        download_file_impl(
            reqwest::Client::new(),
            source,
            &root,
            "resume.bin",
            "fid2",
            size as u64,
            2,
            cancel,
            progress.clone(),
            false,
        )
        .await
        .unwrap();
        assert_eq!(fs::read(root.join("resume.bin")).unwrap(), data);
        assert_eq!(progress.load(Ordering::Relaxed), size as u64);
        let _ = fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn refuses_existing_target() {
        let root = test_dir("exists");
        fs::write(root.join("same.bin"), b"keep").unwrap();
        let source = DownloadSource {
            url: "http://127.0.0.1:1/x".into(),
            cookie: String::new(),
            user_agent: "test".into(),
        };
        let result = download_file_impl(
            reqwest::Client::new(),
            source,
            &root,
            "same.bin",
            "fid3",
            10,
            1,
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicU64::new(0)),
            false,
        )
        .await;
        assert!(matches!(result, Err(DownloadError::Exists)));
        let _ = fs::remove_dir_all(&root);
    }
}
