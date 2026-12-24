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
use sdss_tron_rmq_bridge::bridge::{self, Options};
use sdss_tron_rmq_bridge::config::{Config, MigratedActor};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, oneshot};
use tokio::task::JoinHandle;
use tokio::time::timeout;

const TIMEOUT: Duration = Duration::from_secs(10);

/// Only one bridge can use a RabbitMQ server, so the tests run one after the other.
static LOCK: Mutex<()> = Mutex::const_new(());

/// Options with an exchange and a legacy actor that are not used by other tests.
fn options(test: &str) -> Option<Options> {
    let Ok(url) = std::env::var("SDSS_TRON_RMQ_BRIDGE_TEST_RABBITMQ_URL") else {
        eprintln!("Skipped: SDSS_TRON_RMQ_BRIDGE_TEST_RABBITMQ_URL is not set.");
        return None;
    };
    let id = std::process::id();
    Some(Options {
        config: Config {
            legacy: vec![format!("tcc_{test}_{id}")],
            ..Default::default()
        },
        tron_host: "127.0.0.1".to_string(),
        tron_port: 0,
        listen_host: "127.0.0.1".to_string(),
        rabbitmq_url: url,
        exchange: format!("test_{test}_{id}"),
    })
}

struct Bridge {
    stop: oneshot::Sender<()>,
    task: JoinHandle<anyhow::Result<()>>,
}

impl Bridge {
    fn start(tron_port: u16, options: Options) -> Self {
        let (stop, stopped) = oneshot::channel();
        let options = Options {
            tron_port,
            ..options
        };
        let task = tokio::spawn(bridge::run(options, async {
            let _ = stopped.await;
        }));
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
    options: Options,
}

impl Client {
    async fn connect(options: &Options) -> Self {
        Self::connect_as(options, "client").await
    }

    async fn connect_as(options: &Options, name: &str) -> Self {
        let connection = Connection::connect(
            &options.rabbitmq_url,
            ConnectionProperties::default(),
        )
        .await
        .unwrap();
        let channel = connection.create_channel().await.unwrap();
        let exchange = options.exchange.as_str();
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
        let queue = format!("{exchange}_{name}_replies");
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
            options: options.clone(),
        }
    }

    async fn command(&self, command_string: &str, command_id: &str) {
        let actor = &self.options.config.legacy[0];
        self.command_as(
            &format!("test-client.{actor}"),
            command_string,
            command_id,
        )
        .await;
    }

    async fn command_as(&self, commander_id: &str, command_string: &str, command_id: &str) {
        let actor = &self.options.config.legacy[0];
        let mut headers = FieldTable::default();
        for (name, value) in [
            ("command_id", command_id.to_string()),
            ("commander_id", commander_id.to_string()),
        ] {
            headers.insert(name.into(), AMQPValue::LongString(value.into()));
        }
        let _confirm = self
            .channel
            .basic_publish(
                self.options.exchange.as_str().into(),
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

    /// Waits for a reply that is not the status of the bridge.
    async fn reply(&mut self) -> Reply {
        loop {
            let reply = self.any_reply().await;
            if reply.header("sender").as_deref() != Some("tron") {
                return reply;
            }
        }
    }

    /// Waits for the status of the bridge.
    async fn status(&mut self) -> Value {
        loop {
            let reply = self.any_reply().await;
            if reply.header("sender").as_deref() == Some("tron") {
                return reply.body();
            }
        }
    }

    async fn any_reply(&mut self) -> Reply {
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

/// Waits for the connection of the bridge, which asks for the actors.
async fn accept(tron: &TcpListener) -> BufReader<TcpStream> {
    let (stream, _) = timeout(TIMEOUT, tron.accept()).await.unwrap().unwrap();
    let mut stream = BufReader::new(stream);
    let line = read_line(&mut stream).await;
    assert!(line.starts_with("RMQ.bridge 6000"), "{line}");
    assert!(
        line.ends_with(
            " hub actors
"
        ),
        "{line}"
    );
    stream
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
    let _lock = LOCK.lock().await;
    let Some(options) = options("joins") else {
        return;
    };
    let actor = options.config.legacy[0].clone();
    let mut client = Client::connect(&options).await;
    let tron = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bridge = Bridge::start(tron.local_addr().unwrap().port(), options);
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
    let _lock = LOCK.lock().await;
    let Some(options) = options("stops") else {
        return;
    };
    let mut client = Client::connect(&options).await;
    let tron = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bridge = Bridge::start(tron.local_addr().unwrap().port(), options);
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
    let _lock = LOCK.lock().await;
    let Some(options) = options("twice") else {
        return;
    };
    let tron = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = tron.local_addr().unwrap().port();
    let bridge = Bridge::start(port, options.clone());
    accept(&tron).await;

    let other = Bridge::start(port, options);
    let error = timeout(TIMEOUT, other.task).await.unwrap().unwrap();
    let error = format!("{:#}", error.unwrap_err());
    assert!(
        error.contains("already connected to RabbitMQ"),
        "{error}"
    );
    bridge.stop().await;
}

/// A migrated actor in the exchange, as those in CLU.
struct Actor {
    name: String,
    client: Client,
    commands: Consumer,
}

impl Actor {
    async fn connect(client: Client, name: &str) -> Self {
        let queue = format!("{name}_commands");
        let channel = &client.channel;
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
                client.options.exchange.as_str().into(),
                format!("command.{name}.#").into(),
                QueueBindOptions::default(),
                FieldTable::default(),
            )
            .await
            .unwrap();
        let commands = channel
            .basic_consume(
                queue.as_str().into(),
                "commands".into(),
                BasicConsumeOptions {
                    no_ack: true,
                    ..Default::default()
                },
                FieldTable::default(),
            )
            .await
            .unwrap();
        Self {
            name: name.to_string(),
            client,
            commands,
        }
    }

    async fn command(&mut self) -> Reply {
        let delivery = timeout(TIMEOUT, self.commands.next()).await.unwrap();
        Reply(delivery.unwrap().unwrap())
    }

    /// Replies to a command, or to all.
    async fn reply(&self, command: Option<&Reply>, code: &str, body: Value) {
        let mut headers = FieldTable::default();
        let mut add = |name: &str, value: &str| {
            headers.insert(name.into(), AMQPValue::LongString(value.into()));
        };
        add("sender", &self.name);
        add("message_code", code);
        let mut routing_key = "reply.broadcast".to_string();
        if let Some(command) = command {
            let commander = command.header("commander_id").unwrap();
            add("commander_id", &commander);
            add(
                "command_id",
                &command.header("command_id").unwrap(),
            );
            routing_key = format!("reply.{commander}");
        }
        let _confirm = self
            .client
            .channel
            .basic_publish(
                self.client.options.exchange.as_str().into(),
                routing_key.into(),
                BasicPublishOptions::default(),
                body.to_string().as_bytes(),
                BasicProperties::default().with_headers(headers),
            )
            .await
            .unwrap();
    }
}

/// Connects to an actor as Tron, waiting until the bridge is listening.
async fn connect_to_actor(port: u16) -> BufReader<TcpStream> {
    for _ in 0..100 {
        if let Ok(stream) = TcpStream::connect(("127.0.0.1", port)).await {
            return BufReader::new(stream);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the bridge is not listening");
}

/// Adds a migrated actor and returns its name and port.
async fn migrate(options: &mut Options) -> (String, u16) {
    let name = options.config.legacy[0].replace("tcc", "cherno");
    let port = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    options
        .config
        .migrated
        .insert(name.clone(), MigratedActor { port });
    (name, port)
}

#[tokio::test]
async fn tron_can_use_a_migrated_actor() {
    let _lock = LOCK.lock().await;
    let Some(mut options) = options("migrated") else {
        return;
    };
    let (name, port) = migrate(&mut options).await;
    let mut client = Client::connect(&options).await;
    let tron = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bridge = Bridge::start(tron.local_addr().unwrap().port(), options);
    let mut hub = accept(&tron).await;

    // Tron did not connect to the actor, so it is asked to do it.
    assert_eq!(
        read_line(&mut hub).await,
        format!("RMQ.bridge 60001 hub startNubs {name}\n")
    );
    let mut stream = connect_to_actor(port).await;
    assert_eq!(
        read_line(&mut stream).await,
        "1 0 i yourUserID=1\n"
    );

    // The actor is not running.
    stream.write_all(b".hub 1 ping\n").await.unwrap();
    let line = read_line(&mut stream).await;
    assert!(line.starts_with("1 1 f error="), "{line}");
    assert!(
        line.contains("not connected to RabbitMQ"),
        "{line}"
    );

    // A command that runs another one in a legacy actor.
    let legacy = client.options.config.legacy[0].clone();
    let mut actor = Actor::connect(
        Client::connect_as(&client.options, "actor").await,
        &name,
    )
    .await;
    stream.write_all(b"APO.jose 2 expose 1\n").await.unwrap();
    let command = actor.command().await;
    assert_eq!(
        command.body(),
        json!({"command_string": "expose 1"})
    );
    let commander = command.header("commander_id").unwrap();
    assert_eq!(commander, format!("tron.APO.jose.{name}"));
    let id = command.header("command_id").unwrap();
    client
        .command_as(&format!("{commander}.{legacy}"), "status", &id)
        .await;
    let line = read_line(&mut hub).await;
    assert_eq!(
        line,
        format!("APO.jose.{name} 1 {legacy} status\n")
    );
    hub.write_all(format!("APO.jose.{name} 1 {legacy} : a=1\n").as_bytes())
        .await
        .unwrap();
    let reply = client.reply().await;
    assert_eq!(reply.header("sender").as_ref(), Some(&legacy));
    assert_eq!(reply.header("command_id").as_ref(), Some(&id));

    // Its replies are sent to Tron, and are not published again when Tron repeats them.
    actor
        .reply(None, "i", json!({"temperature": [1.5, null]}))
        .await;
    actor
        .reply(Some(&command), ":", json!({"text": "a;b"}))
        .await;
    for (line, commander) in [
        (
            "0 0 i temperature=1.5,None\n",
            format!(".{name} 0"),
        ),
        ("1 2 : text=\"a;b\"\n", "APO.jose 2".to_string()),
    ] {
        let received = read_line(&mut stream).await;
        assert_eq!(received, line);
        let (_, keywords) = received.split_at(4);
        hub.write_all(format!("{commander} {name} {keywords}").as_bytes())
            .await
            .unwrap();
        assert_eq!(
            client.reply().await.header("sender"),
            Some(name.clone())
        );
    }
    hub.write_all(b".hub 0 hub i last\n").await.unwrap();
    assert_eq!(
        client.reply().await.header("sender").as_deref(),
        Some("hub")
    );

    // The actor stops, and later the bridge.
    stream.write_all(b"APO.jose 3 expose 2\n").await.unwrap();
    actor.command().await;
    drop(actor);
    let line = read_line(&mut stream).await;
    assert!(line.starts_with("1 3 f error="), "{line}");

    let mut actor = Actor::connect(
        Client::connect_as(&client.options, "actor").await,
        &name,
    )
    .await;
    stream.write_all(b"APO.jose 4 expose 3\n").await.unwrap();
    actor.command().await;
    // The checks do not affect the commands of an actor that is connected.
    tokio::time::sleep(Duration::from_secs(3)).await;
    bridge.stop().await;
    let line = read_line(&mut stream).await;
    assert!(line.starts_with("1 4 f error="), "{line}");
    assert!(
        line.contains("bridge to Tron was stopped"),
        "{line}"
    );
    assert_eq!(read_line(&mut stream).await, "");
}

#[tokio::test]
async fn sends_the_schema_and_the_values_of_an_actor() {
    let _lock = LOCK.lock().await;
    let Some(mut options) = options("schemas") else {
        return;
    };
    let actor = options.config.legacy[0].clone();
    let directory = std::env::temp_dir().join(&options.exchange);
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join(format!("{actor}.json")),
        r#"{"type": "object", "properties": {"axePos": {}}}"#,
    )
    .unwrap();
    options.config.schemas = Some(directory.clone());

    let mut client = Client::connect(&options).await;
    let tron = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bridge = Bridge::start(tron.local_addr().unwrap().port(), options);
    let mut stream = accept(&tron).await;
    std::fs::remove_dir_all(&directory).unwrap();

    client.command("get_schema", "uuid").await;
    let reply = client.reply().await;
    assert_eq!(reply.header("message_code").as_deref(), Some(":"));
    let schema = reply.body()["schema"].as_str().unwrap().to_string();
    let schema: Value = serde_json::from_str(&schema).unwrap();
    assert_eq!(schema["properties"], json!({"axePos": {}}));

    assert_eq!(
        read_line(&mut stream).await,
        format!("RMQ.bridge 60001 keys getFor={actor}\n")
    );
    stream
        .write_all(format!("RMQ.bridge 60001 keys_{actor} i AxePos=1,2; text=a\n").as_bytes())
        .await
        .unwrap();
    let reply = client.reply().await;
    assert_eq!(reply.header("sender"), Some(actor));
    assert_eq!(reply.body(), json!({"AxePos": [1, 2]}));
    bridge.stop().await;
}

#[tokio::test]
async fn publishes_its_status() {
    let _lock = LOCK.lock().await;
    let Some(options) = options("status") else {
        return;
    };
    let actor = options.config.legacy[0].clone();
    let mut client = Client::connect(&options).await;
    let tron = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bridge = Bridge::start(tron.local_addr().unwrap().port(), options);
    let disconnected = json!({"connected": false, "unavailable": [actor]});
    assert_eq!(client.status().await, disconnected);

    let mut stream = accept(&tron).await;
    assert_eq!(
        client.status().await,
        json!({"connected": true, "unavailable": []})
    );
    for (actors, unavailable) in [
        (json!(["hub"]), json!([actor])),
        (json!(["hub", actor]), json!([])),
    ] {
        let names: Vec<_> = actors
            .as_array()
            .unwrap()
            .iter()
            .map(Value::to_string)
            .collect();
        stream
            .write_all(format!(".hub 0 hub i Actors={}\n", names.join(",")).as_bytes())
            .await
            .unwrap();
        assert_eq!(
            client.status().await,
            json!({"connected": true, "actors": actors, "unavailable": unavailable})
        );
    }

    drop(stream);
    assert_eq!(client.status().await, disconnected);
    // It connects again.
    let _stream = accept(&tron).await;
    assert_eq!(client.status().await["connected"], json!(true));
    bridge.stop().await;
    assert_eq!(client.status().await, disconnected);
}
