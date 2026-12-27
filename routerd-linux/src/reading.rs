//! The host at one moment.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use crate::host::HostProbe;
use crate::system::{ProbeError, ReadCommand, SystemFile, SystemProbe, Tool};

/// Everything that the adapter can ask, with the answers.
///
/// An adapter on a reading never waits, and all its results are about the same moment.
/// Taking the reading is what waits, so it can happen in another thread.
#[derive(Debug, Clone)]
pub struct Reading {
    tools: BTreeMap<Tool, &'static str>,
    commands: BTreeMap<ReadCommand, Result<String, ProbeError>>,
    files: BTreeMap<SystemFile, Result<String, ProbeError>>,
}

impl Reading {
    pub fn of(system: &impl SystemProbe) -> Self {
        let tools = Tool::ALL.into_iter();
        let files = SystemFile::ALL.into_iter();
        let commands = ReadCommand::ALL.into_iter().filter(|command| {
            !matches!(
                command,
                ReadCommand::FullRuleset | ReadCommand::ConntrackV4 | ReadCommand::ConntrackV6
            )
        });
        Self {
            tools: tools
                .filter_map(|tool| Some((tool, system.location(tool)?)))
                .collect(),
            files: files.map(|file| (file, system.read(file))).collect(),
            commands: commands
                .map(|command| (command, system.run(command)))
                .collect(),
        }
    }

    /// Read the host this process runs on. All commands together get `budget`, and those
    /// that do not finish in it are a [`ProbeError::Timeout`].
    pub fn host(budget: Duration) -> Self {
        Self::of(&HostProbe::until(Instant::now() + budget))
    }

    /// What is known when the host does not answer any more: the programs and files of
    /// this reading, and a [`ProbeError::Timeout`] for every command.
    #[must_use]
    pub fn unanswered(mut self) -> Self {
        for (command, answer) in &mut self.commands {
            if !matches!(answer, Err(ProbeError::Missing(_))) {
                *answer = Err(ProbeError::Timeout(command.tool().name()));
            }
        }
        self
    }
}

impl SystemProbe for Reading {
    fn location(&self, tool: Tool) -> Option<&'static str> {
        self.tools.get(&tool).copied()
    }

    fn run(&self, command: ReadCommand) -> Result<String, ProbeError> {
        let missing = Err(ProbeError::Missing(command.tool().name()));
        self.commands.get(&command).cloned().unwrap_or(missing)
    }

    fn read(&self, file: SystemFile) -> Result<String, ProbeError> {
        let missing = Err(ProbeError::Missing(file.path()));
        self.files.get(&file).cloned().unwrap_or(missing)
    }
}
