# Process signals (`process-signal`)

`kernal_api::process_signal` handles process signals and Windows console
events synchronously, with no async runtime. It exists so a command-line tool
can track Ctrl+C, react to terminal resizes and forward signals to children
without depending on `ctrlc` or `signal-hook` (issue #634). The
daemon-oriented `control-signal` feature and
`async_engine::{wait_for_interrupt, TerminationSignal}` are unchanged.

## Kinds

| `ProcessSignal` | Unix      | Windows               |
|-----------------|-----------|-----------------------|
| `Interrupt`     | `SIGINT`  | `CTRL_C_EVENT`        |
| `Terminate`     | `SIGTERM` | not available         |
| `Hangup`        | `SIGHUP`  | not available         |
| `Quit`          | `SIGQUIT` | not available         |
| `WindowChange`  | `SIGWINCH`| not available         |
| `TerminalStop`  | `SIGTSTP` | not available         |
| `TerminalInput` | `SIGTTIN` | not available         |
| `TerminalOutput`| `SIGTTOU` | not available         |
| `Continue`      | `SIGCONT` | not available         |
| `CtrlBreak`     | not available | `CTRL_BREAK_EVENT`|
| `Close`         | not available | `CTRL_CLOSE_EVENT`|
| `Logoff`        | not available | `CTRL_LOGOFF_EVENT`|
| `Shutdown`      | not available | `CTRL_SHUTDOWN_EVENT`|

`ProcessSignal::is_supported` says which kinds the host has; registering an
unavailable kind fails with `ErrorKind::Unsupported`.
`ProcessSignal::raw_number` / `from_raw_number` convert to and from the host
number.

### Job control

Registering `TerminalStop`, `TerminalInput` or `TerminalOutput` replaces the
default stop for the rest of the process lifetime: Ctrl+Z, or a background
read or write to the terminal, no longer stops the process but runs the
handlers. A handler that still wants the process to stop must stop it
itself. The simplest way is to send itself `SIGSTOP`, which cannot be caught
and leaves every registration in place. Resetting the signal to `SIG_DFL` and
re-raising it also stops the process, but it removes the handler this module
installed, so later deliveries of that signal skip every registration. `Continue` only observes: the kernel
resumes a stopped process on `SIGCONT` whether or not a handler is
registered.

## What a handler receives

`SignalInfo` carries the kind, the raw signal number (Unix) or console control
type (Windows), the raw `si_code` on Unix, and `si_pid` as `sender_pid` and
`si_uid` as `sender_uid` when another process sent the signal (`kill`,
`raise`, `sigqueue`). Both are `None` for kernel-originated signals and on
Windows.

## Layers

```rust
use kernal_api::process_signal::{self, Disposition, ProcessSignal};

// Sync handler on a dedicated thread; unregistered when the guard drops.
let _guard = process_signal::on_signal(&[ProcessSignal::Interrupt], |info| {
    eprintln!("got {:?} from {:?}", info.signal(), info.sender_pid());
})?;

// A probe that observes and lets the delivery continue down the chain.
let _probe = process_signal::on_signal_chained(&[ProcessSignal::Interrupt], |_| {
    Disposition::NotHandled
})?;

// Flag set inside the signal handler.
let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
let id = process_signal::register_flag(ProcessSignal::Terminate, flag.clone())?;
process_signal::unregister_raw(id);
```

- `on_signal` / `on_signal_chained` return a `SignalHandlerGuard`. Once its
  `drop` returns, the handler is never called again. A handler may drop its
  own guard.
- `register_raw` (unsafe), `register_flag` and `register_counter` are the low
  level. On Unix the action runs inside the signal handler and must be
  async-signal-safe; it is the building block for forwarding a signal to a
  child with `kill`. Remove one with `unregister_raw`.
- `send(pid, kind)` delivers a kind: any Unix kind to one PID, or on Windows
  `CtrlBreak` to a console process group (a child spawned with
  `SpawnSpec::create_process_group`).

## Order and fall-through

1. Every raw action registered for the signal runs, oldest first.
2. Chained handlers run newest first, like `SetConsoleCtrlHandler`. An
   `on_signal` handler always counts as `Handled`; an `on_signal_chained`
   handler returning `NotHandled` passes the delivery to the next one.
3. If nothing handled it, Windows falls through to console handlers that were
   registered before this module's first registration, then to the system
   default (which ends the process for Ctrl+C). On Unix the delivery is
   consumed.

## Lifetime and threads

On Unix the first registration for a signal installs a handler through the
same private signal registry Tokio uses, so Tokio's signal streams and this
module coexist. From then on that signal no longer takes its default action,
even after every guard is dropped. One dispatcher thread runs every chained
handler, so a slow handler delays later deliveries. On Windows one console
control routine is installed for the process lifetime, and the system runs it
on a new thread per event. For `Close` and `Shutdown`, Windows ends the
process shortly after the routine returns.

The backends (`signal-hook-registry`, `SetConsoleCtrlHandler`) are private and
never appear in the public API.
