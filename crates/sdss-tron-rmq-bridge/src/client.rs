//! Connection to Tron as a client.

use std::time::Duration;

use anyhow::Context;
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::net::TcpStream;
use tokio::time::{sleep, timeout};

use crate::hub::HubReply;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Wait before connecting again, which is doubled after each failure. Tron stops for one
/// second each time that a client connects, so this should not be too short.
const MIN_DELAY: Duration = Duration::from_secs(5);
const MAX_DELAY: Duration = Duration::from_secs(60);

/// Connects to Tron and calls `handler` with each reply. If the connection fails or is
/// closed, it connects again. It never sends anything to Tron.
pub async fn listen(host: &str, port: u16, mut handler: impl FnMut(HubReply)) {
    let mut delay = MIN_DELAY;
    loop {
        match connect(host, port).await {
            Ok(stream) => {
                log::info!("Connected to Tron at {host}:{port}.");
                delay = MIN_DELAY;
                match read_replies(stream, &mut handler).await {
                    Ok(()) => log::warn!("Tron closed the connection."),
                    Err(error) => log::warn!("The connection to Tron was lost: {error}."),
                }
            }
            Err(error) => log::error!("{error:#}."),
        }
        log::info!("Connecting again in {} seconds.", delay.as_secs());
        sleep(delay).await;
        delay = (delay * 2).min(MAX_DELAY);
    }
}

async fn connect(host: &str, port: u16) -> anyhow::Result<TcpStream> {
    timeout(CONNECT_TIMEOUT, TcpStream::connect((host, port)))
        .await
        .context("timed out")
        .and_then(|result| Ok(result?))
        .with_context(|| format!("failed to connect to Tron at {host}:{port}"))
}

/// Calls `handler` with each reply until the connection is closed. Lines that are not valid
/// are logged and skipped.
async fn read_replies(
    stream: impl AsyncRead + Unpin,
    handler: &mut impl FnMut(HubReply),
) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();
    while reader.read_until(b'\n', &mut line).await? > 0 {
        let text = String::from_utf8_lossy(&line);
        if let Some(reply) = HubReply::parse(&text) {
            handler(reply);
        } else if !text.trim().is_empty() {
            log::warn!(
                "Skipping a line that is not valid: {:?}.",
                text.trim_end()
            );
        }
        line.clear();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn skips_lines_that_are_not_valid() {
        let input = b".tcc 0 tcc i a=1\n\nnot valid\n.tcc 0 tcc i text=\"\xff\"\r\n.mcp 0 mcp :";
        let mut replies = Vec::new();
        read_replies(input.as_slice(), &mut |reply| replies.push(reply))
            .await
            .unwrap();
        let raw: Vec<_> = replies.iter().map(|reply| reply.raw.as_str()).collect();
        assert_eq!(
            raw,
            [
                ".tcc 0 tcc i a=1",
                ".tcc 0 tcc i text=\"\u{fffd}\"",
                ".mcp 0 mcp :"
            ]
        );
    }
}
