//! Timeouts against a local stub server that hangs. Real time with short
//! durations; every test ends well under a second.

use std::time::Duration;

use futures_util::StreamExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpSocket, TcpStream};

use cleverhans_core::error::{LlmError, LlmTimeout};
use cleverhans_core::seams::{ChatRole, ChatTurn, CompletionChunk, CompletionRequest, LlmProvider};
use cleverhans_llm_ollama::{LlmTimeouts, OllamaConfig, OllamaProvider};

const HEADERS: &[u8] =
    b"HTTP/1.1 200 OK\r\ncontent-type: application/x-ndjson\r\nconnection: close\r\n\r\n";

/// What the stub does once it has read a request. It never closes the
/// connection.
#[derive(Clone, Copy)]
enum Stub {
    /// Sends nothing at all.
    Silent,
    /// Sends the headers and these bytes, then nothing more.
    SendThenHang(&'static [u8]),
    /// Sends the headers, then these bytes every 50 ms, forever.
    Trickle(&'static [u8]),
}

async fn serve(stub: Stub) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut request = vec![0; 64 * 1024];
                let _ = socket.read(&mut request).await;
                match stub {
                    Stub::Silent => {}
                    Stub::SendThenHang(bytes) => {
                        let _ = socket.write_all(HEADERS).await;
                        let _ = socket.write_all(bytes).await;
                    }
                    Stub::Trickle(bytes) => {
                        let _ = socket.write_all(HEADERS).await;
                        loop {
                            if socket.write_all(bytes).await.is_err() {
                                return;
                            }
                            tokio::time::sleep(Duration::from_millis(50)).await;
                        }
                    }
                }
                std::future::pending::<()>().await;
            });
        }
    });
    format!("http://{addr}")
}

/// A listener whose accept queue is full and which never accepts. Linux
/// drops a new connection attempt (so it hangs); macOS refuses it, which is
/// why the connect test runs on Linux only. The provider has no TLS, so the
/// handshake trick of the other providers' tests does not apply.
async fn full_backlog() -> (String, TcpListener, Vec<TcpStream>) {
    let socket = TcpSocket::new_v4().expect("socket");
    socket
        .bind("127.0.0.1:0".parse().expect("addr"))
        .expect("bind");
    let listener = socket.listen(1).expect("listen");
    let addr = listener.local_addr().expect("addr");
    let mut held = Vec::new();
    while let Ok(Ok(stream)) =
        tokio::time::timeout(Duration::from_millis(50), TcpStream::connect(addr)).await
    {
        held.push(stream);
        assert!(held.len() < 64, "the accept queue never filled");
    }
    (format!("http://{addr}"), listener, held)
}

fn provider(base_url: String, deadline_ms: u64, idle_ms: u64) -> OllamaProvider {
    let mut config = OllamaConfig::new("m".to_owned());
    config.base_url = base_url;
    config.timeouts = LlmTimeouts {
        connect: Duration::from_millis(100),
        deadline: Duration::from_millis(deadline_ms),
        idle: Duration::from_millis(idle_ms),
    };
    OllamaProvider::new(config)
}

fn request() -> CompletionRequest {
    CompletionRequest {
        messages: vec![ChatTurn {
            role: ChatRole::User,
            content: "hej".to_owned(),
        }],
        tools: vec![],
    }
}

/// Opens the stream and collects it until the first error.
async fn stream_until_error(provider: &OllamaProvider) -> (Vec<CompletionChunk>, LlmError) {
    let mut stream = match provider.complete_stream(request()).await {
        Ok(stream) => stream,
        Err(err) => return (Vec::new(), err),
    };
    let mut chunks = Vec::new();
    while let Some(item) = stream.next().await {
        match item {
            Ok(chunk) => chunks.push(chunk),
            Err(err) => return (chunks, err),
        }
    }
    panic!("the stream ended without an error: {chunks:?}");
}

fn assert_timeout(err: &LlmError, kind: LlmTimeout, after_ms: u64) {
    assert!(
        matches!(err, LlmError::Timeout { kind: k, after }
            if *k == kind && *after == Duration::from_millis(after_ms)),
        "got {err:?}"
    );
}

#[tokio::test]
async fn a_stream_that_stops_sending_hits_the_idle_timeout() {
    let base_url = serve(Stub::SendThenHang(
        b"{\"message\": {\"role\": \"assistant\", \"content\": \"Hej\"}, \"done\": false}\n",
    ))
    .await;

    let (chunks, err) = stream_until_error(&provider(base_url, 5000, 150)).await;

    assert_eq!(chunks, vec![CompletionChunk::TextDelta("Hej".to_owned())]);
    assert_timeout(&err, LlmTimeout::Idle, 150);
}

#[tokio::test]
async fn a_stream_that_never_ends_hits_the_deadline() {
    let base_url = serve(Stub::Trickle(b"\n")).await;

    let (_, err) = stream_until_error(&provider(base_url, 400, 200)).await;

    assert_timeout(&err, LlmTimeout::Deadline, 400);
}

#[tokio::test]
async fn a_server_that_never_answers_a_stream_hits_the_deadline() {
    let base_url = serve(Stub::Silent).await;

    let (_, err) = stream_until_error(&provider(base_url, 200, 100)).await;

    assert_timeout(&err, LlmTimeout::Deadline, 200);
}

#[tokio::test]
async fn a_server_that_never_answers_a_completion_hits_the_deadline() {
    let base_url = serve(Stub::Silent).await;

    let err = provider(base_url, 200, 100)
        .complete(request())
        .await
        .expect_err("deadline");

    assert_timeout(&err, LlmTimeout::Deadline, 200);
}

#[tokio::test]
#[cfg_attr(
    not(target_os = "linux"),
    ignore = "only Linux drops a connection to a full accept queue"
)]
async fn a_server_that_never_accepts_hits_the_connect_timeout() {
    let (base_url, _listener, _held) = full_backlog().await;

    let (_, err) = stream_until_error(&provider(base_url, 5000, 5000)).await;

    assert_timeout(&err, LlmTimeout::Connect, 100);
}
