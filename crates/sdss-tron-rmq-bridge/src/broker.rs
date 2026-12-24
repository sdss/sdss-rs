//! Connection to RabbitMQ.
//!
//! The exchange and the queues are declared with the same options as in CLU, which is
//! required to share them.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, anyhow, bail};
use futures_util::StreamExt;
use futures_util::stream::{SelectAll, select_all};
use lapin::message::Delivery;
use lapin::options::{
    BasicConsumeOptions, BasicPublishOptions, ConfirmSelectOptions, ExchangeDeclareOptions,
    QueueBindOptions, QueueDeclareOptions,
};
use lapin::types::{AMQPValue, FieldTable, ShortString};
use lapin::uri::AMQPUri;
use lapin::{BasicProperties, Channel, Connection, ConnectionProperties, Consumer, ExchangeKind};
use serde::Deserialize;
use serde_json::json;
use tokio::time::{sleep, timeout};

use crate::actors::{ActorReply, OutgoingCommand};
use crate::commands::Command;
use crate::message::Message;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const RECONNECT_DELAY: Duration = Duration::from_secs(5);

/// Longest line from Tron included in the headers, which are limited by the size of the
/// frames (128 KiB by default).
const MAX_RAW: usize = 32 * 1024;

/// AMQP code of the error returned if an exclusive queue is in use by another connection.
const RESOURCE_LOCKED: u16 = 405;

/// Time in seconds between the messages that check the connection, if it is not in the URL. The
/// connection is closed after two without a response. The default of RabbitMQ is 60.
const HEARTBEAT: u16 = 10;

/// AMQP code of the error returned if a queue does not exist.
const NOT_FOUND: u16 = 404;

/// How to connect to RabbitMQ.
#[derive(Debug, Clone)]
pub struct Settings {
    pub url: String,
    pub exchange: String,
    /// Actors whose commands are received.
    pub actors: Vec<String>,
    /// Whether to receive the replies of the actors in RabbitMQ.
    pub replies: bool,
}

/// A message received from the exchange.
#[derive(Debug, PartialEq)]
pub enum Incoming {
    Command(Command),
    Reply(ActorReply),
}

/// A connection to RabbitMQ.
pub struct Broker {
    connection: Arc<Connection>,
    channel: Channel,
    /// Channel in which RabbitMQ confirms the messages, used for the commands.
    commands_channel: Channel,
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
        let mut uri = match settings.url.parse::<AMQPUri>() {
            Ok(uri) => uri,
            Err(error) => bail!("the URL of RabbitMQ is not valid: {error}"),
        };
        uri.query.heartbeat.get_or_insert(HEARTBEAT);
        loop {
            let error = match timeout(CONNECT_TIMEOUT, Self::try_connect(settings, &uri)).await {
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

    async fn try_connect(settings: &Settings, uri: &AMQPUri) -> anyhow::Result<Self> {
        let connection = Connection::connect_uri(
            uri.clone(),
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
            consumers.push(consume_commands(&channel, &exchange, actor).await?);
        }
        if settings.replies {
            // RabbitMQ chooses the name of the queue.
            let queue = declare_queue(&channel, "".into())
                .await
                .context("failed to declare the queue for the replies")?;
            consumers.push(consume(&channel, &exchange, queue, "reply.#").await?);
        }
        let commands_channel = connection.create_channel().await?;
        commands_channel
            .confirm_select(ConfirmSelectOptions::default())
            .await?;
        Ok(Self {
            connection: Arc::new(connection),
            channel,
            commands_channel,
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
        let mut properties = BasicProperties::default()
            .with_content_type("text/json".into())
            .with_headers(headers(message))
            .with_timestamp(timestamp());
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

    /// Publishes a command to an actor. Returns a future that waits until RabbitMQ receives
    /// it, whose result is whether there is an actor to run it.
    pub async fn publish_command(
        &self,
        command: &OutgoingCommand,
    ) -> anyhow::Result<impl Future<Output = anyhow::Result<bool>> + Send + 'static> {
        let string = |text: &str| AMQPValue::LongString(text.into());
        let mut headers = FieldTable::default();
        headers.insert(
            "command_id".into(),
            string(&command.key.command_id),
        );
        headers.insert(
            "commander_id".into(),
            string(&command.key.commander_id),
        );
        headers.insert("internal".into(), AMQPValue::Boolean(false));
        headers.insert("write_to_log".into(), AMQPValue::Boolean(true));
        let body = json!({ "command_string": command.command_string });
        let confirm = self
            .commands_channel
            .basic_publish(
                self.exchange.clone(),
                short_string(&command.routing_key())?,
                BasicPublishOptions {
                    mandatory: true,
                    ..Default::default()
                },
                body.to_string().as_bytes(),
                BasicProperties::default()
                    .with_content_type("text/json".into())
                    .with_headers(headers)
                    .with_correlation_id(short_string(&command.key.command_id)?)
                    .with_timestamp(timestamp()),
            )
            .await?;
        Ok(async move {
            let confirmation = confirm.await?;
            // If there are no queues for the message, it is returned.
            Ok(confirmation.is_ack() && confirmation.take_message().is_none())
        })
    }

    /// Returns a future whose result are the actors in the list that are not connected to
    /// RabbitMQ.
    pub fn find_missing(
        &self,
        actors: HashSet<String>,
    ) -> impl Future<Output = anyhow::Result<HashSet<String>>> + Send + 'static {
        let connection = Arc::clone(&self.connection);
        async move {
            let mut missing = HashSet::new();
            for actor in actors {
                // RabbitMQ closes the channel because the queue is exclusive to the actor. The
                // error is different if the queue does not exist.
                let channel = connection.create_channel().await?;
                let result = channel
                    .queue_declare(
                        commands_queue(&actor)?,
                        QueueDeclareOptions {
                            passive: true,
                            ..Default::default()
                        },
                        FieldTable::default(),
                    )
                    .await;
                match result {
                    Err(error) if has_code(&error, NOT_FOUND) => {
                        missing.insert(actor);
                    }
                    Err(error) if has_code(&error, RESOURCE_LOCKED) => {}
                    Err(error) => return Err(error.into()),
                    Ok(_) => channel.close(200, "".into()).await?,
                }
            }
            Ok(missing)
        }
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
async fn consume_commands(
    channel: &Channel,
    exchange: &ShortString,
    actor: &str,
) -> anyhow::Result<Consumer> {
    let queue = commands_queue(actor)?;
    let queue = declare_queue(channel, queue).await.map_err(|error| {
        let context = if has_code(&error, RESOURCE_LOCKED) {
            format!("{actor} is already connected to RabbitMQ, or another bridge is running")
        } else {
            format!("failed to declare the queue for the commands to {actor}")
        };
        anyhow::Error::new(error).context(context)
    })?;
    consume(
        channel,
        exchange,
        queue,
        &format!("command.{actor}.#"),
    )
    .await
}

/// Name of the queue with the commands for an actor.
fn commands_queue(actor: &str) -> anyhow::Result<ShortString> {
    short_string(&format!("{actor}_commands"))
}

/// Declares an exclusive queue and returns its name.
async fn declare_queue(channel: &Channel, name: ShortString) -> lapin::Result<ShortString> {
    let queue = channel
        .queue_declare(
            name,
            QueueDeclareOptions {
                exclusive: true,
                ..Default::default()
            },
            FieldTable::default(),
        )
        .await?;
    Ok(queue.name().clone())
}

/// Starts receiving the messages with a routing key.
async fn consume(
    channel: &Channel,
    exchange: &ShortString,
    queue: ShortString,
    routing_key: &str,
) -> anyhow::Result<Consumer> {
    channel
        .queue_bind(
            queue.clone(),
            exchange.clone(),
            short_string(routing_key)?,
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

fn has_code(error: &lapin::Error, code: u16) -> bool {
    matches!(error.kind(), lapin::ErrorKind::ProtocolError(error) if error.get_id() == code)
}

/// Seconds since 1970.
fn timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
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

/// Reads a message. Returns `None` if it is not a valid command or reply.
pub fn read_message(delivery: &Delivery) -> Option<Incoming> {
    if delivery.routing_key.as_str().starts_with("reply.") {
        read_reply(delivery).map(Incoming::Reply)
    } else {
        read_command(delivery).map(Incoming::Command)
    }
}

fn header<'a>(delivery: &'a Delivery, name: &str) -> Option<&'a AMQPValue> {
    delivery.properties.headers().as_ref()?.inner().get(name)
}

fn text_header(delivery: &Delivery, name: &str) -> Option<String> {
    match header(delivery, name)? {
        AMQPValue::LongString(text) => Some(String::from_utf8_lossy(text.as_bytes()).into_owned()),
        AMQPValue::ShortString(text) => Some(text.to_string()),
        _ => None,
    }
}

fn is_internal(delivery: &Delivery) -> bool {
    matches!(
        header(delivery, "internal"),
        Some(AMQPValue::Boolean(true))
    )
}

/// Reads the ID of the command to which the message belongs.
fn command_id(delivery: &Delivery) -> Option<String> {
    let correlation_id = delivery.properties.correlation_id().as_ref();
    text_header(delivery, "command_id").or_else(|| correlation_id.map(ToString::to_string))
}

fn read_reply(delivery: &Delivery) -> Option<ActorReply> {
    Some(ActorReply {
        sender: text_header(delivery, "sender")?,
        code: text_header(delivery, "message_code")?.chars().next()?,
        command_id: command_id(delivery),
        commander_id: text_header(delivery, "commander_id"),
        internal: is_internal(delivery),
        from_tron: header(delivery, "tron_commander_id").is_some(),
        body: String::from_utf8_lossy(&delivery.data).into_owned(),
    })
}

fn read_command(delivery: &Delivery) -> Option<Command> {
    #[derive(Deserialize)]
    struct Body {
        command_string: String,
    }

    // The queues only receive messages with the routing key `command.<actor>.#`.
    let actor = delivery.routing_key.as_str().split('.').nth(1)?;
    let body: Body = serde_json::from_slice(&delivery.data).ok()?;

    Some(Command {
        actor: actor.to_string(),
        command_string: body.command_string,
        command_id: command_id(delivery),
        commander_id: text_header(delivery, "commander_id"),
        internal: is_internal(delivery),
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
    #[test]
    fn reads_replies() {
        let mut headers = FieldTable::default();
        for (name, value) in [("sender", "cherno"), ("message_code", ":")] {
            headers.insert(name.into(), AMQPValue::LongString(value.into()));
        }
        let properties = BasicProperties::default().with_headers(headers.clone());
        let mut message = delivery("{}", properties);
        message.routing_key = "reply.broadcast".into();
        let expected = ActorReply {
            sender: "cherno".to_string(),
            code: ':',
            body: "{}".to_string(),
            ..Default::default()
        };
        assert_eq!(
            read_message(&message),
            Some(Incoming::Reply(expected.clone()))
        );

        headers.insert(
            "tron_commander_id".into(),
            AMQPValue::LongString(".cherno".into()),
        );
        message.properties = BasicProperties::default().with_headers(headers);
        assert_eq!(
            read_message(&message),
            Some(Incoming::Reply(ActorReply {
                from_tron: true,
                ..expected
            }))
        );

        message.properties = BasicProperties::default();
        assert_eq!(read_message(&message), None);
    }
}
