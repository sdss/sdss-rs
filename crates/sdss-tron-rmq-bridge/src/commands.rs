//! Commands sent from the exchange to Tron.
//!
//! CLU identifies the commands with a UUID, and Tron with the name of the commander and a
//! number. The UUID is not enough to identify a command, because an actor can use the UUID
//! of a command for the commands that it sends to other actors while running it.

use std::collections::{HashMap, HashSet};
use std::ops::RangeInclusive;

use crate::hub::HubReply;

/// Program to which the commands sent from the exchange belong in Tron.
const PROGRAM: &str = "RMQ";

/// Added to the name of the commander of the commands that come from Tron.
pub const TRON_PREFIX: &str = "tron.";

/// Numbers assigned to the commands. As in `boson`, the internal commands have their own
/// range, so that clients of Tron can hide them.
const NUMBERS: RangeInclusive<u64> = 1..=59_999;
const INTERNAL_NUMBERS: RangeInclusive<u64> = 60_000..=65_534;

/// A command received from the exchange.
#[derive(Debug, Clone, PartialEq)]
pub struct Command {
    /// The actor to command.
    pub actor: String,
    pub command_string: String,
    pub command_id: Option<String>,
    /// Usually `<client>.<actor>`.
    pub commander_id: Option<String>,
    pub internal: bool,
}

impl Command {
    /// The name of the commander for Tron, which must have only letters, numbers and
    /// underscores, and at least a program and a user, separated by periods.
    ///
    /// The name of the actor, that CLU adds to the end, is removed because in Tron the last
    /// name is the one of who sends the command.
    ///
    /// There are two cases in which the program is not added, so that the names do not change
    /// when an actor is migrated: `<actor>.<actor>` for a command sent by a migrated actor,
    /// and the original name if the actor sends it as part of a command from Tron.
    fn tron_commander(&self, migrated: &HashSet<String>) -> String {
        let commander = self.commander_id.as_deref().unwrap_or_default();
        let commander = commander
            .strip_suffix(&self.actor)
            .and_then(|commander| commander.strip_suffix('.'))
            .unwrap_or(commander);

        if migrated.contains(commander) {
            return format!("{commander}.{commander}");
        }
        let (program, commander) = match commander.strip_prefix(TRON_PREFIX) {
            Some(commander) if commander.contains('.') => ("", commander),
            _ => (PROGRAM, commander),
        };

        let mut name = program.to_string();
        for part in commander.split('.').filter(|part| !part.is_empty()) {
            if !name.is_empty() {
                name.push('.');
            }
            if part.starts_with(|c: char| c.is_ascii_digit()) {
                name.push('_');
            }
            name.extend(part.chars().map(
                |c| {
                    if c.is_ascii_alphanumeric() { c } else { '_' }
                },
            ));
        }
        if !name.contains('.') {
            name = format!("{PROGRAM}.unknown");
        }
        name
    }
}

/// The commands that are running.
#[derive(Debug, Default)]
pub struct Commands {
    /// The commands and the names of their commanders in Tron, by number.
    running: HashMap<u64, (Command, String)>,
    last: u64,
    last_internal: u64,
    /// The actors that are in RabbitMQ.
    migrated: HashSet<String>,
}

impl Commands {
    pub fn new(migrated: impl IntoIterator<Item = String>) -> Self {
        Self {
            migrated: migrated.into_iter().collect(),
            ..Default::default()
        }
    }

    /// Adds a command. Returns its number and the line to send to Tron, or `None` if all the
    /// numbers are in use.
    pub fn start(&mut self, command: Command) -> Option<(u64, String)> {
        let (range, last) = if command.internal {
            (INTERNAL_NUMBERS, &mut self.last_internal)
        } else {
            (NUMBERS, &mut self.last)
        };
        // Numbers are not reused until all the others are, so that late replies are not
        // assigned to a different command.
        let next = (*last + 1).max(*range.start());
        let number = (next..=*range.end())
            .chain(*range.start()..next)
            .find(|number| !self.running.contains_key(number))?;
        *last = number;

        let commander = command.tron_commander(&self.migrated);
        let line = format!(
            "{commander} {number} {} {}",
            command.actor, command.command_string
        );
        self.running.insert(number, (command, commander));
        Some((number, line))
    }

    /// Removes a command.
    pub fn remove(&mut self, number: u64) -> Option<Command> {
        self.running.remove(&number).map(|(command, _)| command)
    }

    /// Returns the command to which Tron replies, if it was sent from the exchange, and
    /// removes it if it is done.
    pub fn find(&mut self, reply: &HubReply) -> Option<Command> {
        let (command, commander) = self.running.get(&reply.command_id)?;
        if *commander != reply.commander {
            return None;
        }
        let command = command.clone();
        if reply.is_done() {
            self.running.remove(&reply.command_id);
        }
        Some(command)
    }

    /// Removes and returns the commands to actors that are not in the list.
    pub fn remove_disconnected(&mut self, actors: &[&str]) -> Vec<Command> {
        self.running
            .extract_if(|_, (command, _)| {
                !actors
                    .iter()
                    .any(|actor| actor.eq_ignore_ascii_case(&command.actor))
            })
            .map(|(_, (command, _))| command)
            .collect()
    }

    /// Removes and returns all the commands.
    pub fn remove_all(&mut self) -> Vec<Command> {
        self.running
            .drain()
            .map(|(_, (command, _))| command)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(commander_id: Option<&str>) -> Command {
        Command {
            actor: "tcc".to_string(),
            command_string: "status".to_string(),
            command_id: Some("uuid".to_string()),
            commander_id: commander_id.map(str::to_string),
            internal: false,
        }
    }

    fn reply(line: &str) -> HubReply {
        HubReply::parse(line).unwrap()
    }

    #[test]
    fn converts_the_name_of_the_commander() {
        for (commander_id, expected) in [
            (Some("boson.tcc"), "RMQ.boson"),
            (
                Some("amqp-client-1f2e.tcc"),
                "RMQ.amqp_client_1f2e",
            ),
            (Some("hal.cherno.tcc"), "RMQ.hal.cherno"),
            (Some("2m..x é"), "RMQ._2m.x__"),
            (Some("mytcc"), "RMQ.mytcc"),
            (Some("tcc"), "RMQ.tcc"),
            (Some(""), "RMQ.unknown"),
            (None, "RMQ.unknown"),
            // Migrated actors.
            (Some("cherno.tcc"), "cherno.cherno"),
            (
                Some("tron.APO.jose.cherno.tcc"),
                "APO.jose.cherno",
            ),
            (Some("tron.hub.cherno.tcc"), "hub.cherno"),
            (Some("tron.tcc"), "RMQ.tron"),
            (Some("tron...tcc"), "RMQ.unknown"),
        ] {
            let migrated = HashSet::from(["cherno".to_string()]);
            assert_eq!(
                command(commander_id).tron_commander(&migrated),
                expected
            );
        }
    }

    #[test]
    fn finds_the_command_until_it_is_done() {
        let mut commands = Commands::default();
        let (number, line) = commands.start(command(Some("boson.tcc"))).unwrap();
        assert_eq!(
            (number, line.as_str()),
            (1, "RMQ.boson 1 tcc status")
        );

        // Another client can use the same number.
        assert_eq!(commands.find(&reply("APO.jose 1 tcc :")), None);
        for line in [
            "RMQ.boson 1 tcc >",
            "RMQ.boson 1 tcc i a=1",
            "RMQ.boson 1 hub F",
        ] {
            assert_eq!(
                commands.find(&reply(line)),
                Some(command(Some("boson.tcc"))),
                "{line}"
            );
        }
        assert_eq!(commands.find(&reply("RMQ.boson 1 tcc :")), None);
    }

    #[test]
    fn commands_with_the_same_uuid_are_independent() {
        let mut commands = Commands::default();
        let first = command(Some("cherno.tcc"));
        let second = Command {
            actor: "mcp".to_string(),
            commander_id: Some("cherno.mcp".to_string()),
            ..first.clone()
        };
        commands.start(first.clone()).unwrap();
        commands.start(second.clone()).unwrap();
        assert_eq!(
            commands.find(&reply("RMQ.cherno 2 mcp :")),
            Some(second)
        );
        assert_eq!(
            commands.find(&reply("RMQ.cherno 1 tcc :")),
            Some(first)
        );
    }

    #[test]
    fn numbers_in_use_are_skipped() {
        let mut commands = Commands::default();
        commands.start(command(None)).unwrap();
        commands.last = *NUMBERS.end();
        assert_eq!(commands.start(command(None)).unwrap().0, 2);

        let internal = Command {
            internal: true,
            ..command(None)
        };
        for number in INTERNAL_NUMBERS {
            assert_eq!(
                commands.start(internal.clone()).unwrap().0,
                number
            );
        }
        assert_eq!(commands.start(internal.clone()), None);
        commands.remove(60_007).unwrap();
        assert_eq!(commands.start(internal).unwrap().0, 60_007);
    }

    #[test]
    fn removes_the_commands_to_disconnected_actors() {
        let mut commands = Commands::default();
        commands.start(command(None)).unwrap();
        assert!(commands.remove_disconnected(&["hub", "TCC"]).is_empty());
        assert_eq!(
            commands.remove_disconnected(&["hub"]),
            [command(None)]
        );
        assert!(commands.remove_all().is_empty());
    }
}
