//! What a process holds: every host answers, or says that it cannot.

use kernal_api::platform::process::resources::{
    current, snapshot, Activity, HandleLimit, PeerState, Reading, ResourceSampler,
    ResourceSnapshot, Verdict, WatchPolicy,
};
use std::io::{Read as _, Write as _};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

const CHILD: &str = "KERNAL_PROCESS_RESOURCES_CHILD";

/// Handle counts cover the whole process, so each test runs in its own.
/// Returns whether this is that process.
fn alone(test: &str) -> bool {
    if std::env::var_os(CHILD).is_some() {
        return true;
    }
    let output = Command::new(std::env::current_exe().expect("test binary"))
        .args([&format!("process_resources::{test}"), "--exact"])
        .args(["--nocapture", "--test-threads=1"])
        .env(CHILD, "1")
        .output()
        .expect("run the test in its own process");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    false
}

fn connection(listener: &TcpListener) -> (TcpStream, TcpStream) {
    let near = TcpStream::connect(listener.local_addr().expect("address")).expect("connect");
    (near, listener.accept().expect("accept").0)
}

fn closed(snapshot: &ResourceSnapshot, state: PeerState) -> Option<usize> {
    let sockets = snapshot.closed_peers.as_ref().value()?;
    Some(
        sockets
            .iter()
            .filter(|socket| socket.state == state)
            .count(),
    )
}

#[test]
fn this_process_reports_plausible_values() {
    let now = SystemTime::now();
    let own = current().expect("own snapshot");
    assert_eq!(own.pid, std::process::id());
    assert!(own.open_handles.value().expect("handles") > 0);
    assert!(own.threads.value().expect("threads") > 0);
    let resident = own.resident_bytes.value().expect("resident");
    assert!(resident > 0);
    assert!(own.peak_resident_bytes.value().expect("peak") > 0);
    assert!(own.cpu_time.value().expect("CPU") < Duration::from_secs(3600));
    let started = own.started_at.value().expect("start");
    let age = now.duration_since(started).unwrap_or_default();
    assert!(age < Duration::from_secs(3600), "started {age:?} ago");
    if let Reading::Value(kinds) = own.handle_kinds {
        let sum = kinds.sockets + kinds.pipes + kinds.files + kinds.other;
        assert_eq!(Some(sum), own.open_handles.value());
    }
    if let Reading::Value(HandleLimit {
        soft: Some(soft), ..
    }) = own.handle_limit
    {
        let percent = own.handle_percent_used().value().expect("percent");
        assert!(percent > 0.0 && percent <= 100.0, "{percent}% of {soft}");
    }
}

/// CPU time is a real duration on every host, not a count in native units.
#[test]
fn cpu_time_is_in_seconds() {
    if !alone("cpu_time_is_in_seconds") {
        return;
    }
    let cpu = || current().expect("snapshot").cpu_time.value().expect("CPU");
    let before = cpu();
    let started = Instant::now();
    while started.elapsed() < Duration::from_millis(500) {
        std::hint::black_box(started);
    }
    let used = cpu() - before;
    assert!(
        used > Duration::from_millis(50) && used < Duration::from_millis(1500),
        "{used:?} of CPU for 500 ms of work"
    );
}

#[test]
fn open_handles_are_counted_by_kind_and_returned() {
    if !alone("open_handles_are_counted_by_kind_and_returned") {
        return;
    }
    const PAIRS: u64 = 20;
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let before = current().expect("before");
    let held: Vec<_> = (0..PAIRS).map(|_| connection(&listener)).collect();
    let during = current().expect("during");
    let rise =
        during.open_handles.value().expect("open") - before.open_handles.value().expect("open");
    assert!(rise >= PAIRS * 2, "{rise} handles for {PAIRS} pairs");
    if let (Reading::Value(was), Reading::Value(is)) = (before.handle_kinds, during.handle_kinds) {
        assert_eq!(is.sockets - was.sockets, PAIRS * 2);
        assert_eq!((is.pipes, is.files), (was.pipes, was.files));
    }
    drop(held);
    let after = current()
        .expect("after")
        .open_handles
        .value()
        .expect("open");
    // Windows keeps a few helper handles from the first connection.
    assert!(after < before.open_handles.value().expect("open") + PAIRS);
}

#[test]
fn a_peer_that_stops_sending_is_not_reported_as_closed() {
    if !alone("a_peer_that_stops_sending_is_not_reported_as_closed") {
        return;
    }
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let (near, mut far) = connection(&listener);
    let open = current().expect("open");
    if open.closed_peers == Reading::Unsupported {
        return;
    }
    assert_eq!(closed(&open, PeerState::Closed), Some(0));
    assert_eq!(closed(&open, PeerState::HalfClosed), Some(0));

    near.shutdown(Shutdown::Write).expect("half-close");
    assert_eq!(far.read(&mut [0]).expect("see the end"), 0);
    let half = current().expect("half");
    assert_eq!(closed(&half, PeerState::Closed), Some(0));
    assert_eq!(closed(&half, PeerState::HalfClosed), Some(1));

    far.shutdown(Shutdown::Write).expect("close the rest");
    let both = Instant::now() + Duration::from_secs(5);
    while closed(&current().expect("both"), PeerState::Closed) == Some(0) {
        assert!(
            Instant::now() < both,
            "a closed connection was not reported"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn another_process_is_readable_and_an_absent_one_is_an_error() {
    if std::env::var_os(CHILD).is_some() {
        println!("ready");
        std::io::stdout().flush().expect("flush");
        let _ = std::io::stdin().read(&mut [0]);
        return;
    }
    let test = "process_resources::another_process_is_readable_and_an_absent_one_is_an_error";
    let mut child = Command::new(std::env::current_exe().expect("test binary"))
        .args([test, "--exact", "--nocapture", "--test-threads=1"])
        .env(CHILD, "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn");
    let mut stdout = child.stdout.take().expect("stdout");
    let mut seen = Vec::new();
    while !String::from_utf8_lossy(&seen).contains("ready") {
        let mut byte = [0];
        assert_eq!(
            stdout.read(&mut byte).expect("read"),
            1,
            "child ended early"
        );
        seen.push(byte[0]);
    }
    let other = snapshot(child.id()).expect("child snapshot");
    drop(child.stdin.take());
    child.wait().expect("wait");
    assert_eq!(other.pid, child.id());
    assert!(other.open_handles.value().expect("handles") > 0);
    assert!(other.threads.value().expect("threads") > 0);
    assert_eq!(other.closed_peers, Reading::Unsupported);

    assert!(snapshot(i32::MAX as u32).is_err());
}

/// The point of all this: one query names the leak.
#[test]
fn one_query_names_a_leak_and_clears_when_it_is_fixed() {
    if !alone("one_query_names_a_leak_and_clears_when_it_is_fixed") {
        return;
    }
    let sampler = ResourceSampler::start(
        WatchPolicy {
            interval: Duration::from_millis(20),
            persist_for: Duration::from_millis(400),
            ..WatchPolicy::new("fix it")
        },
        Activity::default,
    )
    .expect("start");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let leaked: Vec<TcpStream> = (0..5)
        .map(|_| {
            let (near, far) = connection(&listener);
            far.shutdown(Shutdown::Write).expect("close our side");
            drop(near);
            far
        })
        .collect();
    std::thread::sleep(Duration::from_millis(800));
    let report = sampler.report().expect("report");
    println!("{}\n{}", report.to_text(), report.to_json());
    if report.snapshot.closed_peers != Reading::Unsupported {
        assert_eq!(report.verdict, Verdict::Leaking);
        assert_eq!(report.leaked_sockets, 5);
        drop(leaked);
        let report = sampler.report().expect("report");
        assert_eq!(report.leaked_sockets, 0);
    }
}

/// Prints the cost; the bound only catches a reading that scales badly.
#[test]
fn a_reading_with_a_thousand_sockets_is_cheap() {
    if !alone("a_reading_with_a_thousand_sockets_is_cheap") {
        return;
    }
    let _ = kernal_api::platform::resources::raise_open_file_limit();
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let _held: Vec<_> = (0..500).map(|_| connection(&listener)).collect();
    let started = Instant::now();
    const READINGS: u32 = 20;
    for _ in 0..READINGS {
        current().expect("snapshot");
    }
    let each = started.elapsed() / READINGS;
    println!("one reading with 1000 sockets: {each:?}");
    assert!(each < Duration::from_millis(250), "{each:?}");
}
