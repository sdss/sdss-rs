//! Connection to Tron as a client.

use std::io;
use std::time::Duration;

use anyhow::Context;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::time::{sleep, timeout};

use crate::hub::HubReply;
use crate::keepalive;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Wait before connecting again, which is doubled after each failure. Tron stops for one
/// second each time that a client connects, so this should not be too short.
const MIN_DELAY: Duration = Duration::from_secs(5);
const MAX_DELAY: Duration = Duration::from_secs(20);

/// Number of lines that can be waiting to be sent to Tron.
const MAX_QUEUED_LINES: usize = 256;

/// Something that happened in the connection to Tron.
#[derive(Debug)]
pub enum Event {
    /// The connection was established. The lines put in the channel are sent to Tron. Each
    /// connection has its own channel, so that a line is never sent after connecting again.
    Connected(mpsc::Sender<String>),
    Reply(HubReply),
    Disconnected,
}

/// Connects to Tron and puts what happens in the channel, until it is closed. If the
/// connection fails or is lost, it connects again.
pub async fn run(host: &str, port: u16, events: mpsc::Sender<Event>) {
    let mut delay = MIN_DELAY;
    while !events.is_closed() {
        match connect(host, port).await {
            Ok(stream) => {
                log::info!("Connected to Tron at {host}:{port}.");
                delay = MIN_DELAY;
                match exchange(stream, &events).await {
                    Ok(()) => log::warn!("Tron closed the connection."),
                    Err(error) => log::warn!("The connection to Tron was lost: {error}."),
                }
                if events.send(Event::Disconnected).await.is_err() {
                    return;
                }
            }
            Err(error) => log::error!("{error:#}."),
        }
        log::info!(
            "Connecting again to Tron in {} seconds.",
            delay.as_secs()
        );
        sleep(delay).await;
        delay = (delay * 2).min(MAX_DELAY);
    }
}

async fn connect(host: &str, port: u16) -> anyhow::Result<TcpStream> {
    timeout(CONNECT_TIMEOUT, TcpStream::connect((host, port)))
        .await
        .context("timed out")
        .and_then(|result| {
            let stream = result?;
            keepalive::enable(&stream)?;
            Ok(stream)
        })
        .with_context(|| format!("failed to connect to Tron at {host}:{port}"))
}

/// Receives replies and sends lines until the connection is closed.
async fn exchange(stream: TcpStream, events: &mpsc::Sender<Event>) -> io::Result<()> {
    let (reader, mut writer) = stream.into_split();
    let (sender, mut lines) = mpsc::channel::<String>(MAX_QUEUED_LINES);
    if events.send(Event::Connected(sender)).await.is_err() {
        return Ok(());
    }
    let write = async {
        while let Some(line) = lines.recv().await {
            writer.write_all(format!("{line}\n").as_bytes()).await?;
        }
        // Nothing else can be sent, but there can be more replies.
        std::future::pending().await
    };
    tokio::select! {
        result = read_replies(reader, events) => result,
        result = write => result,
    }
}

/// Puts the replies in the channel until the connection or the channel are closed. Lines
/// that are not valid are logged and skipped.
async fn read_replies(
    stream: impl AsyncRead + Unpin,
    events: &mpsc::Sender<Event>,
) -> io::Result<()> {
    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();
    while reader.read_until(b'\n', &mut line).await? > 0 {
        let text = String::from_utf8_lossy(&line);
        if let Some(reply) = HubReply::parse(&text) {
            if events.send(Event::Reply(reply)).await.is_err() {
                break;
            }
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
        let (sender, mut events) = mpsc::channel(10);
        read_replies(input.as_slice(), &sender).await.unwrap();
        drop(sender);

        let mut raw = Vec::new();
        while let Some(event) = events.recv().await {
            let Event::Reply(reply) = event else {
                panic!("{event:?}");
            };
            raw.push(reply.raw);
        }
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
