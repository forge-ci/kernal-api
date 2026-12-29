//! Runtime-free process signals: real deliveries to an isolated child.
//!
//! The child leads its own process group and signals itself, so nothing
//! reaches the test runner: on Unix every sendable kind, job control included
//! (`kill` of its own PID), on Windows `CTRL_BREAK_EVENT` through `GenerateConsoleCtrlEvent` for
//! its own console process group.
#![cfg(feature = "process-signal")]

use kernal_api::async_engine::RuntimeBuilder;
use kernal_api::process_signal::{
    on_signal, on_signal_chained, register_counter, register_flag, send, unregister_raw,
    Disposition, ProcessSignal, SignalInfo,
};
use kernal_api::{NormalizedPath, SpawnSpec};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

const CHILD: &str = "KERNAL_PROCESS_SIGNAL_CHILD";

#[test]
fn real_signals_reach_sync_chained_and_raw_handlers() {
    if let Some(report) = std::env::var_os(CHILD) {
        run_child(std::path::Path::new(&report));
        return;
    }
    let report = NormalizedPath::temp_dir()
        .join(format!("kernal-process-signal-{}.txt", std::process::id()));
    let _ = std::fs::remove_file(&report);
    let runtime = RuntimeBuilder::current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let status = runtime
        .run_within(
            async {
                let mut child = SpawnSpec::new(NormalizedPath::current_exe().expect("test binary"))
                    .args([
                        "--exact",
                        "process_signal::real_signals_reach_sync_chained_and_raw_handlers",
                        "--nocapture",
                        "--test-threads=1",
                    ])
                    .env(CHILD, &report)
                    .create_process_group(true)
                    .spawn()
                    .await
                    .expect("spawn fixture");
                child.wait_within(Duration::from_secs(60)).await
            },
            Duration::from_secs(90),
        )
        .expect("test runtime budget")
        .expect("fixture exit");
    assert!(status.success(), "signal fixture failed: {status:?}");
    // A filter that matched nothing would also exit 0; the report proves the
    // fixture ran and what it delivered.
    let delivered = std::fs::read_to_string(&report).expect("fixture report");
    let _ = std::fs::remove_file(&report);
    assert!(!delivered.trim().is_empty(), "no kind was delivered");
    let lines: Vec<(&str, &str)> = delivered
        .lines()
        .filter_map(|line| line.split_once(' '))
        .collect();
    // Every kind came from this one process, so one sender uid throughout.
    let uids: std::collections::HashSet<&str> = lines.iter().map(|(_, uid)| *uid).collect();
    assert_eq!(uids.len(), 1, "sender uids: {delivered}");
    // Job-control kinds are delivered to a handler instead of stopping.
    for kind in [
        ProcessSignal::TerminalStop,
        ProcessSignal::TerminalInput,
        ProcessSignal::TerminalOutput,
        ProcessSignal::Continue,
    ] {
        let name = format!("{kind:?}");
        assert_eq!(
            lines.iter().any(|(delivered, _)| *delivered == name),
            kind.is_supported(),
            "{kind:?} in {delivered}"
        );
    }
}

fn run_child(report: &std::path::Path) {
    let pid = std::process::id();
    let mut delivered = String::new();
    for kind in ProcessSignal::ALL
        .into_iter()
        .filter(|kind| kind.is_supported())
    {
        if let Some(uid) = deliver_once(kind, pid) {
            delivered.push_str(&format!("{kind:?} {uid:?}\n"));
        }
    }
    std::fs::write(report, delivered).expect("write report");
}

/// Register every layer for `kind`, send it, and check each saw it. Returns
/// the reported sender uid, or `None` when this host cannot send `kind`.
fn deliver_once(kind: ProcessSignal, pid: u32) -> Option<Option<u32>> {
    let flag = Arc::new(AtomicBool::new(false));
    let counter = Arc::new(AtomicUsize::new(0));
    let flag_id = register_flag(kind, Arc::clone(&flag)).expect("flag");
    let counter_id = register_counter(kind, Arc::clone(&counter)).expect("counter");

    let (main_tx, main_rx) = mpsc::channel::<(SignalInfo, std::thread::ThreadId)>();
    let main = on_signal(&[kind], move |info| {
        let thread = std::thread::current().id();
        let _ = main_tx.send((*info, thread));
    })
    .expect("main handler");
    // Registered later, so it runs first and falls through to `main`.
    let (probe_tx, probe_rx) = mpsc::channel::<ProcessSignal>();
    let probe = on_signal_chained(&[kind], move |info| {
        let _ = probe_tx.send(info.signal());
        Disposition::NotHandled
    })
    .expect("probe handler");

    match send(pid, kind) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::Unsupported => {
            assert!(unregister_raw(flag_id) && unregister_raw(counter_id));
            return None;
        }
        Err(error) => panic!("send {kind:?}: {error}"),
    }

    let wait = Duration::from_secs(10);
    assert_eq!(probe_rx.recv_timeout(wait), Ok(kind), "probe saw {kind:?}");
    let (info, thread) = main_rx.recv_timeout(wait).expect("main handler ran");
    assert_eq!(info.signal(), kind);
    assert_eq!(Some(info.number()), kind.raw_number());
    if info.code().is_some() {
        assert_eq!(info.sender_pid(), Some(pid), "{kind:?} sender");
        assert!(info.sender_uid().is_some(), "{kind:?} sender uid");
    } else {
        assert_eq!(info.sender_uid(), None, "{kind:?} has no Unix sender");
    }
    assert_ne!(
        thread,
        std::thread::current().id(),
        "handler ran on its own thread"
    );
    // Raw actions run before the chain, so they are visible by now.
    assert!(flag.load(Ordering::SeqCst), "flag set for {kind:?}");
    assert!(counter.load(Ordering::SeqCst) >= 1, "counter for {kind:?}");

    drop(probe);
    drop(main);
    assert!(unregister_raw(flag_id));
    assert!(!unregister_raw(flag_id), "second unregister is a no-op");
    assert!(unregister_raw(counter_id));
    Some(info.sender_uid())
}
