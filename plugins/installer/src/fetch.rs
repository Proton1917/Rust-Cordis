//! 有界下载传输：支持 `file://`、`http://`（原生 hyper）与 `https://`（系统 curl），并按镜像顺序回退。

use bytes::Bytes;
use cordis_sdk::{Error, Result};
use http::{Request, StatusCode};
use http_body_util::{BodyExt, Empty};
use hyper_util::rt::TokioIo;
use std::time::Duration;
use tokio::net::TcpStream;
use url::Url;

const MAX_REDIRECTS: usize = 5;

pub(crate) fn resolve_candidates(
    artifact_url: &str,
    index_base: Option<&str>,
    mirrors: &[String],
) -> Vec<String> {
    let mut candidates = Vec::new();
    let trimmed = artifact_url.trim();
    let is_absolute = trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
        || trimmed.starts_with("file://");
    if is_absolute {
        candidates.push(trimmed.to_owned());
        if let Ok(parsed) = Url::parse(trimmed) {
            let suffix = parsed.path().trim_start_matches('/');
            for mirror in mirrors {
                if let Some(joined) = join_base(mirror, suffix)
                    && !candidates.contains(&joined)
                {
                    candidates.push(joined);
                }
            }
        }
    } else {
        if let Some(base) = index_base
            && let Some(joined) = join_base(base, trimmed)
        {
            candidates.push(joined);
        }
        for mirror in mirrors {
            if let Some(joined) = join_base(mirror, trimmed)
                && !candidates.contains(&joined)
            {
                candidates.push(joined);
            }
        }
    }
    candidates
}

fn join_base(base: &str, relative: &str) -> Option<String> {
    let base_trimmed = base.trim_end_matches('/');
    let rel_trimmed = relative.trim_start_matches('/');
    if base_trimmed.is_empty() {
        return None;
    }
    Some(format!("{base_trimmed}/{rel_trimmed}"))
}

pub(crate) fn base_dir_url(index_url: &str) -> Option<String> {
    let parsed = Url::parse(index_url).ok()?;
    let mut base = parsed.clone();
    {
        let mut segments = base.path_segments_mut().ok()?;
        segments.pop();
    }
    Some(base.to_string().trim_end_matches('/').to_owned())
}

pub(crate) async fn fetch_with_fallback(
    candidates: &[String],
    timeout: Duration,
    max_bytes: usize,
) -> Result<(String, Vec<u8>)> {
    if candidates.is_empty() {
        return Err(Error::new(2, "未解析出任何可下载的候选地址"));
    }
    let mut errors = Vec::new();
    for candidate in candidates {
        match fetch_bytes(candidate, timeout, max_bytes).await {
            Ok(bytes) => return Ok((candidate.clone(), bytes)),
            Err(problem) => errors.push(format!("{candidate}: {problem}")),
        }
    }
    Err(Error::new(
        1,
        format!("所有源与镜像均下载失败：{}", errors.join("; ")),
    ))
}

pub(crate) async fn fetch_bytes(url: &str, timeout: Duration, max_bytes: usize) -> Result<Vec<u8>> {
    let parsed = Url::parse(url).map_err(|e| Error::new(2, format!("无效 URL {url}: {e}")))?;
    match parsed.scheme() {
        "file" => fetch_file(&parsed, max_bytes).await,
        "http" => tokio::time::timeout(timeout, fetch_http(url, max_bytes))
            .await
            .map_err(|_| Error::new(6, format!("HTTP 下载超时：{url}")))?,
        "https" => fetch_https_via_curl(url, timeout, max_bytes).await,
        scheme => Err(Error::new(2, format!("不支持的下载协议：{scheme}"))),
    }
}

async fn fetch_file(url: &Url, max_bytes: usize) -> Result<Vec<u8>> {
    let path = url
        .to_file_path()
        .map_err(|()| Error::new(2, format!("无法解析本地文件路径：{url}")))?;
    let meta = tokio::fs::metadata(&path)
        .await
        .map_err(|e| Error::new(1, format!("读取本地源元数据失败 {}：{e}", path.display())))?;
    if meta.len() as usize > max_bytes {
        return Err(Error::new(
            8,
            format!("文件大小 {} 超过上限 {max_bytes}", meta.len()),
        ));
    }
    tokio::fs::read(&path)
        .await
        .map_err(|e| Error::new(1, format!("读取本地源失败 {}：{e}", path.display())))
}

async fn fetch_http(initial_url: &str, max_bytes: usize) -> Result<Vec<u8>> {
    let mut current = Url::parse(initial_url)
        .map_err(|e| Error::new(2, format!("无效 HTTP URL {initial_url}: {e}")))?;
    for _ in 0..=MAX_REDIRECTS {
        if current.scheme() != "http" {
            return Err(Error::new(
                2,
                format!("HTTP 重定向目标不受支持：{}", current.scheme()),
            ));
        }
        let host = current
            .host_str()
            .ok_or_else(|| Error::new(2, format!("URL 缺少主机名：{current}")))?
            .to_owned();
        let port = current.port_or_known_default().unwrap_or(80);
        let addr = format!("{host}:{port}");
        let stream = TcpStream::connect(&addr)
            .await
            .map_err(|e| Error::new(1, format!("连接 {addr} 失败：{e}")))?;
        let io = TokioIo::new(stream);
        let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
            .await
            .map_err(|e| Error::new(1, format!("HTTP 握手失败 {addr}：{e}")))?;
        let driver = tokio::spawn(async move {
            let _ = conn.await;
        });

        let path_and_query = match current.query() {
            Some(q) => format!("{}?{q}", current.path()),
            None => current.path().to_owned(),
        };
        let host_header = match current.port() {
            Some(p) => format!("{host}:{p}"),
            None => host.clone(),
        };
        let request = Request::builder()
            .method("GET")
            .uri(path_and_query)
            .header(http::header::HOST, host_header)
            .header(http::header::USER_AGENT, "cordis-installer/0.1.0")
            .body(Empty::<Bytes>::new())
            .map_err(|e| Error::new(2, format!("构造 HTTP 请求失败：{e}")))?;

        let response = sender
            .send_request(request)
            .await
            .map_err(|e| Error::new(1, format!("发送 HTTP 请求失败 {current}：{e}")))?;
        let status = response.status();
        if status.is_redirection() {
            let location = response
                .headers()
                .get(http::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| Error::new(1, format!("重定向缺少 Location 头：{current}")))?;
            current = current
                .join(location)
                .map_err(|e| Error::new(2, format!("解析重定向地址失败：{e}")))?;
            driver.abort();
            continue;
        }
        if status != StatusCode::OK {
            driver.abort();
            return Err(Error::new(
                1,
                format!("HTTP 请求失败 {}：{status}", current),
            ));
        }

        let mut body = response.into_body();
        let mut out = Vec::new();
        while let Some(frame) = body.frame().await {
            let frame = frame.map_err(|e| Error::new(1, format!("读取响应体失败：{e}")))?;
            if let Some(chunk) = frame.data_ref() {
                if out.len().saturating_add(chunk.len()) > max_bytes {
                    driver.abort();
                    return Err(Error::new(8, format!("下载载荷超过上限 {max_bytes} 字节")));
                }
                out.extend_from_slice(chunk);
            }
        }
        driver.abort();
        return Ok(out);
    }
    Err(Error::new(1, format!("HTTP 重定向超过 {MAX_REDIRECTS} 次")))
}

async fn fetch_https_via_curl(url: &str, timeout: Duration, max_bytes: usize) -> Result<Vec<u8>> {
    let seconds = timeout.as_secs().max(1).to_string();
    let max_filesize = max_bytes.to_string();
    let program = if cfg!(windows) { "curl.exe" } else { "curl" };
    let output = tokio::process::Command::new(program)
        .args([
            "--fail",
            "--location",
            "--silent",
            "--show-error",
            "--max-time",
            &seconds,
            "--max-filesize",
            &max_filesize,
            url,
        ])
        .output()
        .await
        .map_err(|e| Error::new(1, format!("执行 {program} 下载 {url} 失败：{e}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(Error::new(
            1,
            format!("HTTPS 下载失败 {url}：{}", stderr.trim()),
        ));
    }
    if output.stdout.len() > max_bytes {
        return Err(Error::new(8, format!("下载载荷超过上限 {max_bytes} 字节")));
    }
    Ok(output.stdout)
}
