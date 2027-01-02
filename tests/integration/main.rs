//! Consolidated integration test binary (RUST-037, forge-ci/kernal-api#788).
//!
//! All non-allocator integration test suites live in this single binary so
//! test builds link the full `kernal-api` dependency graph once instead of
//! 11 redundant times.
//!
//! `tests/allocator_heap_profile.rs` stays as the 2nd standalone integration
//! binary because it declares `#[global_allocator]` and starts the one-way
//! process-global heap profiler while `unified_contract` asserts it is dormant.
//!
//! Non-policy suites are mounted at crate root so self-re-executing tests
//! preserve their `<module>::<test>` exact IDs. Source-inspection policy tests
//! stay grouped under `mod source_policy` so cross-host archive replay can
//! exclude them via `-E 'not test(/^source_policy::/)'`.

// Shared test support modules, compiled once for the whole integration binary.
#[path = "../support/readiness_marker.rs"]
mod marker_support;

#[cfg(feature = "wasm-sketch-host")]
#[path = "../support/threaded_fixture.rs"]
mod threaded_fixture;

// -- daemon ------------------------------------------------------------------
#[path = "../daemon/broker_client.rs"]
mod broker_client;
#[path = "../daemon/broker_v2.rs"]
mod broker_v2;
#[path = "../daemon/daemon_identity_control.rs"]
mod daemon_identity_control;
#[path = "../daemon/daemon_registration.rs"]
mod daemon_registration;
#[path = "../daemon/daemon_registration_v2.rs"]
mod daemon_registration_v2;

// -- data --------------------------------------------------------------------
#[path = "../data/base64_codec.rs"]
mod base64_codec;
#[path = "../data/command_schema_contract.rs"]
mod command_schema_contract;
#[path = "../data/config_toml.rs"]
mod config_toml;
#[path = "../data/crypto_vectors.rs"]
mod crypto_vectors;
#[path = "../data/json_documents.rs"]
mod json_documents;
#[path = "../data/lsm_store_facade.rs"]
mod lsm_store_facade;
#[path = "../data/lsm_store_format.rs"]
mod lsm_store_format;
#[path = "../data/secret_bytes.rs"]
mod secret_bytes;
#[path = "../data/secure_random.rs"]
mod secure_random;
#[path = "../data/source_cpp.rs"]
mod source_cpp;
#[path = "../data/sqlite_facade.rs"]
mod sqlite_facade;
#[path = "../data/text_similarity.rs"]
mod text_similarity;

// -- diagnostics -------------------------------------------------------------
#[path = "../diagnostics/crash_facade.rs"]
mod crash_facade;
#[path = "../diagnostics/debug_symbol_split.rs"]
mod debug_symbol_split;
#[path = "../diagnostics/unified_contract.rs"]
mod unified_contract;

// -- fs ----------------------------------------------------------------------
#[path = "../fs/blake3_facade.rs"]
mod blake3_facade;
#[path = "../fs/bounded_file_lock.rs"]
mod bounded_file_lock;
#[path = "../fs/context_file_observation.rs"]
mod context_file_observation;
#[path = "../fs/directory_cursor.rs"]
mod directory_cursor;
#[path = "../fs/directory_walk_options.rs"]
mod directory_walk_options;
#[path = "../fs/directory_walk_parallelism.rs"]
mod directory_walk_parallelism;
#[path = "../fs/directory_walk_traversal.rs"]
mod directory_walk_traversal;
#[path = "../fs/fs_scan.rs"]
mod fs_scan;
#[path = "../fs/fs_watch_facade.rs"]
mod fs_watch_facade;
#[path = "../fs/materialization.rs"]
mod materialization;
#[path = "../fs/open_acl.rs"]
mod open_acl;
#[path = "../fs/private_regular_file_facade.rs"]
mod private_regular_file_facade;
#[path = "../fs/public_file_handle.rs"]
mod public_file_handle;
#[path = "../fs/readiness_marker.rs"]
mod readiness_marker;
#[cfg(feature = "fs")]
#[path = "../fs/scoped_directory.rs"]
mod scoped_directory;
#[path = "../fs/sha256_facade.rs"]
mod sha256_facade;
#[path = "../fs/temporary_directory.rs"]
mod temporary_directory;
#[path = "../fs/temporary_file.rs"]
mod temporary_file;
#[path = "../fs/tree_hash.rs"]
mod tree_hash;
#[path = "../fs/user_home.rs"]
mod user_home;
#[path = "../fs/whole_file_lock.rs"]
mod whole_file_lock;
#[path = "../fs/write_seal_facade.rs"]
mod write_seal_facade;

// -- net ---------------------------------------------------------------------
#[path = "../net/archive_facade.rs"]
mod archive_facade;
#[path = "../net/archive_writers.rs"]
mod archive_writers;
#[path = "../net/async_biased_race.rs"]
mod async_biased_race;
#[path = "../net/async_blocking_channel.rs"]
mod async_blocking_channel;
#[path = "../net/async_bounded_channel.rs"]
mod async_bounded_channel;
#[path = "../net/async_broadcast.rs"]
mod async_broadcast;
#[path = "../net/async_fair_race.rs"]
mod async_fair_race;
#[path = "../net/async_mutex.rs"]
mod async_mutex;
#[path = "../net/async_notify_task.rs"]
mod async_notify_task;
#[path = "../net/async_rw_lock.rs"]
mod async_rw_lock;
#[path = "../net/async_task_local.rs"]
mod async_task_local;
#[path = "../net/async_timers_permits.rs"]
mod async_timers_permits;
#[path = "../net/bounded_ipc_connect.rs"]
mod bounded_ipc_connect;
#[path = "../net/http_client.rs"]
mod http_client;
#[path = "../net/http_client_options.rs"]
mod http_client_options;
#[path = "../net/http_server.rs"]
mod http_server;
#[path = "../net/owner_only_local_ipc.rs"]
mod owner_only_local_ipc;
#[path = "../net/p2p.rs"]
mod p2p;
#[path = "../net/websocket_client.rs"]
mod websocket_client;

// -- process -----------------------------------------------------------------
#[path = "../process/ape_launch.rs"]
mod ape_launch;
#[path = "../process/bounded_child_wait.rs"]
mod bounded_child_wait;
#[path = "../process/control_signal.rs"]
mod control_signal;
#[path = "../process/dylib_probe.rs"]
mod dylib_probe;
#[path = "../process/executable_naming.rs"]
mod executable_naming;
#[path = "../process/foreground_command.rs"]
mod foreground_command;
#[path = "../process/interrupt_notification.rs"]
mod interrupt_notification;
#[path = "../process/native_jobserver.rs"]
mod native_jobserver;
#[path = "../process/posix_arguments.rs"]
mod posix_arguments;
#[path = "../process/process_exit_observation.rs"]
mod process_exit_observation;
#[path = "../process/process_host_control.rs"]
mod process_host_control;
#[path = "../process/process_identity.rs"]
mod process_identity;
#[path = "../process/process_owner_death_contract.rs"]
mod process_owner_death_contract;
#[path = "../process/process_resources.rs"]
mod process_resources;
#[path = "../process/process_session.rs"]
mod process_session;
#[path = "../process/process_session_control.rs"]
mod process_session_control;
#[path = "../process/process_session_streaming.rs"]
mod process_session_streaming;
#[path = "../process/process_signal.rs"]
mod process_signal;
#[path = "../process/process_target.rs"]
mod process_target;
#[path = "../process/process_usage.rs"]
mod process_usage;
#[path = "../process/session_spawn_cost.rs"]
mod session_spawn_cost;
#[path = "../process/spawn_helper.rs"]
mod spawn_helper;
#[path = "../process/spawn_mode_facade.rs"]
mod spawn_mode_facade;
#[path = "../process/sync_environment.rs"]
mod sync_environment;
#[path = "../process/termination_signal.rs"]
mod termination_signal;
#[path = "../process/windows_app_resources.rs"]
mod windows_app_resources;
#[path = "../process/windows_spawn_cleanup.rs"]
mod windows_spawn_cleanup;

// -- source_policy -----------------------------------------------------------
// Grouped under `source_policy::` so cross-host archive replay on non-Linux
// hosts can exclude source-tree inspection tests via `-E 'not test(/^source_policy::/)'`.
#[path = "../source_policy"]
mod source_policy {
    mod daemon_frame_v1;
    mod daemon_identity;
    mod facade_policy;
    mod glibc_floor;
    mod version_policy;
}

// -- terminal ----------------------------------------------------------------
#[path = "../terminal/bounded_terminal_input.rs"]
mod bounded_terminal_input;
#[path = "../terminal/system_tray.rs"]
mod system_tray;
#[path = "../terminal/terminal_input_ownership.rs"]
mod terminal_input_ownership;
#[path = "../terminal/terminal_input_windows.rs"]
mod terminal_input_windows;
#[path = "../terminal/terminal_keys.rs"]
mod terminal_keys;
#[path = "../terminal/terminal_style.rs"]
mod terminal_style;
#[path = "../terminal/webview_page_bootstrap.rs"]
mod webview_page_bootstrap;
#[path = "../terminal/webview_window_options.rs"]
mod webview_window_options;

// -- wasm --------------------------------------------------------------------
#[path = "../wasm/threaded_artifact_profile.rs"]
mod threaded_artifact_profile;
#[path = "../wasm/threaded_root_execution.rs"]
mod threaded_root_execution;
#[path = "../wasm/wasm_admission.rs"]
mod wasm_admission;
#[path = "../wasm/wasm_epoch_cancellation.rs"]
mod wasm_epoch_cancellation;
#[path = "../wasm/wasm_execution_limits.rs"]
mod wasm_execution_limits;
#[path = "../wasm/wasm_feature_isolation.rs"]
mod wasm_feature_isolation;
#[path = "../wasm/wasm_fuel_limits.rs"]
mod wasm_fuel_limits;
#[path = "../wasm/wasm_guest_facade.rs"]
mod wasm_guest_facade;
#[path = "../wasm/wasm_tauri_screenshot.rs"]
mod wasm_tauri_screenshot;
#[path = "../wasm/wasm_worker_containment.rs"]
mod wasm_worker_containment;
