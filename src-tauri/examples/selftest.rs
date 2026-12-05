//! Read-only diagnostic against the live Quark API.
//!
//! Usage:
//!   cargo run --example selftest -- [share-url] [--cookie /path/to/cookie.txt] [--probe] [--download-test]
//!
//! It never prints cookies, share tokens, signed URLs or file names.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use quark_downloader::download;
use quark_downloader::quark::{self, AccountState, QuarkClient};
use quark_downloader::share_url;

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut cookie_path = None;
    let mut probe = false;
    let mut download_test = false;
    let mut input = "https://pan.quark.cn/s/d0d3bce6036e".to_string();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--cookie" => {
                if i + 1 < args.len() {
                    cookie_path = Some(args[i + 1].clone());
                    i += 2;
                } else {
                    i += 1;
                }
            }
            "--probe" => {
                probe = true;
                i += 1;
            }
            "--download-test" => {
                download_test = true;
                i += 1;
            }
            value if !value.starts_with("--") => {
                input = value.to_string();
                i += 1;
            }
            _ => i += 1,
        }
    }

    let parsed = match share_url::parse_share_url(&input) {
        Ok(parsed) => parsed,
        Err(err) => {
            println!("URL 解析失败：{err}");
            return;
        }
    };
    println!(
        "URL 解析成功：id长度={} 提取码={} 子目录={}",
        parsed.pwd_id.len(),
        if parsed.passcode.is_some() { "有" } else { "无" },
        if parsed.sub_fid.is_some() { "有" } else { "无" }
    );

    let cookie = cookie_path
        .as_ref()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());

    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(60))
        .user_agent(quark::UA)
        .build()
        .expect("http client");

    if let Some(cookie) = &cookie {
        match quark::account_state(&http, cookie).await {
            AccountState::Valid(_) => println!("账号状态：有效"),
            AccountState::Invalid => println!("账号状态：已失效"),
            AccountState::Unknown => println!("账号状态：无法确认"),
        }
    } else {
        println!("账号状态：未提供 Cookie");
    }

    let client = QuarkClient::new(http.clone(), cookie.clone());
    let stoken = match client
        .share_token(&parsed.pwd_id, parsed.passcode.as_deref().unwrap_or(""))
        .await
    {
        Ok(token) => {
            println!("分享令牌：获取成功");
            token
        }
        Err(err) => {
            println!("分享令牌：失败（{}）", err.to_frontend());
            return;
        }
    };

    let files = match client
        .list_share(
            &parsed.pwd_id,
            &stoken,
            parsed.sub_fid.as_deref().unwrap_or("0"),
        )
        .await
    {
        Ok(files) => files,
        Err(err) => {
            println!("分享列表：失败（{}）", err.to_frontend());
            return;
        }
    };
    let total: u64 = files.iter().map(|f| f.size).sum();
    println!("分享列表：{} 个文件，共 {} 字节", files.len(), total);

    if cookie.is_none() {
        println!("未提供 Cookie，跳过取链与分段探测。");
        return;
    }

    let mut sorted = files;
    sorted.sort_by_key(|f| f.size);
    for file in sorted.iter().take(3) {
        match client
            .download_info(
                &parsed.pwd_id,
                &stoken,
                &file.fid,
                &file.share_fid_token,
            )
            .await
        {
            Ok(source) => {
                println!("取链：成功（文件 {} 字节，{} 个连接）", file.size, 8);
                if probe {
                    match download::probe_ranges(&http, &source, file.size, 8).await {
                        Ok(bytes) => println!("分段探测：成功，读取 {bytes} 字节且范围校验通过"),
                        Err(err) => println!("分段探测：失败（{err}）"),
                    }
                }
                if download_test {
                    let root = std::env::temp_dir().join(format!(
                        "quark-selftest-{}",
                        std::process::id()
                    ));
                    let _ = std::fs::remove_dir_all(&root);
                    if let Err(err) = std::fs::create_dir_all(&root) {
                        println!("下载测试：无法创建临时目录（{err}）");
                        return;
                    }
                    let cancel = Arc::new(AtomicBool::new(false));
                    let progress = Arc::new(AtomicU64::new(0));
                    let task_root = root.clone();
                    let task_http = http.clone();
                    let task_path = file.path.clone();
                    let task_fid = file.fid.clone();
                    let task_size = file.size;
                    let task_progress = progress.clone();
                    let handle = tokio::spawn(async move {
                        download::download_file(
                            task_http,
                            source,
                            &task_root,
                            &task_path,
                            &task_fid,
                            task_size,
                            8,
                            cancel,
                            task_progress,
                        )
                        .await
                    });
                    while !handle.is_finished() {
                        tokio::time::sleep(Duration::from_secs(3)).await;
                        println!(
                            "下载测试进度：{} / {} 字节",
                            progress.load(Ordering::Relaxed),
                            file.size
                        );
                    }
                    match handle.await {
                        Ok(Ok(())) => println!("下载测试：完整下载并合并成功"),
                        Ok(Err(err)) => println!("下载测试：失败（{err}）"),
                        Err(_) => println!("下载测试：任务异常终止"),
                    }
                    let _ = std::fs::remove_dir_all(&root);
                }
                return;
            }
            Err(err) => println!("取链失败：{}", err.to_frontend()),
        }
    }
}
