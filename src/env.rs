//! Typed environment variable access and canonical boolean env-flag parsing
//! (`ENV-01..06`, `forge-ci/kernal-api#759`, `forge-ci/ci.yml#767`).
//!
//! Every key declared here is registered in `docs/env.json`. Boolean switches
//! share one canonical parser ([`parse_flag_str`] / [`env_flag`] /
//! [`is_on_value`] / [`is_off_value`]) so every module agrees on truthy and
//! falsy spellings (`1`/`true`/`yes`/`on` vs `""`/`0`/`false`/`no`/`off`).

#![allow(dead_code)]

use std::ffi::{OsStr, OsString};
use std::process::Command;

/// Registered environment variables read or passed by `kernal-api`.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum EnvKey {
    BenchHidpi,
    DbusSessionBusAddress,
    Display,
    GdkBackend,
    GithubActions,
    Home,
    KernalApiBoundedOwnerDeathHelper,
    KernalApiBuildIdCache,
    KernalApiCrashReportDir,
    KernalApiCrashSpoolDir,
    KernalApiHeapProfile,
    KernalApiLimitTestChild,
    KernalApiNoCrashHandler,
    KernalApiReleaseSymbols,
    KernalApiSymbolLineNumbers,
    KernalApiSymbolPath,
    KernalApiSymbolServers,
    KernalApiThreadedArtifactWasm,
    KernalApiTlsPlatformRoots,
    KernalCompilerGuestWasm,
    KernalComponentCompilerWasm,
    KernalFrameBench,
    KernalVerifyDamage,
    LibglAlwaysSoftware,
    LocalAppData,
    Logname,
    Path,
    RayonNumThreads,
    User,
    Username,
    UserProfile,
    WaylandDisplay,
    WindowId,
    XdgActivationToken,
    XdgConfigHome,
    XdgDataDirs,
    XdgDataHome,
    XdgRuntimeDir,
    XdgStateHome,
}

impl EnvKey {
    /// Wire name of the environment variable as registered in `docs/env.json`.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::BenchHidpi => "BENCH_HIDPI",
            Self::DbusSessionBusAddress => "DBUS_SESSION_BUS_ADDRESS",
            Self::Display => "DISPLAY",
            Self::GdkBackend => "GDK_BACKEND",
            Self::GithubActions => "GITHUB_ACTIONS",
            Self::Home => "HOME",
            Self::KernalApiBoundedOwnerDeathHelper => "KERNAL_API_BOUNDED_OWNER_DEATH_HELPER",
            Self::KernalApiBuildIdCache => "KERNAL_API_BUILD_ID_CACHE",
            Self::KernalApiCrashReportDir => "KERNAL_API_CRASH_REPORT_DIR",
            Self::KernalApiCrashSpoolDir => "KERNAL_API_CRASH_SPOOL_DIR",
            Self::KernalApiHeapProfile => "KERNAL_API_HEAP_PROFILE",
            Self::KernalApiLimitTestChild => "KERNAL_API_LIMIT_TEST_CHILD",
            Self::KernalApiNoCrashHandler => "KERNAL_API_NO_CRASH_HANDLER",
            Self::KernalApiReleaseSymbols => "KERNAL_API_RELEASE_SYMBOLS",
            Self::KernalApiSymbolLineNumbers => "KERNAL_API_SYMBOL_LINE_NUMBERS",
            Self::KernalApiSymbolPath => "KERNAL_API_SYMBOL_PATH",
            Self::KernalApiSymbolServers => "KERNAL_API_SYMBOL_SERVERS",
            Self::KernalApiThreadedArtifactWasm => "KERNAL_API_THREADED_ARTIFACT_WASM",
            Self::KernalApiTlsPlatformRoots => "KERNAL_API_TLS_PLATFORM_ROOTS",
            Self::KernalCompilerGuestWasm => "KERNAL_COMPILER_GUEST_WASM",
            Self::KernalComponentCompilerWasm => "KERNAL_COMPONENT_COMPILER_WASM",
            Self::KernalFrameBench => "KERNAL_FRAME_BENCH",
            Self::KernalVerifyDamage => "KERNAL_VERIFY_DAMAGE",
            Self::LibglAlwaysSoftware => "LIBGL_ALWAYS_SOFTWARE",
            Self::LocalAppData => "LOCALAPPDATA",
            Self::Logname => "LOGNAME",
            Self::Path => "PATH",
            Self::RayonNumThreads => "RAYON_NUM_THREADS",
            Self::User => "USER",
            Self::Username => "USERNAME",
            Self::UserProfile => "USERPROFILE",
            Self::WaylandDisplay => "WAYLAND_DISPLAY",
            Self::WindowId => "WINDOWID",
            Self::XdgActivationToken => "XDG_ACTIVATION_TOKEN",
            Self::XdgConfigHome => "XDG_CONFIG_HOME",
            Self::XdgDataDirs => "XDG_DATA_DIRS",
            Self::XdgDataHome => "XDG_DATA_HOME",
            Self::XdgRuntimeDir => "XDG_RUNTIME_DIR",
            Self::XdgStateHome => "XDG_STATE_HOME",
        }
    }

    /// Read this variable as an `OsString` if set.
    pub(crate) fn get_os(self) -> Option<OsString> {
        std::env::var_os(self.as_str())
    }

    /// Read this variable as UTF-8 if set and valid Unicode.
    pub(crate) fn get_string(self) -> Option<String> {
        std::env::var(self.as_str()).ok()
    }

    /// Return `true` when this boolean switch is explicitly enabled (`1`,
    /// `true`, `yes`, `on`, case-insensitive, trimmed).
    pub(crate) fn flag(self) -> bool {
        env_flag(self)
    }

    /// Return `true` when this variable is present in the environment.
    pub(crate) fn is_set(self) -> bool {
        self.get_os().is_some()
    }
}

/// Read an arbitrary caller-supplied environment variable name (for APIs whose
/// public contract accepts an arbitrary `&str` env-var name).
pub(crate) fn get_named_string(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// Read an arbitrary caller-supplied environment variable name as `OsString`.
pub(crate) fn get_named_os(name: &str) -> Option<OsString> {
    std::env::var_os(name)
}

/// Snapshot the ambient process environment.
pub(crate) fn vars_os() -> Vec<(OsString, OsString)> {
    std::env::vars_os().collect()
}

/// Canonical boolean env-flag parser.
///
/// - `"1" | "true" | "yes" | "on"` (trimmed, ASCII case-insensitive) => `Some(true)`
/// - `"" | "0" | "false" | "no" | "off"` (trimmed, ASCII case-insensitive) => `Some(false)`
/// - anything else => `None`
pub(crate) fn parse_flag_str(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "" | "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// Whether `value` spells a canonical truthy flag.
pub(crate) fn is_on_value(value: &str) -> bool {
    parse_flag_str(value) == Some(true)
}

/// Whether `value` spells a canonical falsy flag.
pub(crate) fn is_off_value(value: &str) -> bool {
    parse_flag_str(value) == Some(false)
}

/// Evaluate an optional `OsStr` environment value as a default-off boolean flag.
pub(crate) fn flag_from_os(value: Option<&OsStr>) -> bool {
    value.and_then(OsStr::to_str).is_some_and(is_on_value)
}

/// Evaluate a registered [`EnvKey`] as a default-off boolean flag.
pub(crate) fn env_flag(key: EnvKey) -> bool {
    flag_from_os(key.get_os().as_deref())
}

/// Typed child-process environment builder helpers for [`std::process::Command`].
pub(crate) trait CommandEnvExt {
    fn env_key<V: AsRef<OsStr>>(&mut self, key: EnvKey, value: V) -> &mut Self;
    fn env_remove_key(&mut self, key: EnvKey) -> &mut Self;
}

impl CommandEnvExt for Command {
    fn env_key<V: AsRef<OsStr>>(&mut self, key: EnvKey, value: V) -> &mut Self {
        self.env(key.as_str(), value)
    }

    fn env_remove_key(&mut self, key: EnvKey) -> &mut Self {
        self.env_remove(key.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_on_and_off_spellings_agree() {
        for on in ["1", "true", "TRUE", "yes", "Yes", "on", " ON ", "\t1\n"] {
            assert_eq!(parse_flag_str(on), Some(true), "expected on for {on:?}");
            assert!(is_on_value(on));
            assert!(!is_off_value(on));
            assert!(flag_from_os(Some(OsStr::new(on))));
        }
        for off in ["", "   ", "0", "false", "FALSE", "no", "No", "off", " OFF "] {
            assert_eq!(parse_flag_str(off), Some(false), "expected off for {off:?}");
            assert!(!is_on_value(off));
            assert!(is_off_value(off));
            assert!(!flag_from_os(Some(OsStr::new(off))));
        }
        for other in ["2", "512", "auto", "always", "maybe"] {
            assert_eq!(parse_flag_str(other), None, "expected None for {other:?}");
            assert!(!is_on_value(other));
            assert!(!is_off_value(other));
            assert!(!flag_from_os(Some(OsStr::new(other))));
        }
        assert!(!flag_from_os(None));
    }
}
