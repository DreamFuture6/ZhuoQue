//! 模型和更新复用系统 curl，只允许 HTTPS 跳转，按实际响应大小报告进度。
use crate::Result;
use std::{
    io::{BufRead, BufReader, Read},
    process::{Command, Stdio},
};
pub const GITHUB_REPO: &str = concat!("/DreamFuture6/", env!("CARGO_PKG_NAME"));

// --include 保留各跳的响应头，只有最终 200 响应的长度才是下载总量。
fn content_length(input: &mut impl BufRead) -> Result<Option<u64>> {
    let mut headers = input.take(64 * 1024);
    let mut line = Vec::new();
    let mut status = None;
    let mut size = None;
    loop {
        line.clear();
        if headers.read_until(b'\n', &mut line)? == 0 {
            return Err("下载响应头无效".into());
        }
        let line = line.trim_ascii();
        if line.starts_with(b"HTTP/") {
            status = std::str::from_utf8(line)?
                .split_whitespace()
                .nth(1)
                .and_then(|s| s.parse::<u16>().ok());
            size = None;
        } else if line.is_empty() {
            match status.take() {
                Some(200) => return Ok(size),
                Some(100..=199 | 300..=399) => continue,
                _ => return Err("下载响应状态无效".into()),
            }
        } else if line
            .get(..15)
            .is_some_and(|v| v.eq_ignore_ascii_case(b"content-length:"))
        {
            size = Some(std::str::from_utf8(line[15..].trim_ascii())?.parse()?);
        }
    }
}

pub fn get(
    host: &str,
    path: &str,
    limit: u64,
    mut write: impl FnMut(&[u8], u64, Option<u64>) -> Result<()>,
) -> Result<u64> {
    let mut child = Command::new("curl")
        .args([
            "-q",
            "--fail",
            "--silent",
            "--show-error",
            "--proto",
            "=https",
            "--location",
            "--proto-redir",
            "=https",
            "--max-redirs",
            "5",
            "--include",
            "--suppress-connect-headers",
            "--connect-timeout",
            "15",
            "--max-time",
            "600",
            "--max-filesize",
            &limit.to_string(),
        ])
        .arg(format!("https://{host}{path}"))
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("请安装 curl：{e}"))?;
    let result = (|| -> Result<_> {
        let mut input = BufReader::new(child.stdout.take().unwrap());
        let total = content_length(&mut input)?;
        if total.is_some_and(|n| n > limit) {
            return Err("下载文件过大".into());
        }
        let mut data = [0; 32768];
        let mut size = 0;
        loop {
            let n = input.read(&mut data)?;
            if n == 0 {
                if total.is_some_and(|n| n != size) {
                    return Err("文件下载不完整".into());
                }
                return Ok(size);
            }
            size += n as u64;
            if size > limit {
                return Err("下载文件过大".into());
            }
            write(&data[..n], size, total)?;
        }
    })();
    if result.is_err() {
        let _ = child.kill();
    }
    if !child.wait()?.success() && result.is_ok() {
        return Err("下载失败，请检查网络".into());
    }
    result
}

#[test]
fn progress_uses_final_response_without_reading_payload() -> Result<()> {
    let mut data =
        &b"HTTP/2 302\r\nContent-Length: 0\r\n\r\nHTTP/2 200\r\ncontent-length: 3\r\n\r\nabc"[..];
    assert_eq!(content_length(&mut data)?, Some(3));
    assert_eq!(data, b"abc");
    assert!(content_length(&mut &b"HTTP/2 404\r\n\r\n"[..]).is_err());
    assert!(content_length(&mut &b"HTTP/2 302\r\n\r\n"[..]).is_err());
    Ok(())
}
