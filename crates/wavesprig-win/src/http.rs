//! HTTP GET：遵循系统的代理与证书设置，不弹界面，不使用缓存和 Cookie。

use std::fmt::Display;
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

use wavesprig_deploy::ports::{PortError, PortErrorKind};
use windows::Foundation::Uri;
use windows::Storage::Streams::{DataReader, InputStreamOptions};
use windows::Web::Http::Filters::{
    HttpBaseProtocolFilter, HttpCacheReadBehavior, HttpCacheWriteBehavior, HttpCookieUsageBehavior,
};
use windows::Web::Http::{HttpClient, HttpCompletionOption};
use windows::core::h;

use crate::error::port_error;

const STALL_TIMEOUT: Duration = Duration::from_secs(30);
const CANCEL_POLL: Duration = Duration::from_millis(50);
const CHUNK: u32 = 64 * 1024;

/// 把响应正文逐段交给 `receive`，它返回错误时中止。状态码不是 2xx、正文超过 `limit` 字节
/// 或短于 Content-Length、30 秒没有进展时失败。`cancelled` 置位后也返回错误，由调用方按该标志区分。
pub fn http_get(
    url: &str,
    limit: u64,
    cancelled: &AtomicBool,
    receive: impl FnMut(&[u8]) -> Result<(), PortError>,
) -> Result<(), PortError> {
    Get {
        url,
        limit,
        cancelled,
        stall_timeout: STALL_TIMEOUT,
    }
    .run(receive)
}

struct Get<'a> {
    url: &'a str,
    limit: u64,
    cancelled: &'a AtomicBool,
    stall_timeout: Duration,
}

impl Get<'_> {
    fn run(
        &self,
        mut receive: impl FnMut(&[u8]) -> Result<(), PortError>,
    ) -> Result<(), PortError> {
        let os = |e: windows::core::Error| port_error(format_args!("GET {}", self.url), &e);
        let uri = Uri::CreateUri(&self.url.into()).map_err(os)?;
        let request = client()
            .and_then(|client| {
                client.GetWithOptionAsync(&uri, HttpCompletionOption::ResponseHeadersRead)
            })
            .map_err(os)?;
        // 释放操作或关闭 HttpClient 都不会断开连接，必须取消操作本身。
        let response = self
            .wait(request.clone())
            .inspect_err(|_| _ = request.Cancel())?;
        if !response.IsSuccessStatusCode().map_err(os)? {
            let status = response.StatusCode().map_err(os)?.0;
            return Err(self.error(format_args!("HTTP status {status}")));
        }
        let content = response.Content().map_err(os)?;
        // 未提供 Content-Length 时为空。
        let expected = content
            .Headers()
            .and_then(|headers| headers.ContentLength()?.Value())
            .ok();
        let reader = content
            .ReadAsInputStreamAsync()
            .and_then(|stream| DataReader::CreateDataReader(&stream.join()?))
            .map_err(os)?;
        reader
            .SetInputStreamOptions(InputStreamOptions::Partial)
            .map_err(os)?;
        let mut chunk = Vec::new();
        let mut received = 0;
        loop {
            let load = reader.LoadAsync(CHUNK).map_err(os)?;
            let len = self.wait(load.clone()).inspect_err(|_| _ = load.Cancel())?;
            if len == 0 {
                break;
            }
            received += u64::from(len);
            if received > self.limit {
                return Err(self.error(format_args!("response exceeds {} bytes", self.limit)));
            }
            chunk.resize(len as usize, 0);
            reader.ReadBytes(&mut chunk).map_err(os)?;
            receive(&chunk)?;
        }
        // 连接提前断开时 HttpClient 仍当作正常结束。
        match expected {
            Some(expected) if expected != received => {
                Err(self.error(format_args!("received {received} of {expected} bytes")))
            }
            _ => Ok(()),
        }
    }

    fn wait<T>(
        &self,
        operation: impl IntoFuture<Output = windows::core::Result<T>>,
    ) -> Result<T, PortError> {
        let waker = Waker::from(Arc::new(Unpark(thread::current())));
        let mut context = Context::from_waker(&waker);
        let mut operation = pin!(operation.into_future());
        let deadline = Instant::now() + self.stall_timeout;
        loop {
            if self.cancelled.load(Ordering::Relaxed) {
                return Err(self.error("cancelled"));
            }
            if let Poll::Ready(result) = operation.as_mut().poll(&mut context) {
                return result.map_err(|e| port_error(format_args!("GET {}", self.url), &e));
            }
            if Instant::now() >= deadline {
                return Err(PortError {
                    kind: PortErrorKind::Timeout,
                    ..self.error("timed out")
                });
            }
            thread::park_timeout(CANCEL_POLL);
        }
    }

    fn error(&self, reason: impl Display) -> PortError {
        PortError::other(format!("GET {}: {reason}", self.url))
    }
}

struct Unpark(Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

fn client() -> windows::core::Result<HttpClient> {
    let filter = HttpBaseProtocolFilter::new()?;
    filter.SetAllowUI(false)?;
    filter.SetAutomaticDecompression(false)?;
    filter.SetCookieUsageBehavior(HttpCookieUsageBehavior::NoCookies)?;
    let cache = filter.CacheControl()?;
    cache.SetReadBehavior(HttpCacheReadBehavior::NoCache)?;
    cache.SetWriteBehavior(HttpCacheWriteBehavior::NoCache)?;
    let client = HttpClient::Create(&filter)?;
    client
        .DefaultRequestHeaders()?
        .UserAgent()?
        .ParseAdd(h!("WaveSprig"))?;
    Ok(client)
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{Ipv4Addr, TcpListener, TcpStream};
    use std::thread::JoinHandle;

    use super::*;

    fn listen() -> (TcpListener, String) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        (listener, url)
    }

    /// 应答一个请求后交给 `finish` 处理连接；返回收到的请求头。
    fn serve(
        response: &'static str,
        finish: impl FnOnce(TcpStream) + Send + 'static,
    ) -> (String, JoinHandle<Vec<String>>) {
        let (listener, url) = listen();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let request = BufReader::new(&stream)
                .lines()
                .map(Result::unwrap)
                .take_while(|line| !line.is_empty())
                .collect();
            stream.write_all(response.as_bytes()).unwrap();
            finish(stream);
            request
        });
        (url, server)
    }

    fn wait_for_disconnect(mut stream: TcpStream) {
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let error = stream.read(&mut [0]).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::ConnectionReset);
    }

    fn get(url: &str) -> Result<Vec<u8>, PortError> {
        let mut body = Vec::new();
        http_get(url, 4, &AtomicBool::new(false), |chunk| {
            body.extend_from_slice(chunk);
            Ok(())
        })?;
        Ok(body)
    }

    #[test]
    fn delivers_body_and_identifies_only_as_wavesprig() {
        let (url, server) = serve("HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nbody", drop);
        assert_eq!(get(&url).unwrap(), b"body");
        let request = server.join().unwrap();
        assert!(
            request.contains(&"User-Agent: WaveSprig".to_owned()),
            "{request:?}"
        );
    }

    #[test]
    fn rejects_bad_status_oversized_and_truncated_bodies() {
        for (response, reason) in [
            ("HTTP/1.1 404 Not Found\r\n\r\n", "HTTP status 404"),
            ("HTTP/1.1 200 OK\r\n\r\nlarge", "response exceeds 4 bytes"),
            (
                "HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\ncut",
                "received 3 of 4 bytes",
            ),
        ] {
            let (url, server) = serve(response, drop);
            let error = get(&url).unwrap_err();
            assert!(error.message.ends_with(reason), "{error}");
            server.join().unwrap();
        }
    }

    #[test]
    fn stalled_response_times_out_and_disconnects() {
        let (url, server) = serve("", wait_for_disconnect);
        let error = Get {
            url: &url,
            limit: 4,
            cancelled: &AtomicBool::new(false),
            stall_timeout: Duration::from_millis(200),
        }
        .run(|_| Ok(()))
        .unwrap_err();
        assert_eq!(error.kind, PortErrorKind::Timeout, "{error}");
        server.join().unwrap();
    }

    #[test]
    fn cancelling_a_stalled_body_disconnects() {
        let (url, server) = serve(
            "HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\ncut",
            wait_for_disconnect,
        );
        let cancelled = AtomicBool::new(false);
        let error = http_get(&url, 4, &cancelled, |_| {
            cancelled.store(true, Ordering::Relaxed);
            Ok(())
        })
        .unwrap_err();
        assert!(error.message.ends_with("cancelled"), "{error}");
        server.join().unwrap();
    }

    #[test]
    fn connection_errors_carry_the_system_reason() {
        let (listener, url) = listen();
        drop(listener);
        let error = get(&url).unwrap_err();
        assert!(
            error
                .message
                .ends_with("A connection with the server could not be established"),
            "{error}"
        );
    }
}
