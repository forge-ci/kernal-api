//! Cross-platform public facade tests for [`kernal_api::spawn_helper`].
//!
//! Linux-specific mechanics (`PPID`, `pidfd`, `PR_SET_PDEATHSIG` cleanup, and
//! helper-death failover) live alongside the implementation in
//! `src/platform_linux/spawn_helper_tests.rs`.

use std::process::Command;
use std::time::Duration;

use kernal_api::spawn_helper::{
    enable_with_command, helper_pid, run_if_requested, DISABLE_ENV, HELPER_ENV,
};
use kernal_api::{run_bounded_command, shell_spec};

const SMOKE_ENV: &str = "KERNAL_API_SPAWN_HELPER_FACADE_SMOKE";
const DISABLED_ENV: &str = "KERNAL_API_SPAWN_HELPER_FACADE_DISABLED";

fn reentry(test: &str) -> Command {
    let mut command =
        Command::new(kernal_api::NormalizedPath::current_exe().expect("test executable"));
    command.args([test, "--exact", "--nocapture", "--test-threads=1"]);
    command
}

#[test]
fn helper_reentry_point() {
    run_if_requested();
}

#[test]
fn facade_constants_and_inactive_defaults() {
    assert_eq!(HELPER_ENV, "KERNAL_API_SPAWN_HELPER");
    assert_eq!(DISABLE_ENV, "KERNAL_API_SPAWN_HELPER_DISABLE");
    // Outside a helper invocation this must return immediately.
    run_if_requested();
    assert_eq!(helper_pid(), None);
}

#[test]
fn smoke_reentry_point() {
    if std::env::var_os(SMOKE_ENV).is_none() {
        return;
    }
    enable_with_command(reentry("spawn_helper::helper_reentry_point"))
        .expect("enable_with_command must succeed");
    // Calling enable a second time is idempotent.
    let first_pid = helper_pid();
    enable_with_command(reentry("spawn_helper::helper_reentry_point"))
        .expect("second enable_with_command is idempotent");
    assert_eq!(helper_pid(), first_pid);

    let output = run_bounded_command(shell_spec("echo helper-ok"), Duration::from_secs(30), 4096)
        .expect("bounded run succeeds with helper enabled");
    assert_eq!(output.exit.raw_code(), 0);
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("helper-ok"),
        "unexpected stdout: {:?}",
        String::from_utf8_lossy(&output.stdout)
    );
}

#[test]
fn disabled_reentry_point() {
    if std::env::var_os(DISABLED_ENV).is_none() {
        return;
    }
    enable_with_command(reentry("spawn_helper::helper_reentry_point"))
        .expect("enable_with_command returns Ok(()) when disabled");
    assert_eq!(helper_pid(), None);
}

#[test]
fn enable_with_command_is_idempotent_and_runs_bounded_commands() {
    let status = reentry("spawn_helper::smoke_reentry_point")
        .env(SMOKE_ENV, "1")
        .status()
        .expect("run facade smoke scenario");
    assert!(status.success(), "facade smoke scenario failed: {status:?}");
}

#[test]
fn disable_env_prevents_starting_the_helper() {
    let status = reentry("spawn_helper::disabled_reentry_point")
        .env(DISABLED_ENV, "1")
        .env(DISABLE_ENV, "1")
        .status()
        .expect("run facade disabled scenario");
    assert!(
        status.success(),
        "facade disabled scenario failed: {status:?}"
    );
}
