//! Tests with a RabbitMQ server and a fake Tron. They only run if the URL of the server is in
//! `SDSS_TRON_RMQ_BRIDGE_TEST_RABBITMQ_URL`.

use std::time::Duration;

use futures_util::StreamExt;
use lapin::message::Delivery;
use lapin::options::{
    BasicConsumeOptions, BasicPublishOptions, ExchangeDeclareOptions, QueueBindOptions,
    QueueDeclareOptions,
};
use lapin::types::{AMQPValue, FieldTable};
use lapin::{BasicProperties, Channel, Connection, ConnectionProperties, Consumer, ExchangeKind};
use sdss_tron_rmq_bridge::bridge;
use sdss_tron_rmq_bridge::broker::Settings;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::timeout;

const TIMEOUT: Duration = Duration::from_secs(10);

/// Settings with an exchange and an actor that are not used by other tests.
fn settings(test: &str) -> Option<Settings> {
    let Ok(url) = std::env::var("SDSS_TRON_RMQ_BRIDGE_TEST_RABBITMQ_URL") else {
        eprintln!("Skipped: SDSS_TRON_RMQ_BRIDGE_TEST_RABBITMQ_URL is not set.");
        return None;
    };
    let id = std::process::id();
    Some(Settings {
        url,
        exchange: format!("test_{test}_{id}"),
        actors: vec![format!("tcc_{test}_{id}")],
    })
}

struct Bridge {
    stop: oneshot::Sender<()>,
    task: JoinHandle<anyhow::Result<()>>,
}

impl Bridge {
    fn start(port: u16, settings: Settings) -> Self {
        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(bridge::run(
            "127.0.0.1".to_string(),
            port,
            settings,
            async {
                let _ = stopped.await;
            },
        ));
        Self { stop, task }
    }

    async fn stop(self) {
        self.stop.send(()).unwrap();
        timeout(TIMEOUT, self.task).await.unwrap().unwrap().unwrap();
    }
}

/// A client of the exchange that receives all the replies, as those in CLU.
struct Client {
    _connection: Connection,
    channel: Channel,
    replies: Consumer,
    settings: Settings,
}

impl Client {
    async fn connect(settings: &Settings) -> Self {
        let connection = Connection::connect(&settings.url, ConnectionProperties::default())
            .await
            .unwrap();
        let channel = connection.create_channel().await.unwrap();
        let exchange = settings.exchange.as_str();
        channel
            .exchange_declare(
                exchange.into(),
                ExchangeKind::Topic,
                ExchangeDeclareOptions {
                    auto_delete: true,
                    ..Default::default()
                },
                FieldTable::default(),
            )
            .await
            .unwrap();
        let queue = format!("{exchange}_replies");
        channel
            .queue_declare(
                queue.as_str().into(),
                QueueDeclareOptions {
                    exclusive: true,
                    ..Default::default()
                },
                FieldTable::default(),
            )
            .await
            .unwrap();
        channel
            .queue_bind(
                queue.as_str().into(),
                exchange.into(),
                "reply.#".into(),
                QueueBindOptions::default(),
                FieldTable::default(),
            )
            .await
            .unwrap();
        let replies = channel
            .basic_consume(
                queue.as_str().into(),
                "".into(),
                BasicConsumeOptions {
                    no_ack: true,
                    ..Default::default()
                },
                FieldTable::default(),
            )
            .await
            .unwrap();
        Self {
            _connection: connection,
            channel,
            replies,
            settings: settings.clone(),
        }
    }

    async fn command(&self, command_string: &str, command_id: &str) {
        let actor = &self.settings.actors[0];
        let mut headers = FieldTable::default();
        for (name, value) in [
            ("command_id", command_id.to_string()),
            ("commander_id", format!("test-client.{actor}")),
        ] {
            headers.insert(name.into(), AMQPValue::LongString(value.into()));
        }
        let _confirm = self
            .channel
            .basic_publish(
                self.settings.exchange.as_str().into(),
                format!("command.{actor}").into(),
                BasicPublishOptions::default(),
                json!({ "command_string": command_string })
                    .to_string()
                    .as_bytes(),
                BasicProperties::default()
                    .with_headers(headers)
                    .with_correlation_id(command_id.into()),
            )
            .await
            .unwrap();
    }

    async fn reply(&mut self) -> Reply {
        let delivery = timeout(TIMEOUT, self.replies.next())
            .await
            .expect("no reply")
            .unwrap()
            .unwrap();
        Reply(delivery)
    }
}

struct Reply(Delivery);

impl Reply {
    fn header(&self, name: &str) -> Option<String> {
        match self.0.properties.headers().as_ref()?.inner().get(name)? {
            AMQPValue::LongString(value) => Some(value.to_string()),
            _ => None,
        }
    }

    fn body(&self) -> Value {
        serde_json::from_slice(&self.0.data).unwrap()
    }
}

async fn accept(tron: &TcpListener) -> BufReader<TcpStream> {
    let (stream, _) = timeout(TIMEOUT, tron.accept()).await.unwrap().unwrap();
    BufReader::new(stream)
}

async fn read_line(stream: &mut BufReader<TcpStream>) -> String {
    let mut line = String::new();
    timeout(TIMEOUT, stream.read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    line
}

#[tokio::test]
async fn joins_tron_and_the_exchange() {
    let Some(settings) = settings("joins") else {
        return;
    };
    let actor = settings.actors[0].clone();
    let mut client = Client::connect(&settings).await;
    let tron = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bridge = Bridge::start(tron.local_addr().unwrap().port(), settings);
    let mut stream = accept(&tron).await;

    // A reply that is not to a command.
    stream
        .write_all(format!(".{actor} 0 {actor} i TAI=5.5,nan\n").as_bytes())
        .await
        .unwrap();
    let reply = client.reply().await;
    assert_eq!(reply.0.routing_key.as_str(), "reply.broadcast");
    assert_eq!(reply.header("sender").as_ref(), Some(&actor));
    assert_eq!(reply.header("command_id"), None);
    assert_eq!(reply.body(), json!({"TAI": [5.5, null]}));

    // A command that is done.
    client.command("axis status", "uuid-1").await;
    assert_eq!(
        read_line(&mut stream).await,
        format!("RMQ.test_client 1 {actor} axis status\n")
    );
    stream
        .write_all(format!("RMQ.test_client 1 {actor} : a=\"b;c\"\n").as_bytes())
        .await
        .unwrap();
    let reply = client.reply().await;
    assert_eq!(
        reply.0.routing_key.as_str(),
        format!("reply.test-client.{actor}")
    );
    assert_eq!(reply.header("message_code").as_deref(), Some(":"));
    assert_eq!(
        reply.header("command_id").as_deref(),
        Some("uuid-1")
    );
    assert_eq!(
        reply
            .0
            .properties
            .correlation_id()
            .as_ref()
            .unwrap()
            .as_str(),
        "uuid-1"
    );
    assert_eq!(reply.body(), json!({"a": "b;c"}));

    // A command that is running when Tron stops, and another one after that.
    client.command("slew", "uuid-2").await;
    read_line(&mut stream).await;
    drop(stream);
    for (error, id) in [("lost", "uuid-2"), ("not connected", "uuid-3")] {
        if id == "uuid-3" {
            client.command("slew", id).await;
        }
        let reply = client.reply().await;
        assert_eq!(reply.header("message_code").as_deref(), Some("f"));
        assert_eq!(reply.header("command_id").as_deref(), Some(id));
        assert_eq!(reply.header("sender").as_ref(), Some(&actor));
        let body = reply.body();
        assert!(
            body["error"].as_str().unwrap().contains(error),
            "{body}"
        );
    }
    bridge.stop().await;
}

#[tokio::test]
async fn running_commands_fail_when_the_bridge_stops() {
    let Some(settings) = settings("stops") else {
        return;
    };
    let mut client = Client::connect(&settings).await;
    let tron = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bridge = Bridge::start(tron.local_addr().unwrap().port(), settings);
    let mut stream = accept(&tron).await;

    // The connection is reported to the bridge before any reply.
    stream.write_all(b".hub 0 hub i\n").await.unwrap();
    client.reply().await;
    client.command("slew", "uuid").await;
    read_line(&mut stream).await;
    bridge.stop().await;
    let reply = client.reply().await;
    assert_eq!(reply.header("message_code").as_deref(), Some("f"));
    assert_eq!(
        reply.header("command_id").as_deref(),
        Some("uuid")
    );
}

#[tokio::test]
async fn fails_if_the_actor_is_already_in_the_exchange() {
    let Some(settings) = settings("twice") else {
        return;
    };
    let tron = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = tron.local_addr().unwrap().port();
    let bridge = Bridge::start(port, settings.clone());
    accept(&tron).await;

    let other = Bridge::start(port, settings);
    let error = timeout(TIMEOUT, other.task).await.unwrap().unwrap();
    let error = format!("{:#}", error.unwrap_err());
    assert!(
        error.contains("already connected to RabbitMQ"),
        "{error}"
    );
    bridge.stop().await;
}
