//! The bridge between Tron and RabbitMQ.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::future::Future;
use std::pin::{Pin, pin};
use std::time::Duration;

use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use tokio::sync::mpsc;
use tokio::time::{Instant, MissedTickBehavior, interval, sleep_until, timeout};

use crate::actors::{Actors, CommandKey, OutgoingCommand};
use crate::broker::{Broker, Incoming, Settings, read_message};
use crate::client::{self, Event};
use crate::commands::{Command, Commands};
use crate::config::Config;
use crate::message::{self, Message};
use crate::schemas::Schemas;
use crate::server;
use crate::status::{self, Status};

/// Number of events from Tron that can be waiting to be processed.
const MAX_QUEUED_EVENTS: usize = 1024;

/// How often to check if the migrated actors that are running commands are connected.
const CHECK_INTERVAL: Duration = Duration::from_secs(2);

/// Time that Tron has to connect to the migrated actors before asking it to do so. When Tron
/// starts, it connects by itself.
const NUBS_DELAY: Duration = Duration::from_secs(3);

/// Time that Tron has to connect to the migrated actors after asking it.
const NUBS_TIMEOUT: Duration = Duration::from_secs(10);

/// Time to wait after connecting to Tron or RabbitMQ before publishing the values of all the
/// keywords, since the changes while disconnected were lost. The clients also need time to
/// connect again to RabbitMQ.
const REFRESH_DELAY: Duration = Duration::from_secs(10);

/// Time to send the last replies to Tron when the bridge stops.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(1);

/// Time between sending the schema of an actor and requesting the values of its keywords. CLU
/// ignores the ones that it receives before loading the schema.
const VALUES_DELAY: Duration = Duration::from_secs(1);

/// Commander of the commands that the bridge sends to the hub.
const HUB_COMMANDER: &str = "bridge.hub";

/// Commander of the commands that request the values of the keywords.
const VALUES_COMMANDER: &str = "bridge.keys";

/// Options of the bridge.
#[derive(Debug, Clone)]
pub struct Options {
    pub config: Config,
    pub tron_host: String,
    pub tron_port: u16,
    /// Address in which to wait for Tron to connect to the migrated actors.
    pub listen_host: String,
    pub rabbitmq_url: String,
    pub exchange: String,
}

/// What to do about the migrated actors to which Tron has not connected.
enum NubsStep {
    Start,
    Check,
}

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Runs the bridge until `shutdown` completes. It connects again if the connection to Tron or
/// RabbitMQ is lost.
///
/// It fails if RabbitMQ rejects the first connection, a port is in use, or a schema is not
/// valid.
pub async fn run(options: Options, shutdown: impl Future<Output = ()>) -> anyhow::Result<()> {
    let Options {
        config,
        tron_host,
        tron_port,
        listen_host,
        rabbitmq_url,
        exchange,
    } = options;
    let schemas = match &config.schemas {
        Some(directory) => Schemas::read(directory, &config.legacy)?,
        None => Schemas::default(),
    };
    let migrated: Vec<_> = config.migrated.keys().cloned().collect();
    let mut state = State::new(&config.legacy, migrated, schemas);
    let mut actors = config.legacy;
    actors.push(status::ACTOR.to_string());
    let settings = Settings {
        url: rabbitmq_url,
        exchange,
        actors,
        replies: !config.migrated.is_empty(),
    };

    let mut shutdown = pin!(shutdown);
    let broker = tokio::select! {
        result = Broker::connect(&settings, true) => result?,
        () = &mut shutdown => return Ok(()),
    };
    let mut link = Link::new(&settings, broker);

    // Tron can connect to the actors as soon as they are listening.
    let (sender, mut actor_events) = mpsc::channel(MAX_QUEUED_EVENTS);
    let mut tasks = Vec::new();
    for (name, actor) in &config.migrated {
        tasks.push(
            server::listen(
                name.clone(),
                &listen_host,
                actor.port,
                sender.clone(),
            )
            .await?,
        );
    }
    drop(sender);
    let (sender, mut events) = mpsc::channel(MAX_QUEUED_EVENTS);
    tasks.push(tokio::spawn(async move {
        client::run(&tron_host, tron_port, sender).await;
    }));

    let mut checks = interval(CHECK_INTERVAL);
    checks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut nubs = None;
    loop {
        if link.is_connected() {
            let messages = state.status_change();
            link.publish(messages, &mut state.actors).await;
        }
        let values_at = state.next_values();
        let nubs_at = nubs.as_ref().map(|(time, _)| *time);
        tokio::select! {
            () = &mut shutdown => break,
            Some(event) = events.recv() => {
                nubs = match event {
                    Event::Connected(_) => Some((Instant::now() + NUBS_DELAY, NubsStep::Start)),
                    Event::Disconnected => None,
                    Event::Reply(_) => nubs,
                };
                let messages = state.handle_event(event);
                link.publish(messages, &mut state.actors).await;
            }
            Some(event) = actor_events.recv() => {
                if let Some(command) = state.actors.handle_event(event) {
                    link.publish_command(command, &mut state.actors).await;
                }
            }
            message = link.next(&mut state.actors) => match message? {
                LinkEvent::Connected => state.broker_connected(),
                LinkEvent::Received(Incoming::Command(command)) => {
                    let messages = state.handle_command(command);
                    link.publish(messages, &mut state.actors).await;
                }
                LinkEvent::Received(Incoming::Reply(reply)) => state.actors.handle_reply(reply),
            },
            () = sleep_until(nubs_at.unwrap_or_else(Instant::now)), if nubs_at.is_some() => {
                nubs = match nubs {
                    Some((_, NubsStep::Start)) => {
                        let messages = state.start_nubs();
                        link.publish(messages, &mut state.actors).await;
                        Some((Instant::now() + NUBS_TIMEOUT, NubsStep::Check))
                    }
                    _ => {
                        state.check_nubs();
                        None
                    }
                };
            }
            () = sleep_until(values_at.unwrap_or_else(Instant::now)), if values_at.is_some() => {
                let messages = state.request_values(Instant::now());
                link.publish(messages, &mut state.actors).await;
            }
            _ = checks.tick() => link.check(&state.actors),
        }
    }

    for task in tasks {
        task.abort();
    }
    let mut messages = state.disconnected(STOPPED);
    messages.extend(state.status_change());
    link.close(messages).await;
    state.actors.fail_all(&interrupted(STOPPED));
    // Close the connections and wait until the last lines are sent.
    drop(state);
    let closed = async { while actor_events.recv().await.is_some() {} };
    let _ = timeout(CLOSE_TIMEOUT, closed).await;
    Ok(())
}

const STOPPED: &str = "the bridge to Tron was stopped";

/// Error for a command that was sent but whose result will not be known.
fn interrupted(reason: &str) -> String {
    format!("{reason}; the command may still be running")
}

enum LinkEvent {
    /// The connection was established again.
    Connected,
    Received(Incoming),
}

/// The connection to RabbitMQ, which is established again if it is lost.
struct Link<'a> {
    settings: &'a Settings,
    broker: Option<Broker>,
    /// Only used while there is no connection.
    connecting: BoxFuture<'a, anyhow::Result<Broker>>,
    /// Commands published to the migrated actors that RabbitMQ has not confirmed.
    confirms: FuturesUnordered<BoxFuture<'static, (CommandKey, anyhow::Result<bool>)>>,
    /// Actors that are not connected and the last command when the check started.
    check: Option<BoxFuture<'static, (anyhow::Result<HashSet<String>>, u64)>>,
    n_lost: u64,
}

impl<'a> Link<'a> {
    fn new(settings: &'a Settings, broker: Broker) -> Self {
        Self {
            settings,
            broker: Some(broker),
            connecting: Box::pin(std::future::pending()),
            confirms: FuturesUnordered::new(),
            check: None,
            n_lost: 0,
        }
    }

    fn is_connected(&self) -> bool {
        self.broker.is_some()
    }

    fn disconnected(&mut self, error: &anyhow::Error, actors: &mut Actors) {
        log::warn!("The connection to RabbitMQ was lost: {error:#}.");
        self.broker = None;
        self.connecting = Box::pin(Broker::connect(self.settings, false));
        self.confirms.clear();
        self.check = None;
        actors.fail_all(&interrupted(
            "the connection to RabbitMQ was lost",
        ));
    }

    /// Waits for the next message or connection. While waiting it processes everything else related to the
    /// connection. It can be cancelled without losing messages.
    async fn next(&mut self, actors: &mut Actors) -> anyhow::Result<LinkEvent> {
        loop {
            let Some(broker) = &mut self.broker else {
                self.broker = Some(self.connecting.as_mut().await?);
                if self.n_lost > 0 {
                    log::warn!(
                        "{} replies were not published while disconnected.",
                        self.n_lost
                    );
                    self.n_lost = 0;
                }
                return Ok(LinkEvent::Connected);
            };
            let check = async {
                match &mut self.check {
                    Some(check) => check.await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                delivery = broker.next() => match delivery {
                    Ok(delivery) => {
                        if let Some(message) = read_message(&delivery) {
                            return Ok(LinkEvent::Received(message));
                        }
                        log::warn!(
                            "Ignoring a message with the routing key {} that is not valid.",
                            delivery.routing_key
                        );
                    }
                    Err(error) => self.disconnected(&error, actors),
                },
                Some((key, result)) = self.confirms.next() => match result {
                    Ok(true) => {}
                    Ok(false) => actors.fail(&key, "the actor is not connected to RabbitMQ"),
                    Err(error) => self.disconnected(&error, actors),
                },
                (missing, sequence) = check => {
                    self.check = None;
                    match missing {
                        Ok(missing) => actors.fail_missing(&missing, sequence),
                        Err(error) => log::warn!("Failed to check the actors: {error:#}."),
                    }
                }
            }
        }
    }

    async fn publish(&mut self, messages: Vec<Message>, actors: &mut Actors) {
        for message in messages {
            let Some(broker) = &self.broker else {
                self.n_lost += 1;
                continue;
            };
            if let Err(error) = broker.publish(&message).await {
                self.n_lost += 1;
                self.disconnected(&error, actors);
            }
        }
    }

    async fn publish_command(&mut self, command: OutgoingCommand, actors: &mut Actors) {
        log::info!(
            "Command from {}: {} {}",
            command.key.commander_id,
            command.key.actor,
            command.command_string
        );
        let Some(broker) = &self.broker else {
            actors.fail(&command.key, "RabbitMQ is not connected");
            return;
        };
        match broker.publish_command(&command).await {
            Ok(confirm) => self.confirms.push(Box::pin(
                async move { (command.key, confirm.await) },
            )),
            Err(error) => self.disconnected(&error, actors),
        }
    }

    /// Starts checking if the actors that are running commands are connected. RabbitMQ does
    /// not report it when they disconnect.
    fn check(&mut self, actors: &Actors) {
        let (running, sequence) = actors.running();
        if let (Some(broker), None, false) = (&self.broker, &self.check, running.is_empty()) {
            let missing = broker.find_missing(running);
            self.check = Some(Box::pin(async move { (missing.await, sequence) }));
        }
    }

    /// Publishes the last messages and closes the connection.
    async fn close(self, messages: Vec<Message>) {
        let Some(broker) = self.broker else {
            return;
        };
        for message in messages {
            if let Err(error) = broker.publish(&message).await {
                log::warn!("Failed to report a command as failed: {error:#}.");
                return;
            }
        }
        broker.close().await;
    }
}

/// State of the bridge. Its methods return the messages to publish.
#[derive(Default)]
struct State {
    /// Where to put the lines for Tron, if it is connected.
    tron: Option<mpsc::Sender<String>>,
    /// Commands to the legacy actors.
    commands: Commands,
    /// The migrated actors.
    actors: Actors,
    /// The legacy and migrated actors in the configuration file.
    configured: Vec<String>,
    /// The actors connected to Tron, if they are known.
    connected_actors: Option<Vec<String>>,
    /// The last status published since connecting to RabbitMQ.
    published_status: Option<Status>,
    /// Schemas of the legacy actors.
    schemas: Schemas,
    /// Actors for which to publish the values of the keywords, with the delay requested, and
    /// when. It can include the bridge itself.
    values: BTreeMap<(String, Duration), Instant>,
}

impl State {
    fn new(legacy: &[String], migrated: Vec<String>, schemas: Schemas) -> Self {
        Self {
            tron: None,
            configured: legacy.iter().chain(&migrated).cloned().collect(),
            connected_actors: None,
            published_status: None,
            commands: Commands::new(migrated.clone()),
            actors: Actors::new(migrated),
            schemas,
            values: BTreeMap::new(),
        }
    }

    fn handle_event(&mut self, event: Event) -> Vec<Message> {
        match event {
            Event::Connected(tron) => {
                self.tron = Some(tron);
                self.refresh();
                // To know the actors that are connected.
                self.handle_command(hub_command("actors".to_string()))
            }
            Event::Disconnected => self.disconnected("the connection to Tron was lost"),
            // These come from RabbitMQ.
            Event::Reply(reply) if self.actors.contains(&reply.actor) => Vec::new(),
            Event::Reply(reply) => {
                // Tron does not finish the commands of an actor that disconnects.
                let mut disconnected = Vec::new();
                if let Some(actors) = reply.connected_actors() {
                    disconnected = self.commands.remove_disconnected(&actors);
                    self.connected_actors = Some(actors.iter().map(ToString::to_string).collect());
                }
                let command = self.commands.find(&reply);
                let is_values = command.as_ref().is_some_and(|command| {
                    command.commander_id.as_deref() == Some(VALUES_COMMANDER)
                });
                let mut message = Message::new(reply, command);
                if is_values {
                    let actor = &message.headers.sender;
                    self.schemas.retain_state(actor, &mut message.body);
                }
                let mut messages = vec![message];
                messages.extend(fail(
                    disconnected,
                    "the actor was disconnected from Tron",
                ));
                messages
            }
        }
    }

    /// Sends a command to Tron. If it is not possible, the command fails immediately, since
    /// it could be dangerous to run it later.
    fn handle_command(&mut self, command: Command) -> Vec<Message> {
        log::log!(
            if command.internal {
                log::Level::Debug
            } else {
                log::Level::Info
            },
            "Command from {}: {} {}",
            command.commander_id.as_deref().unwrap_or("unknown"),
            command.actor,
            command.command_string
        );

        if command.actor == status::ACTOR {
            return vec![self.handle_own_command(command)];
        }

        let fail = |command, error: &str| {
            log::warn!("Command not sent: {error}.");
            vec![Message::failure(command, error)]
        };
        if command.command_string.contains(['\r', '\n']) {
            return fail(command, "commands cannot have more than one line");
        }
        // Sent by CLU to load the model of an actor. It is not a command of legacy actors.
        if command.command_string.trim() == "get_schema" {
            let Some(schema) = self.schemas.get(&command.actor) else {
                return fail(
                    command,
                    "the schema of the actor is not available",
                );
            };
            let message = Message::schema(command, schema);
            // If another client loads the schema, wait for it too.
            self.publish_values(message.headers.sender.clone(), VALUES_DELAY);
            return vec![message];
        }
        let Some(tron) = &self.tron else {
            return fail(command, "Tron is not connected");
        };
        let Some((number, line)) = self.commands.start(command.clone()) else {
            return fail(command, "there are too many commands running");
        };
        if tron.try_send(line).is_err() {
            self.commands.remove(number);
            return fail(command, "the command could not be sent to Tron");
        }
        Vec::new()
    }

    /// Runs a command to the bridge.
    fn handle_own_command(&mut self, command: Command) -> Message {
        let version = || message::text("version", env!("CARGO_PKG_VERSION"));
        match command.command_string.trim() {
            "ping" => Message::finish(command, ':', message::text("text", "Pong.")),
            "version" => Message::finish(command, ':', version()),
            "status" => Message::finish(command, ':', self.status().keywords()),
            "get_schema" => {
                self.publish_values(status::ACTOR.to_string(), VALUES_DELAY);
                Message::schema(command, &status::schema())
            }
            _ => Message::failure(
                command,
                "unknown command; use ping, version, status or get_schema",
            ),
        }
    }

    fn status(&self) -> Status {
        Status::new(
            self.tron.is_some(),
            self.connected_actors.as_deref(),
            &self.configured,
        )
    }

    fn status_message(&self) -> Message {
        let status = self.status();
        let code = if status.connected { 'i' } else { 'w' };
        Message::broadcast(code, status.keywords())
    }

    /// Returns the message with the status, if it changed.
    fn status_change(&mut self) -> Vec<Message> {
        let status = Some(self.status());
        if self.published_status == status {
            return Vec::new();
        }
        self.published_status = status;
        vec![self.status_message()]
    }

    fn broker_connected(&mut self) {
        self.published_status = None;
        self.refresh();
    }

    /// Publishes later the values of the keywords of all the legacy actors.
    fn refresh(&mut self) {
        let actors: Vec<_> = self.schemas.actors().map(str::to_string).collect();
        for actor in actors {
            self.publish_values(actor, REFRESH_DELAY);
        }
    }

    /// Publishes later the values of the keywords of an actor. If it was already requested with
    /// the same delay, it is done only once, at the latest time.
    fn publish_values(&mut self, actor: String, delay: Duration) {
        self.values.insert((actor, delay), Instant::now() + delay);
    }

    /// Asks Tron to connect to the migrated actors to which it is not connected. Tron does
    /// not try to connect again by itself.
    fn start_nubs(&mut self) -> Vec<Message> {
        let actors = self.actors.without_connections().join(" ");
        if actors.is_empty() {
            return Vec::new();
        }
        log::info!("Asking Tron to connect to {actors}.");
        self.handle_command(hub_command(format!("startNubs {actors}")))
    }

    /// Reports the migrated actors that Tron did not connect to when asked.
    fn check_nubs(&self) {
        let actors = self.actors.without_connections().join(", ");
        if !actors.is_empty() {
            log::warn!(
                "Tron has not connected to {actors}. Check the host and the port of each actor \
                 in the configuration of Tron."
            );
        }
    }

    /// When to request the next values. If Tron is not connected, they are requested later.
    fn next_values(&self) -> Option<Instant> {
        self.values
            .iter()
            .filter(|((actor, _), _)| self.can_publish_values(actor))
            .map(|(_, time)| *time)
            .min()
    }

    /// Whether the values of an actor are available. Those of the bridge always are.
    fn can_publish_values(&self, actor: &str) -> bool {
        self.tron.is_some() || actor == status::ACTOR
    }

    /// Requests the values stored by Tron for the actors whose time has passed. The replies
    /// are published as any other, so that the clients update their models.
    fn request_values(&mut self, now: Instant) -> Vec<Message> {
        let due: Vec<_> = self
            .values
            .iter()
            .filter(|((actor, _), time)| **time <= now && self.can_publish_values(actor))
            .map(|(key, _)| key.clone())
            .collect();
        for key in &due {
            self.values.remove(key);
        }
        let actors: BTreeSet<_> = due.into_iter().map(|(actor, _)| actor).collect();
        actors
            .into_iter()
            .flat_map(|actor| {
                if actor == status::ACTOR {
                    return vec![self.status_message()];
                }
                // Tron does not have the values of the actors that are not connected. They send
                // them when they connect.
                if self.status().unavailable.contains(&actor) {
                    return Vec::new();
                }
                self.handle_command(Command {
                    actor: "keys".to_string(),
                    // Without keywords, Tron returns all of them.
                    command_string: format!("getFor={actor}"),
                    command_id: None,
                    commander_id: Some(VALUES_COMMANDER.to_string()),
                    internal: true,
                })
            })
            .collect()
    }

    /// Fails the commands running in Tron, because it is not connected anymore.
    fn disconnected(&mut self, reason: &str) -> Vec<Message> {
        self.tron = None;
        self.connected_actors = None;
        fail(self.commands.remove_all(), reason)
    }
}

/// Creates the messages for commands that were running in Tron. Nobody is waiting for those
/// sent by the bridge.
fn fail(commands: Vec<Command>, reason: &str) -> Vec<Message> {
    let is_own = |command: &Command| {
        matches!(
            command.commander_id.as_deref(),
            Some(HUB_COMMANDER | VALUES_COMMANDER)
        )
    };
    commands
        .into_iter()
        .filter(|command| !is_own(command))
        .map(|command| Message::failure(command, &interrupted(reason)))
        .collect()
}

/// Creates a command from the bridge to the hub.
fn hub_command(command_string: String) -> Command {
    Command {
        actor: "hub".to_string(),
        command_string,
        command_id: None,
        commander_id: Some(HUB_COMMANDER.to_string()),
        internal: true,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::hub::HubReply;

    fn command(command_string: &str) -> Command {
        Command {
            actor: "tcc".to_string(),
            command_string: command_string.to_string(),
            command_id: Some("uuid".to_string()),
            commander_id: Some("boson.tcc".to_string()),
            internal: false,
        }
    }

    fn connected() -> (State, mpsc::Receiver<String>) {
        let mut schemas = Schemas::default();
        schemas
            .insert(
                "boss",
                r#"{"type": "object", "properties": {"a": {}, "text": {}}}"#,
            )
            .unwrap();
        let mut state = State::new(
            &["tcc".to_string(), "boss".to_string()],
            vec!["cherno".to_string()],
            schemas,
        );
        let (sender, mut lines) = mpsc::channel(1);
        assert!(state.handle_event(Event::Connected(sender)).is_empty());
        assert_eq!(
            lines.try_recv().unwrap(),
            "RMQ.bridge 60000 hub actors"
        );
        let line = r#"RMQ.bridge 60000 hub : Actors="hub","keys","tcc","boss""#;
        assert_eq!(state.handle_event(reply(line)).len(), 1);
        // Without the first publication of all the values.
        assert_eq!(state.values.len(), 1);
        state.values.clear();
        (state, lines)
    }

    fn reply(line: &str) -> Event {
        Event::Reply(HubReply::parse(line).unwrap())
    }

    fn assert_failed(messages: &[Message], error: &str) {
        let [message] = messages else {
            panic!("{messages:?}");
        };
        assert_eq!(message.headers.message_code, 'f');
        assert_eq!(
            message.headers.command_id.as_deref(),
            Some("uuid")
        );
        let text = message.body.get("error").and_then(Value::as_str).unwrap();
        assert!(text.contains(error), "{text}");
    }

    #[test]
    fn replies_are_matched_to_the_commands() {
        let (mut state, mut lines) = connected();
        assert!(state.handle_command(command("axis status")).is_empty());
        assert_eq!(
            lines.try_recv().unwrap(),
            "RMQ.boson 1 tcc axis status"
        );

        let messages = state.handle_event(reply("RMQ.boson 1 tcc : a=1"));
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].routing_key, "reply.boson.tcc");
        assert_eq!(messages[0].body.get("a"), Some(&json!(1)));
        assert!(state.disconnected("").is_empty());
    }

    #[test]
    fn commands_that_cannot_be_sent_fail() {
        let mut state = State::default();
        assert_failed(
            &state.handle_command(command("status")),
            "Tron is not connected",
        );

        let (mut state, mut lines) = connected();
        assert_failed(
            &state.handle_command(command("a\nx.y 1 hub restart!")),
            "more than one line",
        );
        assert_failed(
            &state.handle_command(command("get_schema")),
            "schema",
        );
        assert!(lines.try_recv().is_err());

        // The channel has space for only one line.
        assert!(state.handle_command(command("status")).is_empty());
        assert_failed(
            &state.handle_command(command("status")),
            "could not be sent",
        );
        assert_eq!(state.disconnected("").len(), 1);
    }

    #[test]
    fn running_commands_fail_if_tron_disconnects() {
        let (mut state, _lines) = connected();
        state.handle_command(command("status"));
        assert_failed(
            &state.handle_event(Event::Disconnected),
            "connection to Tron was lost",
        );
        assert_failed(
            &state.handle_command(command("status")),
            "Tron is not connected",
        );
    }

    #[test]
    fn running_commands_fail_if_the_actor_disconnects() {
        let (mut state, _lines) = connected();
        state.handle_command(command("status"));
        let messages = state.handle_event(reply(r#".hub 0 hub i Actors="hub","tcc""#));
        assert_eq!(messages.len(), 1);
        let messages = state.handle_event(reply(r#".hub 0 hub i Actors="hub","keys""#));
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].headers.sender, "hub");
        assert_failed(&messages[1..], "disconnected from Tron");
    }

    #[test]
    fn replies_from_migrated_actors_are_not_published() {
        let (mut state, _lines) = connected();
        for (line, n_messages) in [
            (".cherno 0 cherno i a=1", 0),
            ("APO.jose 3 cherno : a=1", 0),
            // The values stored by Tron were requested by a client.
            ("RMQ.boson 5 keys_cherno i a=1", 1),
            (r#".hub 0 cmds d CmdDone=1,":""#, 1),
        ] {
            assert_eq!(
                state.handle_event(reply(line)).len(),
                n_messages,
                "{line}"
            );
        }
    }

    #[test]
    fn sends_the_schema_and_later_the_values() {
        let (mut state, mut lines) = connected();
        assert_eq!(state.next_values(), None);
        let messages = state.handle_command(Command {
            actor: "boss".to_string(),
            ..command("get_schema")
        });
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].headers.message_code, ':');
        assert_eq!(messages[0].headers.sender, "boss");
        assert_eq!(
            messages[0].headers.command_id.as_deref(),
            Some("uuid")
        );
        let schema = messages[0].body.get("schema").unwrap();
        assert!(schema.as_str().unwrap().contains("properties"));

        let time = state.next_values().unwrap();
        assert!(state.request_values(Instant::now()).is_empty());
        assert!(lines.try_recv().is_err());
        assert!(state.request_values(time).is_empty());
        assert_eq!(state.next_values(), None);
        assert_eq!(
            lines.try_recv().unwrap(),
            "RMQ.bridge 60001 keys getFor=boss"
        );

        let line = r#"RMQ.bridge 60001 keys_boss i A=1; text="old"; b=2"#;
        let messages = state.handle_event(reply(line));
        assert_eq!(messages[0].headers.sender, "boss");
        assert!(messages[0].headers.internal);
        assert_eq!(json!(messages[0].body), json!({"A": 1}));
    }

    #[test]
    fn publishes_the_status_when_it_changes() {
        let (mut state, mut lines) = connected();
        let status = |state: &mut State| {
            let messages = state.status_change();
            assert!(state.status_change().is_empty());
            assert_eq!(messages.len(), 1);
            assert_eq!(messages[0].routing_key, "reply.broadcast");
            assert_eq!(messages[0].headers.sender, "tron");
            json!(messages[0].body)
        };
        assert_eq!(
            status(&mut state),
            json!({
                "connected": true,
                "actors": ["hub", "keys", "tcc", "boss"],
                "unavailable": ["cherno"],
            })
        );
        state.handle_event(reply(
            r#".hub 0 hub i Actors="hub","cherno","tcc""#,
        ));
        assert_eq!(status(&mut state)["unavailable"], json!(["boss"]));

        // There are no values for the actors that are not connected.
        state.refresh();
        let time = state.next_values().unwrap();
        assert!(state.request_values(time).is_empty());
        assert!(lines.try_recv().is_err());

        state.handle_event(Event::Disconnected);
        assert_eq!(
            status(&mut state),
            json!({"connected": false, "unavailable": ["tcc", "boss", "cherno"]})
        );
        state.broker_connected();
        status(&mut state);
    }

    #[test]
    fn runs_the_commands_to_the_bridge() {
        let mut state = State::default();
        let mut run = |command_string| {
            let messages = state.handle_command(Command {
                actor: "tron".to_string(),
                ..command(command_string)
            });
            assert_eq!(messages.len(), 1);
            assert_eq!(
                messages[0].headers.command_id.as_deref(),
                Some("uuid")
            );
            (
                messages[0].headers.message_code,
                json!(messages[0].body),
            )
        };
        assert_eq!(
            run("status"),
            (
                ':',
                json!({"connected": false, "unavailable": []})
            )
        );
        assert_eq!(run("ping"), (':', json!({"text": "Pong."})));
        assert_eq!(run("version").0, ':');
        assert_eq!(run("restart").0, 'f');
        assert_eq!(run("get_schema").0, ':');
        // The values are sent although Tron is not connected.
        let time = state.next_values().unwrap();
        assert_eq!(
            state.request_values(time)[0].headers.sender,
            "tron"
        );
    }

    #[test]
    fn schemas_do_not_wait_for_the_values_of_all_the_actors() {
        let (mut state, mut lines) = connected();
        state.refresh();
        state.handle_command(Command {
            actor: "boss".to_string(),
            ..command("get_schema")
        });
        for number in [60001, 60002] {
            let time = state.next_values().unwrap();
            assert!(state.request_values(time).is_empty());
            assert_eq!(
                lines.try_recv().unwrap(),
                format!("RMQ.bridge {number} keys getFor=boss")
            );
        }
        assert_eq!(state.next_values(), None);
    }

    #[test]
    fn values_wait_until_tron_is_connected() {
        let (mut state, _lines) = connected();
        state.handle_event(Event::Disconnected);
        let messages = state.handle_command(Command {
            actor: "boss".to_string(),
            ..command("get_schema")
        });
        assert_eq!(messages[0].headers.message_code, ':');
        assert_eq!(state.next_values(), None);
        let (sender, _lines) = mpsc::channel(1);
        state.handle_event(Event::Connected(sender));
        assert!(state.next_values().is_some());
    }

    #[test]
    fn asks_tron_to_connect_to_the_migrated_actors() {
        let (mut state, mut lines) = connected();
        assert!(state.start_nubs().is_empty());
        assert_eq!(
            lines.try_recv().unwrap(),
            "RMQ.bridge 60001 hub startNubs cherno"
        );
        assert!(State::default().start_nubs().is_empty());
    }
}
