//! No-op spawn-helper session stub for Windows.

use std::io;
use std::process::Command;
use std::time::Duration;

use crate::spawn_helper::{Launch, Streams};
use crate::{ProcessOutputEvent, ProcessSessionExit, ProcessSessionOptions, SpawnAdmission};

pub(crate) struct HelperSession(());

pub(crate) async fn start(
    _command: &Command,
    _clear_env: bool,
    _launch: &Launch,
    _streams: &Streams,
    _options: ProcessSessionOptions,
    _admission: Option<&SpawnAdmission>,
) -> Option<io::Result<HelperSession>> {
    None
}

impl HelperSession {
    pub(crate) fn pid(&self) -> u32 {
        let () = self.0;
        unreachable!("spawn helper is inactive on Windows")
    }

    pub(crate) async fn next_output(&self) -> Option<ProcessOutputEvent> {
        let () = self.0;
        unreachable!("spawn helper is inactive on Windows")
    }

    pub(crate) async fn shutdown_output(&self) -> io::Result<()> {
        let () = self.0;
        unreachable!("spawn helper is inactive on Windows")
    }

    pub(crate) async fn wait(&self) -> io::Result<ProcessSessionExit> {
        let () = self.0;
        unreachable!("spawn helper is inactive on Windows")
    }

    pub(crate) async fn poll(&self) -> io::Result<Option<ProcessSessionExit>> {
        let () = self.0;
        unreachable!("spawn helper is inactive on Windows")
    }

    pub(crate) async fn kill(&self) -> io::Result<()> {
        let () = self.0;
        unreachable!("spawn helper is inactive on Windows")
    }

    pub(crate) async fn terminate_group_soft(&self) -> io::Result<bool> {
        let () = self.0;
        unreachable!("spawn helper is inactive on Windows")
    }

    pub(crate) async fn write_stdin(&self, _bytes: &[u8]) -> io::Result<()> {
        let () = self.0;
        unreachable!("spawn helper is inactive on Windows")
    }

    pub(crate) async fn close_stdin(&self) -> io::Result<()> {
        let () = self.0;
        unreachable!("spawn helper is inactive on Windows")
    }

    pub(crate) async fn cpu_time(&self) -> io::Result<Option<Duration>> {
        let () = self.0;
        unreachable!("spawn helper is inactive on Windows")
    }
}
