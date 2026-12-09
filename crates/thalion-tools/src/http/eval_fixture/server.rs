use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::{EvalReferenceCase, Failure, Response};

pub(super) async fn get(
    case: EvalReferenceCase,
    timeout: Duration,
    received: &AtomicUsize,
) -> Result<Response, Failure> {
    let fixture_url = reqwest::Url::parse(case.url()).map_err(|_| Failure::Denied)?;
    let path = fixture_url.path();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .map_err(|_| Failure::Network)?;
    let address = listener.local_addr().map_err(|_| Failure::Network)?;
    let client = reqwest::Client::builder()
        .http1_only()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .timeout(timeout)
        .build()
        .map_err(|_| Failure::Network)?;
    let request = client.get(format!("http://{address}{path}"));
    let ((), response) = tokio::try_join!(serve(listener, path, case, received), async {
        request.send().await.map_err(|_| Failure::Network)
    })?;
    Ok(response.into())
}

async fn serve(
    listener: TcpListener,
    path: &str,
    case: EvalReferenceCase,
    received: &AtomicUsize,
) -> Result<(), Failure> {
    let (mut socket, _) = listener.accept().await.map_err(|_| Failure::Network)?;
    let mut head = [0; 2048];
    let mut used = 0;
    loop {
        let count = socket
            .read(&mut head[used..])
            .await
            .map_err(|_| Failure::Network)?;
        if count == 0 {
            return Err(Failure::Network);
        }
        used += count;
        if head[..used].windows(4).any(|bytes| bytes == b"\r\n\r\n") {
            break;
        }
    }
    if !head[..used].starts_with(format!("GET {path} HTTP/1.1\r\n").as_bytes()) {
        return Err(Failure::Denied);
    }
    received.fetch_add(1, Ordering::Relaxed);
    let (content_type, body) = case.content();
    let header = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    socket
        .write_all(header.as_bytes())
        .await
        .map_err(|_| Failure::Network)?;
    socket.write_all(body).await.map_err(|_| Failure::Network)
}
