//! Connection to RabbitMQ.
//!
//! The exchange and the queues are declared with the same options as in CLU, which is
//! required to share them.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, anyhow, bail};
use futures_util::StreamExt;
use futures_util::stream::{SelectAll, select_all};
use lapin::message::Delivery;
use lapin::options::{
    BasicConsumeOptions, BasicPublishOptions, ExchangeDeclareOptions, QueueBindOptions,
    QueueDeclareOptions,
};
use lapin::types::{AMQPValue, FieldTable, ShortString};
use lapin::uri::AMQPUri;
use lapin::{BasicProperties, Channel, Connection, ConnectionProperties, Consumer, ExchangeKind};
use serde::Deserialize;
use tokio::time::{sleep, timeout};

use crate::commands::Command;
use crate::message::Message;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const RECONNECT_DELAY: Duration = Duration::from_secs(5);

/// Longest line from Tron included in the headers, which are limited by the size of the
/// frames (128 KiB by default).
const MAX_RAW: usize = 32 * 1024;

/// AMQP code of the error returned if an exclusive queue is in use by another connection.
const RESOURCE_LOCKED: u16 = 405;

/// How to connect to RabbitMQ.
#[derive(Debug, Clone)]
pub struct Settings {
    pub url: String,
    pub exchange: String,
    /// Actors whose commands are received.
    pub actors: Vec<String>,
}

/// A connection to RabbitMQ.
pub struct Broker {
    connection: Connection,
    channel: Channel,
    exchange: ShortString,
    consumers: SelectAll<Consumer>,
}

impl Broker {
    /// Connects to RabbitMQ, trying again if it is not available.
    ///
    /// If `strict`, it fails if the connection is rejected, for example because the
    /// credentials are not valid or there is another actor with the same name.
    pub async fn connect(settings: &Settings, strict: bool) -> anyhow::Result<Self> {
        // The password can be in the URL, so it is not included in the messages.
        if let Err(error) = settings.url.parse::<AMQPUri>() {
            bail!("the URL of RabbitMQ is not valid: {error}");
        }
        loop {
            let error = match timeout(CONNECT_TIMEOUT, Self::try_connect(settings)).await {
                Ok(Ok(broker)) => {
                    log::info!(
                        "Connected to RabbitMQ (exchange {}).",
                        settings.exchange
                    );
                    return Ok(broker);
                }
                Ok(Err(error)) => error,
                Err(_) => anyhow!("timed out"),
            };
            let rejected = error
                .downcast_ref::<lapin::Error>()
                .is_some_and(lapin::Error::is_amqp_error);
            let error = error.context("failed to connect to RabbitMQ");
            if strict && rejected {
                return Err(error);
            }
            log::error!(
                "{error:#}. Connecting again in {} seconds.",
                RECONNECT_DELAY.as_secs()
            );
            sleep(RECONNECT_DELAY).await;
        }
    }

    async fn try_connect(settings: &Settings) -> anyhow::Result<Self> {
        let connection = Connection::connect(
            &settings.url,
            ConnectionProperties::default().with_connection_name(env!("CARGO_PKG_NAME").into()),
        )
        .await?;
        let channel = connection.create_channel().await?;
        let exchange = short_string(&settings.exchange)?;
        channel
            .exchange_declare(
                exchange.clone(),
                ExchangeKind::Topic,
                ExchangeDeclareOptions {
                    auto_delete: true,
                    ..Default::default()
                },
                FieldTable::default(),
            )
            .await
            .context("failed to declare the exchange")?;

        let mut consumers = Vec::new();
        for actor in &settings.actors {
            consumers.push(consume(&channel, &exchange, actor).await?);
        }
        Ok(Self {
            connection,
            channel,
            exchange,
            consumers: select_all(consumers),
        })
    }

    /// Waits for the next message. It fails if the connection is lost.
    ///
    /// If there are no queues, it never returns.
    pub async fn next(&mut self) -> anyhow::Result<Delivery> {
        if self.consumers.is_empty() {
            return std::future::pending().await;
        }
        match self.consumers.next().await {
            Some(delivery) => Ok(delivery?),
            None => bail!("the queues were deleted"),
        }
    }

    pub async fn publish(&self, message: &Message) -> anyhow::Result<()> {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        let mut properties = BasicProperties::default()
            .with_content_type("text/json".into())
            .with_headers(headers(message))
            .with_timestamp(timestamp);
        if let Some(command_id) = &message.headers.command_id {
            properties = properties.with_correlation_id(short_string(command_id)?);
        }
        // The confirmation is not enabled, so there is nothing to wait for.
        let _confirm = self
            .channel
            .basic_publish(
                self.exchange.clone(),
                short_string(&message.routing_key)?,
                BasicPublishOptions::default(),
                &serde_json::to_vec(&message.body)?,
                properties,
            )
            .await?;
        Ok(())
    }

    /// Closes the connection, after sending the messages already published.
    pub async fn close(self) {
        if let Err(error) = self.connection.close(200, "".into()).await {
            log::warn!("Failed to close the connection to RabbitMQ: {error}.");
        }
    }
}

/// Declares the queue with the commands for an actor and starts receiving them.
///
/// The queue is exclusive and has the same name that the actor itself would use, so it fails
/// if the actor is connected to RabbitMQ.
async fn consume(
    channel: &Channel,
    exchange: &ShortString,
    actor: &str,
) -> anyhow::Result<Consumer> {
    let queue = short_string(&format!("{actor}_commands"))?;
    channel
        .queue_declare(
            queue.clone(),
            QueueDeclareOptions {
                exclusive: true,
                ..Default::default()
            },
            FieldTable::default(),
        )
        .await
        .map_err(|error| {
            let context = if is_locked(&error) {
                format!("{actor} is already connected to RabbitMQ, or another bridge is running")
            } else {
                format!("failed to declare the queue {queue}")
            };
            anyhow::Error::new(error).context(context)
        })?;
    channel
        .queue_bind(
            queue.clone(),
            exchange.clone(),
            short_string(&format!("command.{actor}.#"))?,
            QueueBindOptions::default(),
            FieldTable::default(),
        )
        .await
        .with_context(|| format!("failed to bind the queue {queue}"))?;
    // As in CLU, the commands are not sent again if they are not processed. It is not safe to
    // repeat a command.
    let consumer = channel
        .basic_consume(
            queue.clone(),
            "".into(),
            BasicConsumeOptions {
                no_ack: true,
                ..Default::default()
            },
            FieldTable::default(),
        )
        .await
        .with_context(|| format!("failed to receive from the queue {queue}"))?;
    Ok(consumer)
}

fn is_locked(error: &lapin::Error) -> bool {
    matches!(error.kind(), lapin::ErrorKind::ProtocolError(error)
        if error.get_id() == RESOURCE_LOCKED)
}

/// Converts a string, which must have at most 255 bytes.
fn short_string(text: &str) -> anyhow::Result<ShortString> {
    ShortString::try_new(text).map_err(|_| anyhow!("{text:?} is too long"))
}

fn headers(message: &Message) -> FieldTable {
    let string = |text: &str| AMQPValue::LongString(text.into());
    let optional = |text: &Option<String>| text.as_deref().map_or(AMQPValue::Void, string);

    let source = &message.headers;
    let mut headers = FieldTable::default();
    headers.insert(
        "message_code".into(),
        string(&source.message_code.to_string()),
    );
    headers.insert(
        "commander_id".into(),
        optional(&source.commander_id),
    );
    headers.insert("command_id".into(), optional(&source.command_id));
    headers.insert("sender".into(), string(&source.sender));
    headers.insert(
        "internal".into(),
        AMQPValue::Boolean(source.internal),
    );
    if let Some(tron) = &source.tron {
        headers.insert(
            "tron_commander_id".into(),
            string(&tron.commander_id),
        );
        headers.insert(
            "tron_command_id".into(),
            i64::try_from(tron.command_id).map_or(AMQPValue::Void, AMQPValue::LongLongInt),
        );
        headers.insert(
            "tron_cached".into(),
            AMQPValue::Boolean(tron.cached),
        );
        if tron.raw.len() <= MAX_RAW {
            headers.insert("tron_raw".into(), string(&tron.raw));
        }
    }
    headers
}

/// Reads a command from a message. Returns `None` if the message is not a valid command.
pub fn read_command(delivery: &Delivery) -> Option<Command> {
    #[derive(Deserialize)]
    struct Body {
        command_string: String,
    }

    // The queues only receive messages with the routing key `command.<actor>.#`.
    let actor = delivery.routing_key.as_str().split('.').nth(1)?;
    let body: Body = serde_json::from_slice(&delivery.data).ok()?;

    let headers = delivery.properties.headers().as_ref();
    let header = |name: &str| headers.and_then(|headers| headers.inner().get(name));
    let text = |name: &str| match header(name)? {
        AMQPValue::LongString(text) => Some(String::from_utf8_lossy(text.as_bytes()).into_owned()),
        AMQPValue::ShortString(text) => Some(text.to_string()),
        _ => None,
    };
    let correlation_id = delivery.properties.correlation_id().as_ref();
    Some(Command {
        actor: actor.to_string(),
        command_string: body.command_string,
        command_id: text("command_id").or_else(|| correlation_id.map(ToString::to_string)),
        commander_id: text("commander_id"),
        internal: matches!(header("internal"), Some(AMQPValue::Boolean(true))),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn delivery(body: &str, properties: BasicProperties) -> Delivery {
        Delivery::mock(
            1,
            "sdss_exchange".into(),
            "command.tcc".into(),
            false,
            body.as_bytes().to_vec(),
        )
        .with_test_properties(properties)
    }

    trait WithProperties {
        fn with_test_properties(self, properties: BasicProperties) -> Self;
    }

    impl WithProperties for Delivery {
        fn with_test_properties(mut self, properties: BasicProperties) -> Self {
            self.properties = properties;
            self
        }
    }

    #[test]
    fn reads_commands() {
        let mut headers = FieldTable::default();
        headers.insert(
            "command_id".into(),
            AMQPValue::LongString("uuid".into()),
        );
        headers.insert(
            "commander_id".into(),
            AMQPValue::LongString("boson.tcc".into()),
        );
        headers.insert("internal".into(), AMQPValue::Boolean(true));
        let message = delivery(
            r#"{"command_string": "axis status"}"#,
            BasicProperties::default().with_headers(headers),
        );
        assert_eq!(
            read_command(&message),
            Some(Command {
                actor: "tcc".to_string(),
                command_string: "axis status".to_string(),
                command_id: Some("uuid".to_string()),
                commander_id: Some("boson.tcc".to_string()),
                internal: true,
            })
        );
    }

    #[test]
    fn uses_the_correlation_id_if_there_are_no_headers() {
        let properties = BasicProperties::default().with_correlation_id("uuid".into());
        let command = read_command(&delivery(r#"{"command_string": ""}"#, properties)).unwrap();
        assert_eq!(command.command_id.as_deref(), Some("uuid"));
        assert_eq!(command.commander_id, None);
    }

    #[test]
    fn ignores_messages_that_are_not_commands() {
        // CLU can also send tasks to an actor, which are Python functions.
        for body in [r#"{"task": "x"}"#, "status", ""] {
            assert_eq!(
                read_command(&delivery(body, BasicProperties::default())),
                None
            );
        }
    }
}
