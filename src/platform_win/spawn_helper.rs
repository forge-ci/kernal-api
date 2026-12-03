//! No-op spawn helper implementation for Windows.

use std::io;
use std::process::Command;
use std::time::Duration;

use running_process::{ProcessError, RunOutput};

pub(crate) fn run_if_requested() {}

pub(crate) fn enable_current_exe() -> io::Result<()> {
    Ok(())
}

pub(crate) fn enable_with_command(_command: Command) -> io::Result<()> {
    Ok(())
}

pub(crate) fn helper_pid() -> Option<u32> {
    None
}

pub(crate) fn run_bounded(
    _command: &Command,
    _clear_env: bool,
    _timeout: Duration,
    _output_limit: usize,
    _kill_owner: bool,
    _nice: Option<i32>,
) -> Option<Result<RunOutput, ProcessError>> {
    None
}
