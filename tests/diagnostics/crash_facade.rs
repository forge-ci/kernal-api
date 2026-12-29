//! Consumer-style contract for the crash facade's public surface.
//!
//! This fixture is a separate crate, so it can only reach what a real client
//! can. An in-crate test can name `CrashMetadata` through the private `use`
//! in `crash`, so it cannot notice the type being unreachable from outside.
//!
//! zccache hit exactly that: `kernal_api::crash::install` is the entry point,
//! but naming its argument meant reaching into `crash::spool`.

#![cfg(feature = "crash")]

use kernal_api::crash::{CrashMetadata, CrashPolicy, CrashSamplerConfig, InstallError};
use std::time::Duration;

/// `install`'s argument type is nameable from `install`'s own module.
#[test]
fn a_client_can_name_the_metadata_install_asks_for() {
    let metadata = CrashMetadata {
        app_class: "build-cache".to_string(),
        app_name: "zccache".to_string(),
        app_version: "1.13.22".to_string(),
        instance_name: String::new(),
        creation_time_ms: 0,
        cwd: String::new(),
    };

    assert_eq!(metadata.app_name, "zccache");

    // The same type, reached the long way. If these ever diverge, one of the
    // two paths has been repointed at something else.
    let via_spool: kernal_api::crash::spool::CrashMetadata = metadata.clone();
    assert_eq!(via_spool, metadata);

    // Named here so the policy a client passes alongside it stays reachable
    // from the same place.
    assert_eq!(CrashPolicy::default(), CrashPolicy::On);

    let defaults = CrashSamplerConfig::default();
    assert_eq!(defaults.interval, Duration::from_millis(100));
    assert_eq!(defaults.max_interval, Duration::from_secs(1));
    let inert = kernal_api::crash::install_with_sampler_config(
        CrashPolicy::Off,
        metadata.clone(),
        CrashSamplerConfig {
            interval: Duration::from_millis(250),
            max_interval: Duration::from_secs(2),
        },
    )
    .expect("a client can select the cadence");
    assert!(!inert.is_armed());
    assert!(matches!(
        kernal_api::crash::install_with_sampler_config(
            CrashPolicy::On,
            metadata,
            CrashSamplerConfig {
                interval: Duration::ZERO,
                max_interval: Duration::from_secs(1),
            },
        ),
        Err(InstallError::InvalidSamplerConfig)
    ));
}

const NO_SAMPLER_CHILD_ENV: &str = "KERNAL_API_TEST_NO_SAMPLER_CRASH_DIR";
const NO_SAMPLER_TEST: &str =
    "crash_facade::sampler_less_mode_still_spools_a_parseable_crash_record";

fn no_sampler_metadata() -> CrashMetadata {
    CrashMetadata {
        app_class: "test".to_string(),
        app_name: "no-sampler-crash".to_string(),
        app_version: "0".to_string(),
        instance_name: String::new(),
        creation_time_ms: 0,
        cwd: String::new(),
    }
}

/// #640: with the sampler disabled nothing samples the threads, yet a real
/// fault in a child process still leaves a complete record in the explicit
/// spool directory (#639), with the fault code and address, argv, and an
/// empty thread sample.
#[test]
fn sampler_less_mode_still_spools_a_parseable_crash_record() {
    if let Some(dir) = std::env::var_os(NO_SAMPLER_CHILD_ENV) {
        let guard = kernal_api::crash::install_with_options(
            CrashPolicy::On,
            no_sampler_metadata(),
            kernal_api::crash::InstallOptions::new()
                .without_sampler()
                .spool_dir(kernal_api::NormalizedPath::from(dir)),
        )
        .expect("install sampler-less capture");
        assert!(guard.is_armed());
        assert!(!guard.sampler_enabled());
        std::thread::sleep(Duration::from_millis(300));
        assert!(!guard.sample_ready(), "sampler-less mode sampled threads");
        // SAFETY: deliberately fault on an unmapped, non-null low address.
        unsafe { std::ptr::write_volatile(std::ptr::without_provenance_mut::<u8>(16), 1) };
        unreachable!("the store above must fault");
    }

    let root = tempfile::tempdir().expect("temp root");
    let spool = kernal_api::NormalizedPath::new(root.path()).join("spool");
    let child =
        std::process::Command::new(kernal_api::NormalizedPath::current_exe().expect("test binary"))
            .args([
                NO_SAMPLER_TEST,
                "--exact",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(NO_SAMPLER_CHILD_ENV, &spool)
            .env_remove(kernal_api::crash::NO_CRASH_HANDLER_ENV)
            .env_remove(kernal_api::crash::spool::SPOOL_DIR_ENV)
            .output()
            .expect("run crashing child");
    assert!(
        !child.status.success(),
        "child did not crash: {}\n{}",
        child.status,
        String::from_utf8_lossy(&child.stderr)
    );

    let records: Vec<_> = std::fs::read_dir(&spool)
        .expect("explicit spool directory was created")
        .flatten()
        .map(|entry| std::fs::read(spool.join(entry.file_name())).expect("read record"))
        .filter(|bytes| bytes.len() == kernal_api::crash::spool::RECORD_SIZE)
        .collect();
    assert_eq!(
        records.len(),
        1,
        "expected one complete record; child: {}\n{}",
        child.status,
        String::from_utf8_lossy(&child.stderr)
    );
    let report = kernal_api::crash::spool::parse(&records[0]).expect("parseable record");
    assert_eq!(report.metadata.app_name, "no-sampler-crash");
    assert_ne!(report.fault_code, 0, "fault code missing");
    assert_ne!(report.tid, 0, "faulting thread id missing");
    assert!(report.threads.is_empty(), "no sampler ran, so no sample");
    assert!(
        report.argv.iter().any(|arg| arg == NO_SAMPLER_TEST),
        "argv missing from record: {:?}",
        report.argv
    );
}
