//! Deterministic, identity-gated symbol discovery (#638).
//!
//! The order is part of the contract:
//!
//! 1. an extracted embedded section supplied with the capture;
//! 2. a manifest adjacent to the native module;
//! 3. paths or a manifest declared during registration;
//! 4. native symbols adjacent to the module;
//! 5. a build-id cache;
//! 6. configured local symbol stores;
//! 7. admin-configured symbol servers, then this build's GitHub release
//!    sidecar (`<name>-v<version>-<triple>-symbols.tar.zst`, REL-009).
//!
//! A path or matching filename is never sufficient. Every candidate must
//! carry the module's expected identity (when it came from a manifest) and its
//! own bytes must independently verify as the same build before it can win.
//! All parsing stays in this short-lived worker process.

use std::collections::HashSet;
use std::path::Path;

use prost::Message as _;

use kernal_api::symbolize::wire::{DiscoveryConfig, DiscoverySource, ModuleRef};
use kernal_api::NormalizedPath;

/// Environment variable containing build-id cache roots.
#[allow(dead_code)]
pub const BUILD_ID_CACHE_ENV: &str = crate::env::EnvKey::KernalApiBuildIdCache.as_str();
/// Admin-only, comma-separated HTTP(S) symbol-server base URLs.
#[allow(dead_code)]
pub const SYMBOL_SERVERS_ENV: &str = crate::env::EnvKey::KernalApiSymbolServers.as_str();
/// Platform path-list of additional local symbol-store roots.
#[allow(dead_code)]
pub const SYMBOL_PATH_ENV: &str = crate::env::EnvKey::KernalApiSymbolPath.as_str();
const MANIFEST_SCHEMA: &str = "kernal-api-symbol-manifest/v1";
const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;
const MAX_MANIFEST_MODULES: usize = 1024;
const MAX_ARTIFACTS_PER_MODULE: usize = 32;
pub(crate) const MAX_SYMBOL_BYTES: u64 = 256 * 1024 * 1024;
const MAX_SERVER_RESPONSE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_SERVER_AGGREGATE_BYTES: u64 = 128 * 1024 * 1024;
const MAX_SYMBOL_SERVERS: usize = 8;
const MAX_CAPTURE_IDENTITY_BYTES: u64 = 512 * 1024 * 1024;

/// A process-level symbol manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SymbolManifest {
    /// Stable schema identifier.
    pub schema: String,
    /// Modules described by this manifest.
    pub modules: Vec<ManifestModule>,
}

/// One exact-build entry in a [`SymbolManifest`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManifestModule {
    /// Optional display-only module name. It is never used for selection.
    pub name: Option<String>,
    /// Exact typed build identity used to select this entry.
    pub identity: SymbolIdentity,
    /// Candidate artifacts for this exact build.
    pub artifacts: Vec<ManifestArtifact>,
}

/// Typed module/symbol identity.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub enum SymbolIdentity {
    /// PE CodeView / PDB GUID plus age.
    PePdb {
        /// RFC-4122 byte-order GUID as 32 hex digits.
        guid: String,
        /// PDB age.
        age: u32,
    },
    /// GNU ELF build-id.
    ElfBuildId {
        /// Lowercase hexadecimal build-id.
        hex: String,
    },
    /// Mach-O `LC_UUID`.
    MachoUuid {
        /// Lowercase hexadecimal UUID.
        hex: String,
    },
}

impl SymbolIdentity {
    fn parse(value: &str) -> Option<Self> {
        if let Some(value) = value.strip_prefix("pdb:") {
            let (guid, age) = value.rsplit_once('-')?;
            return Self::PePdb {
                guid: guid.to_owned(),
                age: age.parse().ok()?,
            }
            .normalized();
        }
        if let Some(hex) = value.strip_prefix("elf:") {
            return Self::ElfBuildId { hex: hex.into() }.normalized();
        }
        value
            .strip_prefix("macho:")
            .and_then(|hex| Self::MachoUuid { hex: hex.into() }.normalized())
    }

    fn normalized(&self) -> Option<Self> {
        match self {
            Self::PePdb { guid, age } => Some(Self::PePdb {
                guid: normalized_hex(guid, Some(32), true)?,
                age: *age,
            }),
            Self::ElfBuildId { hex } => Some(Self::ElfBuildId {
                hex: normalized_hex(hex, None, false)?,
            }),
            Self::MachoUuid { hex } => Some(Self::MachoUuid {
                hex: normalized_hex(hex, Some(32), true)?,
            }),
        }
    }
}

fn normalized_hex(value: &str, exact_len: Option<usize>, allow_hyphens: bool) -> Option<String> {
    let compact = if allow_hyphens {
        value.replace('-', "")
    } else {
        value.to_owned()
    };
    if compact.is_empty()
        || compact.len() % 2 != 0
        || exact_len.is_some_and(|length| compact.len() != length)
        || !compact.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return None;
    }
    Some(compact.to_ascii_lowercase())
}

/// One symbol artifact in a manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManifestArtifact {
    /// Parser format.
    pub format: SymbolArtifactFormat,
    /// Where the artifact resides.
    pub storage: ArtifactStorage,
    /// Optional SHA-256 of the artifact bytes.
    pub sha256: Option<String>,
    /// Optional exact byte length.
    pub expected_size: Option<u64>,
}

/// Symbol artifact parser format.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum SymbolArtifactFormat {
    /// Microsoft PDB.
    Pdb,
    /// ELF/DWARF object or split-debug file.
    ElfDwarf,
    /// Mach-O dSYM object.
    MachoDsym,
}

/// Manifest storage declaration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArtifactStorage {
    /// A path relative to the manifest directory.
    RelativePath {
        /// Traversal-free relative path.
        path: NormalizedPath,
    },
}

#[cfg(test)]
fn encode_manifest(manifest: &SymbolManifest) -> Vec<u8> {
    manifest_proto::Manifest::from(manifest).encode_to_vec()
}

fn decode_manifest(bytes: &[u8]) -> Option<SymbolManifest> {
    manifest_proto::Manifest::decode(bytes)
        .ok()?
        .try_into()
        .ok()
}

mod manifest_proto {
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct Manifest {
        #[prost(string, tag = "1")]
        pub schema: String,
        #[prost(message, repeated, tag = "2")]
        pub modules: Vec<Module>,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub struct Module {
        #[prost(string, optional, tag = "1")]
        pub name: Option<String>,
        #[prost(message, optional, tag = "2")]
        pub identity: Option<Identity>,
        #[prost(message, repeated, tag = "3")]
        pub artifacts: Vec<Artifact>,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub struct Identity {
        #[prost(oneof = "identity::Kind", tags = "1, 2, 3")]
        pub kind: Option<identity::Kind>,
    }

    pub mod identity {
        #[derive(Clone, PartialEq, prost::Oneof)]
        pub enum Kind {
            #[prost(message, tag = "1")]
            PePdb(super::PePdb),
            #[prost(string, tag = "2")]
            ElfBuildId(String),
            #[prost(string, tag = "3")]
            MachoUuid(String),
        }
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub struct PePdb {
        #[prost(string, tag = "1")]
        pub guid: String,
        #[prost(uint32, tag = "2")]
        pub age: u32,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub struct Artifact {
        #[prost(int32, tag = "1")]
        pub format: i32,
        #[prost(string, tag = "2")]
        pub relative_path: String,
        #[prost(string, optional, tag = "3")]
        pub sha256: Option<String>,
        #[prost(uint64, optional, tag = "4")]
        pub expected_size: Option<u64>,
    }
}

impl From<&SymbolManifest> for manifest_proto::Manifest {
    fn from(value: &SymbolManifest) -> Self {
        Self {
            schema: value.schema.clone(),
            modules: value.modules.iter().map(Into::into).collect(),
        }
    }
}

impl TryFrom<manifest_proto::Manifest> for SymbolManifest {
    type Error = ();

    fn try_from(value: manifest_proto::Manifest) -> Result<Self, Self::Error> {
        Ok(Self {
            schema: value.schema,
            modules: value
                .modules
                .into_iter()
                .map(TryInto::try_into)
                .collect::<Result<_, _>>()?,
        })
    }
}

impl From<&ManifestModule> for manifest_proto::Module {
    fn from(value: &ManifestModule) -> Self {
        Self {
            name: value.name.clone(),
            identity: Some((&value.identity).into()),
            artifacts: value.artifacts.iter().map(Into::into).collect(),
        }
    }
}

impl TryFrom<manifest_proto::Module> for ManifestModule {
    type Error = ();

    fn try_from(value: manifest_proto::Module) -> Result<Self, Self::Error> {
        Ok(Self {
            name: value.name,
            identity: value.identity.ok_or(())?.try_into()?,
            artifacts: value
                .artifacts
                .into_iter()
                .map(TryInto::try_into)
                .collect::<Result<_, _>>()?,
        })
    }
}

impl From<&SymbolIdentity> for manifest_proto::Identity {
    fn from(value: &SymbolIdentity) -> Self {
        use manifest_proto::identity::Kind;
        let kind = match value {
            SymbolIdentity::PePdb { guid, age } => Kind::PePdb(manifest_proto::PePdb {
                guid: guid.clone(),
                age: *age,
            }),
            SymbolIdentity::ElfBuildId { hex } => Kind::ElfBuildId(hex.clone()),
            SymbolIdentity::MachoUuid { hex } => Kind::MachoUuid(hex.clone()),
        };
        Self { kind: Some(kind) }
    }
}

impl TryFrom<manifest_proto::Identity> for SymbolIdentity {
    type Error = ();

    fn try_from(value: manifest_proto::Identity) -> Result<Self, Self::Error> {
        use manifest_proto::identity::Kind;
        match value.kind.ok_or(())? {
            Kind::PePdb(value) => Ok(Self::PePdb {
                guid: value.guid,
                age: value.age,
            }),
            Kind::ElfBuildId(hex) => Ok(Self::ElfBuildId { hex }),
            Kind::MachoUuid(hex) => Ok(Self::MachoUuid { hex }),
        }
    }
}

impl From<&ManifestArtifact> for manifest_proto::Artifact {
    fn from(value: &ManifestArtifact) -> Self {
        let ArtifactStorage::RelativePath { path } = &value.storage;
        Self {
            format: match value.format {
                SymbolArtifactFormat::Pdb => 0,
                SymbolArtifactFormat::ElfDwarf => 1,
                SymbolArtifactFormat::MachoDsym => 2,
            },
            relative_path: path.to_string_lossy().into_owned(),
            sha256: value.sha256.clone(),
            expected_size: value.expected_size,
        }
    }
}

impl TryFrom<manifest_proto::Artifact> for ManifestArtifact {
    type Error = ();

    fn try_from(value: manifest_proto::Artifact) -> Result<Self, Self::Error> {
        let format = match value.format {
            0 => SymbolArtifactFormat::Pdb,
            1 => SymbolArtifactFormat::ElfDwarf,
            2 => SymbolArtifactFormat::MachoDsym,
            _ => return Err(()),
        };
        Ok(Self {
            format,
            storage: ArtifactStorage::RelativePath {
                path: NormalizedPath::from(value.relative_path),
            },
            sha256: value.sha256,
            expected_size: value.expected_size,
        })
    }
}

/// A verified symbol source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedSymbolSource {
    /// Discovery tier that won.
    pub source: DiscoverySource,
    /// Verified symbol-file path.
    pub path: NormalizedPath,
}

/// Outcome of walking every discovery tier.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolveOutcome {
    /// The first exact-identity candidate.
    Found(ResolvedSymbolSource),
    /// No candidate existed.
    NotFound,
    /// Candidates existed, but every one failed identity verification.
    Mismatched {
        /// Number of rejected candidates.
        rejected: usize,
    },
}

/// Outcome of sequential, bounded configured-server discovery.
pub enum ServerResolve<T> {
    /// First response whose bytes verified and parsed.
    Found {
        /// Source URL for reporting.
        url: String,
        /// Caller-produced parsed value.
        value: T,
        /// The verified download, kept on disk (#818).
        ///
        /// Symbol *names* are parsed during verification and need nothing
        /// further. Line programs are read later, in a pre-pass over the
        /// addresses a capture actually contains, and that needs the file to
        /// still exist. Dropping this removes it, so it is held for as long as
        /// the symbols it describes.
        ///
        /// The worker is one-shot and handles a single capture, so the
        /// lifetime is bounded by the process — no cache, no eviction, no
        /// cleanup path to get wrong.
        retained: tempfile::TempPath,
    },
    /// No origin yielded a candidate response.
    NotFound,
    /// Candidate responses arrived but did not verify and parse.
    Mismatched {
        /// Number of rejected response bodies.
        rejected: usize,
    },
}

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
struct Candidate {
    source: DiscoverySource,
    path: NormalizedPath,
    claimed_identity: Option<SymbolIdentity>,
    format: Option<SymbolArtifactFormat>,
    sha256: Option<String>,
    expected_size: Option<u64>,
}

/// Discover a symbol file using the documented precedence.
///
/// `symbol_file_name` is the native sidecar name (for example `app.pdb`).
/// `verify` must compute identity from the candidate's own bytes and return
/// true only for the expected build. Keeping this callback format-neutral lets
/// the walker cover PDB, ELF, and Mach-O without moving parsers into the daemon.
pub fn resolve_symbols(
    module: &ModuleRef,
    config: &DiscoveryConfig,
    expected_debug_id: &str,
    expected_format: SymbolArtifactFormat,
    symbol_file_name: &Path,
    configured_stores: &[NormalizedPath],
    mut verify: impl FnMut(&Path) -> bool,
) -> ResolveOutcome {
    let Some(expected_identity) = SymbolIdentity::parse(expected_debug_id) else {
        return ResolveOutcome::NotFound;
    };
    let candidates = candidates(
        module,
        config,
        expected_debug_id,
        symbol_file_name,
        configured_stores,
    );
    let mut seen = HashSet::new();
    let mut rejected = 0usize;

    for candidate in candidates {
        if !seen.insert(candidate.clone()) || !candidate.path.is_file() {
            continue;
        }
        let claim_matches = candidate
            .claimed_identity
            .as_ref()
            .is_none_or(|claimed| claimed.normalized().as_ref() == Some(&expected_identity));
        let format_matches = candidate
            .format
            .is_none_or(|format| format == expected_format);
        let snapshot = (claim_matches && format_matches)
            .then(|| snapshot_candidate(&candidate))
            .flatten();
        if let Some(snapshot) = snapshot.filter(|snapshot| verify(snapshot.path())) {
            // Keep the private snapshot alive until verification and parsing
            // have both completed. Reports still name the declared source.
            drop(snapshot);
            return ResolveOutcome::Found(ResolvedSymbolSource {
                source: candidate.source,
                path: candidate.path,
            });
        }
        rejected += 1;
    }

    if rejected == 0 {
        ResolveOutcome::NotFound
    } else {
        ResolveOutcome::Mismatched { rejected }
    }
}

fn candidates(
    module: &ModuleRef,
    config: &DiscoveryConfig,
    expected_debug_id: &str,
    symbol_file_name: &Path,
    configured_stores: &[NormalizedPath],
) -> Vec<Candidate> {
    let mut out = Vec::new();

    if let Some(path) = module.embedded_symbol_path.as_deref() {
        out.push(Candidate {
            source: DiscoverySource::Embedded,
            path: NormalizedPath::from(path),
            claimed_identity: None,
            format: None,
            sha256: None,
            expected_size: None,
        });
    }

    if let Some(image) = module.path_hint.as_deref().map(Path::new) {
        for manifest in adjacent_manifest_paths(image) {
            extend_manifest(
                &mut out,
                &manifest,
                module,
                DiscoverySource::AdjacentManifest,
            );
        }
    }

    if let Some(manifest) = config.registered_manifest.as_deref().map(Path::new) {
        extend_manifest(&mut out, manifest, module, DiscoverySource::Registration);
    }
    for path in &config.registered_symbol_paths {
        out.push(Candidate {
            source: DiscoverySource::Registration,
            path: candidate_from_declared_path(Path::new(path), symbol_file_name),
            claimed_identity: None,
            format: None,
            sha256: None,
            expected_size: None,
        });
    }

    if let Some(image) = module.path_hint.as_deref().map(Path::new) {
        if let Some(parent) = image.parent() {
            out.push(Candidate {
                source: DiscoverySource::AdjacentNative,
                path: NormalizedPath::from(parent).join(symbol_file_name),
                claimed_identity: None,
                format: None,
                sha256: None,
                expected_size: None,
            });
        }
    }

    for root in cache_roots() {
        out.push(Candidate {
            source: DiscoverySource::BuildIdCache,
            path: cache_candidate(&root, expected_debug_id, symbol_file_name),
            claimed_identity: None,
            format: None,
            sha256: None,
            expected_size: None,
        });
    }

    for root in configured_stores {
        out.push(Candidate {
            source: DiscoverySource::ConfiguredStore,
            path: root.join(symbol_file_name),
            claimed_identity: None,
            format: None,
            sha256: None,
            expected_size: None,
        });
    }

    out
}

fn adjacent_manifest_paths(image: &Path) -> [NormalizedPath; 2] {
    let appended = NormalizedPath::from(format!("{}.kernal-symbols.pb", image.to_string_lossy()));
    let replaced = NormalizedPath::from(image).with_extension("kernal-symbols.pb");
    [appended, replaced]
}

fn cache_candidate(root: &Path, identity: &str, symbol_file_name: &Path) -> NormalizedPath {
    let root = NormalizedPath::from(root);
    if let Some(build_id) = identity.strip_prefix("elf:") {
        let split = build_id.len().min(2);
        return root
            .join(".build-id")
            .join(&build_id[..split])
            .join(format!("{}.debug", &build_id[split..]));
    }
    if let Some(debug_id) = identity.strip_prefix("pdb:") {
        let key = pdb_guid_age_key(debug_id).unwrap_or_else(|| debug_id.replace('-', ""));
        return root.join(symbol_file_name).join(key).join(symbol_file_name);
    }
    if let Some(uuid) = identity.strip_prefix("macho:") {
        return root.join(uuid).join(symbol_file_name);
    }
    root.join(identity).join(symbol_file_name)
}

fn pdb_guid_age_key(debug_id: &str) -> Option<String> {
    let (guid, age) = debug_id.rsplit_once('-')?;
    let age: u32 = age.parse().ok()?;
    Some(format!(
        "{}{age:x}",
        guid.replace('-', "").to_ascii_uppercase()
    ))
}

fn cache_roots() -> Vec<NormalizedPath> {
    let mut roots = parse_path_list(crate::env::EnvKey::KernalApiBuildIdCache.get_os());
    if roots.is_empty() {
        roots.push(default_cache_root());
    }
    roots
}

fn default_cache_root() -> NormalizedPath {
    #[cfg(windows)]
    {
        crate::env::EnvKey::LocalAppData.get_os().map_or_else(
            || NormalizedPath::from(r"C:\ProgramData\kernal-api\symbol-cache"),
            |base| {
                NormalizedPath::from(base)
                    .join("kernal-api")
                    .join("symbol-cache")
            },
        )
    }
    #[cfg(unix)]
    {
        crate::env::EnvKey::XdgStateHome
            .get_os()
            .map(NormalizedPath::from)
            .or_else(|| {
                crate::env::EnvKey::Home
                    .get_os()
                    .map(NormalizedPath::from)
                    .map(|home| home.join(".local").join("state"))
            })
            .map_or_else(
                || NormalizedPath::from("/tmp/kernal-api-state/symbol-cache"),
                |base| base.join("kernal-api").join("symbol-cache"),
            )
    }
}

fn extend_manifest(
    out: &mut Vec<Candidate>,
    manifest_path: &Path,
    _module: &ModuleRef,
    source: DiscoverySource,
) {
    use std::io::Read as _;

    let Ok(file) = std::fs::File::open(manifest_path) else {
        return;
    };
    let mut bytes = Vec::new();
    if file
        .take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut bytes)
        .is_err()
        || bytes.len() as u64 > MAX_MANIFEST_BYTES
    {
        return;
    }
    let Some(manifest) = decode_manifest(&bytes) else {
        return;
    };
    if manifest.schema != MANIFEST_SCHEMA || manifest.modules.len() > MAX_MANIFEST_MODULES {
        return;
    }
    let Ok(parent) =
        NormalizedPath::canonicalize(manifest_path.parent().unwrap_or_else(|| Path::new("")))
    else {
        return;
    };
    for entry in manifest.modules {
        if entry.artifacts.len() > MAX_ARTIFACTS_PER_MODULE {
            continue;
        }
        for artifact in entry.artifacts {
            let ArtifactStorage::RelativePath { path } = artifact.storage;
            if path.is_absolute()
                || path.components().any(|part| {
                    matches!(
                        part,
                        std::path::Component::ParentDir
                            | std::path::Component::RootDir
                            | std::path::Component::Prefix(_)
                    )
                })
            {
                continue;
            }
            let joined = parent.join(path);
            let Ok(resolved) = NormalizedPath::canonicalize(&joined) else {
                continue;
            };
            if !resolved.starts_with(&parent) {
                continue;
            }
            out.push(Candidate {
                source,
                path: resolved,
                claimed_identity: Some(entry.identity.clone()),
                format: Some(artifact.format),
                sha256: artifact.sha256,
                expected_size: artifact.expected_size,
            });
        }
    }
}

fn candidate_from_declared_path(path: &Path, symbol_file_name: &Path) -> NormalizedPath {
    if path.is_dir() {
        NormalizedPath::from(path).join(symbol_file_name)
    } else {
        NormalizedPath::from(path)
    }
}

fn parse_path_list(raw: Option<std::ffi::OsString>) -> Vec<NormalizedPath> {
    raw.map_or_else(Vec::new, |value| {
        NormalizedPath::split_paths(&value)
            .into_iter()
            .filter(|path| !path.as_os_str().is_empty())
            .collect()
    })
}

fn snapshot_candidate(candidate: &Candidate) -> Option<tempfile::NamedTempFile> {
    use kernal_api::hash::Sha256Hasher;
    use std::io::{Read as _, Write as _};

    let mut source = std::fs::File::open(&candidate.path).ok()?;
    let mut snapshot = tempfile::NamedTempFile::new().ok()?;
    let mut hasher = Sha256Hasher::new();
    let mut buffer = [0_u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let read = source.read(&mut buffer).ok()?;
        if read == 0 {
            break;
        }
        total = total.checked_add(read as u64)?;
        if total > MAX_SYMBOL_BYTES {
            return None;
        }
        hasher.update(&buffer[..read]);
        snapshot.write_all(&buffer[..read]).ok()?;
    }
    if candidate
        .expected_size
        .is_some_and(|expected| total != expected)
    {
        return None;
    }
    let actual = hasher.finalize().to_hex();
    if candidate
        .sha256
        .as_deref()
        .is_some_and(|expected| !actual.eq_ignore_ascii_case(expected))
    {
        return None;
    }
    snapshot.flush().ok()?;
    Some(snapshot)
}

/// Verify that the on-disk image still has the SHA-256 captured while the
/// module was loaded.
///
/// Symbol format identities are extracted only after this passes. If the path
/// was replaced between capture and worker execution, symbolization degrades
/// rather than deriving an identity from a different build.
pub fn captured_image_still_matches(module: &ModuleRef) -> bool {
    use kernal_api::hash::Sha256Hasher;
    use std::io::Read as _;

    let Some(expected) = module
        .code_id
        .as_deref()
        .and_then(|value| value.strip_prefix("sha256:"))
    else {
        return true;
    };
    if expected.len() != 64 || !expected.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return false;
    }
    let Some(path) = module.path_hint.as_deref() else {
        return false;
    };
    if std::fs::metadata(path)
        .map(|metadata| metadata.len() > MAX_CAPTURE_IDENTITY_BYTES)
        .unwrap_or(true)
    {
        return false;
    }
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut hasher = Sha256Hasher::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let Ok(read) = file.read(&mut buffer) else {
            return false;
        };
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let actual = hasher.finalize().to_hex();
    actual.eq_ignore_ascii_case(expected)
}

/// Resolve opt-in server candidates sequentially using typed platform keys.
///
/// The environment is inherited from the daemon process; target-provided
/// capture JSON cannot add a server. Redirects are disabled so an approved
/// HTTPS origin cannot silently bounce to another scheme or host. Each
/// response is bounded before it reaches a parser, and callers must still
/// verify the downloaded bytes' exact module identity.
pub fn resolve_configured_server<T>(
    identity: &str,
    symbol_file_name: &Path,
    verify: impl FnMut(&Path) -> Option<T>,
) -> ServerResolve<T> {
    let servers = crate::env::EnvKey::KernalApiSymbolServers
        .get_string()
        .map(|value| {
            value
                .split(',')
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let mut verify = verify;
    let from_servers = resolve_from_servers(&servers, identity, symbol_file_name, &mut verify);
    let server_rejected = match from_servers {
        ServerResolve::Found { .. } => return from_servers,
        ServerResolve::NotFound => 0,
        ServerResolve::Mismatched { rejected } => rejected,
    };
    // REL-009 (#649): this build's own GitHub release sidecar.
    match resolve_release_sidecar(symbol_file_name, verify) {
        ServerResolve::NotFound if server_rejected == 0 => ServerResolve::NotFound,
        ServerResolve::NotFound => ServerResolve::Mismatched {
            rejected: server_rejected,
        },
        ServerResolve::Mismatched { rejected } => ServerResolve::Mismatched {
            rejected: rejected + server_rejected,
        },
        found => found,
    }
}

/// Release-sidecar origin override (#649). `off` disables the GitHub release
/// fallback; an `http(s)` base replaces the default release-download origin.
#[allow(dead_code)]
pub const RELEASE_SYMBOLS_ENV: &str = crate::env::EnvKey::KernalApiReleaseSymbols.as_str();
/// Where `<name>-v<version>-<triple>-symbols.tar.zst` sidecars are published
/// (REL-009): `<origin>/v<version>/<asset>`.
const RELEASE_SYMBOLS_ORIGIN: &str = "https://github.com/forge-ci/kernal-api/releases/download";
/// Native binaries this repository ships with release sidecars. Only these
/// names are ever requested, so a user's own module never leaks to GitHub.
const RELEASE_SYMBOL_BINARIES: &[&str] = &["kernal-symbolize", "conpty-sidecar"];
const MAX_RELEASE_ARCHIVE_BYTES: u64 = 128 * 1024 * 1024;
const MAX_RELEASE_ARCHIVE_ENTRIES: usize = 4096;

/// REL-009 sidecar asset name for one binary and target.
pub fn release_symbols_asset_name(name: &str, version: &str, triple: &str) -> String {
    format!("{name}-v{version}-{triple}-symbols.tar.zst")
}

fn release_binary_name(symbol_file_name: &Path) -> Option<&'static str> {
    let first = symbol_file_name
        .components()
        .find_map(|component| match component {
            std::path::Component::Normal(segment) => segment.to_str(),
            _ => None,
        })?;
    let stem = [".debug", ".dSYM", ".pdb"]
        .iter()
        .find_map(|suffix| first.strip_suffix(suffix))?
        .replace('_', "-");
    RELEASE_SYMBOL_BINARIES
        .iter()
        .copied()
        .find(|name| *name == stem)
}

fn release_symbols_origin(value: Option<&str>) -> Option<String> {
    let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) else {
        return Some(RELEASE_SYMBOLS_ORIGIN.to_owned());
    };
    let url = url::Url::parse(value).ok()?;
    matches!(url.scheme(), "http" | "https").then(|| value.trim_end_matches('/').to_owned())
}

fn normal_components(path: &Path) -> Vec<std::ffi::OsString> {
    path.components()
        .filter_map(|component| match component {
            std::path::Component::Normal(segment) => Some(segment.to_owned()),
            _ => None,
        })
        .collect()
}

/// Fetch this build's release sidecar and verify the member named
/// `symbol_file_name`. Missing assets or members are `NotFound`; members that
/// fail `verify` are `Mismatched`.
enum FetchOutcome {
    Ok(u64),
    TooLarge(u64),
    Unavailable,
}

fn build_symbol_http_client() -> Option<
    hyper_util::client::legacy::Client<
        hyper_rustls::HttpsConnector<hyper_util::client::legacy::connect::HttpConnector>,
        http_body_util::Empty<bytes::Bytes>,
    >,
> {
    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let tls = rustls::ClientConfig::builder_with_provider(std::sync::Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .ok()?
    .with_root_certificates(roots)
    .with_no_client_auth();
    let mut http = hyper_util::client::legacy::connect::HttpConnector::new();
    http.enforce_http(false);
    http.set_nodelay(true);
    let connector = hyper_rustls::HttpsConnectorBuilder::new()
        .with_tls_config(tls)
        .https_or_http()
        .enable_http1()
        .enable_http2()
        .wrap_connector(http);
    Some(
        hyper_util::client::legacy::Client::builder(hyper_util::rt::TokioExecutor::new())
            .build(connector),
    )
}

async fn send_with_redirects(
    client: &hyper_util::client::legacy::Client<
        hyper_rustls::HttpsConnector<hyper_util::client::legacy::connect::HttpConnector>,
        http_body_util::Empty<bytes::Bytes>,
    >,
    initial_url: &str,
    connect_timeout: std::time::Duration,
    max_redirects: usize,
) -> Option<hyper::Response<hyper::body::Incoming>> {
    let mut current = initial_url.to_owned();
    for hop in 0..=max_redirects {
        let uri = current.parse::<hyper::Uri>().ok()?;
        let request = hyper::Request::builder()
            .method(hyper::Method::GET)
            .uri(uri)
            .body(http_body_util::Empty::<bytes::Bytes>::new())
            .ok()?;
        let response = tokio::time::timeout(connect_timeout, client.request(request))
            .await
            .ok()?
            .ok()?;
        if !matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
            return Some(response);
        }
        if hop == max_redirects {
            return None;
        }
        let location = response
            .headers()
            .get(hyper::header::LOCATION)?
            .to_str()
            .ok()?;
        let next = url::Url::parse(&current).ok()?.join(location).ok()?;
        if !matches!(next.scheme(), "http" | "https") {
            return None;
        }
        current = next.into();
    }
    None
}

async fn fetch_url_to_file_async(
    initial_url: &str,
    connect_timeout: std::time::Duration,
    read_timeout: std::time::Duration,
    max_redirects: usize,
    max_bytes: u64,
    dest: &mut std::fs::File,
) -> FetchOutcome {
    use http_body_util::BodyExt as _;
    use std::io::Write as _;

    let Some(client) = build_symbol_http_client() else {
        return FetchOutcome::Unavailable;
    };
    let Some(res) = send_with_redirects(&client, initial_url, connect_timeout, max_redirects).await
    else {
        return FetchOutcome::Unavailable;
    };
    if !res.status().is_success() {
        return FetchOutcome::Unavailable;
    }
    let mut body = res.into_body();
    let mut copied = 0u64;
    let deadline = tokio::time::Instant::now() + read_timeout;
    loop {
        let Ok(next) = tokio::time::timeout_at(deadline, body.frame()).await else {
            return FetchOutcome::Unavailable;
        };
        let Some(frame_result) = next else {
            break;
        };
        let Ok(frame) = frame_result else {
            return FetchOutcome::Unavailable;
        };
        let Some(chunk) = frame.data_ref() else {
            continue;
        };
        let remaining = (max_bytes + 1).saturating_sub(copied) as usize;
        let to_write = chunk.len().min(remaining);
        if to_write > 0 && dest.write_all(&chunk[..to_write]).is_err() {
            return FetchOutcome::Unavailable;
        }
        copied = copied.saturating_add(to_write as u64);
        if copied > max_bytes {
            return FetchOutcome::TooLarge(copied);
        }
    }
    if dest.flush().is_err() {
        return FetchOutcome::Unavailable;
    }
    FetchOutcome::Ok(copied)
}

fn fetch_url_to_file(
    url: &str,
    connect_timeout: std::time::Duration,
    read_timeout: std::time::Duration,
    max_redirects: usize,
    max_bytes: u64,
    dest: &mut std::fs::File,
) -> FetchOutcome {
    let mut run = || {
        let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        else {
            return FetchOutcome::Unavailable;
        };
        runtime.block_on(fetch_url_to_file_async(
            url,
            connect_timeout,
            read_timeout,
            max_redirects,
            max_bytes,
            dest,
        ))
    };
    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::scope(|scope| scope.spawn(run).join().unwrap_or(FetchOutcome::Unavailable))
    } else {
        run()
    }
}

fn resolve_from_release<T>(
    origin: &str,
    name: &str,
    version: &str,
    triple: &str,
    symbol_file_name: &Path,
    mut verify: impl FnMut(&Path) -> Option<T>,
) -> ServerResolve<T> {
    use std::io::{Read as _, Write as _};
    use std::time::Duration;

    let url = format!(
        "{}/v{version}/{}",
        origin.trim_end_matches('/'),
        release_symbols_asset_name(name, version, triple)
    );
    let Ok(mut archive_file) = tempfile::NamedTempFile::new() else {
        return ServerResolve::NotFound;
    };
    // GitHub answers release downloads with a redirect to its asset CDN.
    match fetch_url_to_file(
        &url,
        Duration::from_secs(2),
        Duration::from_secs(30),
        4,
        MAX_RELEASE_ARCHIVE_BYTES,
        archive_file.as_file_mut(),
    ) {
        FetchOutcome::Ok(_) => {}
        FetchOutcome::TooLarge(_) => return ServerResolve::Mismatched { rejected: 1 },
        FetchOutcome::Unavailable => return ServerResolve::NotFound,
    }
    let Ok(archive_reader) = archive_file.reopen() else {
        return ServerResolve::NotFound;
    };
    let Ok(decoder) = ruzstd::decoding::StreamingDecoder::new(archive_reader) else {
        return ServerResolve::Mismatched { rejected: 1 };
    };
    let wanted = normal_components(symbol_file_name);
    let mut archive = tar::Archive::new(decoder);
    let Ok(entries) = archive.entries() else {
        return ServerResolve::Mismatched { rejected: 1 };
    };
    let mut rejected = 0usize;
    for entry in entries.take(MAX_RELEASE_ARCHIVE_ENTRIES) {
        let Ok(entry) = entry else {
            rejected += 1;
            break;
        };
        if !entry.header().entry_type().is_file() {
            continue;
        }
        #[allow(unknown_lints, ban_std_pathbuf)]
        let matches = entry
            .path()
            .is_ok_and(|path| normal_components(&path) == wanted);
        if !matches {
            continue;
        }
        let Ok(mut file) = tempfile::NamedTempFile::new() else {
            return ServerResolve::NotFound;
        };
        let mut member = entry.take(MAX_SYMBOL_BYTES + 1);
        let Ok(copied) = std::io::copy(&mut member, &mut file) else {
            rejected += 1;
            break;
        };
        if copied > MAX_SYMBOL_BYTES || file.flush().is_err() {
            rejected += 1;
            break;
        }
        if let Some(value) = verify(file.path()) {
            return ServerResolve::Found {
                url: format!("{url}#{}", symbol_file_name.to_string_lossy()),
                value,
                retained: file.into_temp_path(),
            };
        }
        rejected += 1;
        break;
    }
    if rejected == 0 {
        ServerResolve::NotFound
    } else {
        ServerResolve::Mismatched { rejected }
    }
}

fn resolve_release_sidecar<T>(
    symbol_file_name: &Path,
    verify: impl FnMut(&Path) -> Option<T>,
) -> ServerResolve<T> {
    let Some(name) = release_binary_name(symbol_file_name) else {
        return ServerResolve::NotFound;
    };
    let configured = crate::env::EnvKey::KernalApiReleaseSymbols.get_string();
    if configured.as_deref().is_some_and(crate::env::is_off_value) {
        return ServerResolve::NotFound;
    }
    let Some(origin) = release_symbols_origin(configured.as_deref()) else {
        return ServerResolve::NotFound;
    };
    resolve_from_release(
        &origin,
        name,
        env!("CARGO_PKG_VERSION"),
        env!("KERNAL_API_BUILD_TARGET"),
        symbol_file_name,
        verify,
    )
}

fn resolve_from_servers<T>(
    servers: &[String],
    identity: &str,
    symbol_file_name: &Path,
    mut verify: impl FnMut(&Path) -> Option<T>,
) -> ServerResolve<T> {
    use std::time::Duration;

    let key = server_key(identity, symbol_file_name);
    let mut aggregate_bytes = 0u64;
    let mut rejected = 0usize;

    for base in servers.iter().take(MAX_SYMBOL_SERVERS) {
        let remaining = MAX_SERVER_AGGREGATE_BYTES.saturating_sub(aggregate_bytes);
        if remaining == 0 {
            break;
        }
        let response_limit = MAX_SERVER_RESPONSE_BYTES.min(remaining);
        let Ok(mut url) = url::Url::parse(base) else {
            continue;
        };
        if !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            continue;
        }
        let Ok(mut segments) = url.path_segments_mut() else {
            continue;
        };
        segments.pop_if_empty();
        for segment in &key {
            segments.push(segment);
        }
        drop(segments);

        let Ok(mut file) = tempfile::NamedTempFile::new() else {
            continue;
        };
        match fetch_url_to_file(
            url.as_str(),
            Duration::from_secs(2),
            Duration::from_secs(10),
            0,
            response_limit,
            file.as_file_mut(),
        ) {
            FetchOutcome::Ok(copied) => {
                aggregate_bytes = aggregate_bytes.saturating_add(copied);
            }
            FetchOutcome::TooLarge(copied) => {
                aggregate_bytes = aggregate_bytes.saturating_add(copied);
                rejected += 1;
                if aggregate_bytes >= MAX_SERVER_AGGREGATE_BYTES {
                    break;
                }
                continue;
            }
            FetchOutcome::Unavailable => continue,
        }
        if let Some(value) = verify(file.path()) {
            // `into_temp_path` transfers deletion to the returned handle, so
            // the file survives this function instead of being unlinked when
            // `file` drops.
            return ServerResolve::Found {
                url: url.into(),
                value,
                retained: file.into_temp_path(),
            };
        }
        rejected += 1;
    }
    if rejected == 0 {
        ServerResolve::NotFound
    } else {
        ServerResolve::Mismatched { rejected }
    }
}

fn server_key(identity: &str, symbol_file_name: &Path) -> Vec<String> {
    let name = symbol_file_name.to_string_lossy().into_owned();
    if let Some(build_id) = identity.strip_prefix("elf:") {
        return vec!["buildid".into(), build_id.into(), "debuginfo".into()];
    }
    if let Some(debug_id) = identity.strip_prefix("pdb:") {
        let key = pdb_guid_age_key(debug_id).unwrap_or_else(|| debug_id.replace('-', ""));
        return vec![name.clone(), key, name];
    }
    if let Some(uuid) = identity.strip_prefix("macho:") {
        let mut key = vec![uuid.into()];
        key.extend(
            symbol_file_name
                .components()
                .filter_map(|component| match component {
                    std::path::Component::Normal(segment) => {
                        Some(segment.to_string_lossy().into_owned())
                    }
                    _ => None,
                }),
        );
        return key;
    }
    vec![identity.into(), name]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use tempfile::TempDir;

    fn module(image: &Path) -> ModuleRef {
        ModuleRef {
            name: "app.exe".into(),
            path_hint: Some(image.to_string_lossy().into_owned()),
            debug_id: Some("BUILD-1".into()),
            ..Default::default()
        }
    }

    fn touch(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"symbols").unwrap();
    }

    fn write_manifest_with(
        path: &Path,
        symbol_path: &str,
        debug_id: &str,
        format: SymbolArtifactFormat,
        sha256: Option<String>,
        expected_size: Option<u64>,
    ) {
        let manifest = SymbolManifest {
            schema: MANIFEST_SCHEMA.into(),
            modules: vec![ManifestModule {
                name: Some("app.exe".into()),
                identity: SymbolIdentity::parse(debug_id).unwrap(),
                artifacts: vec![ManifestArtifact {
                    format,
                    storage: ArtifactStorage::RelativePath {
                        path: symbol_path.into(),
                    },
                    sha256,
                    expected_size,
                }],
            }],
        };
        std::fs::write(path, encode_manifest(&manifest)).unwrap();
    }

    fn write_manifest(path: &Path, symbol_path: &str, debug_id: &str) {
        write_manifest_with(
            path,
            symbol_path,
            debug_id,
            SymbolArtifactFormat::ElfDwarf,
            None,
            None,
        );
    }

    fn serve_once(
        status: &str,
        body: Vec<u8>,
        extra_headers: &str,
    ) -> (String, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let status = status.to_string();
        let extra_headers = extra_headers.to_string();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0_u8; 4096];
            let read = stream.read(&mut request).unwrap();
            let request = String::from_utf8_lossy(&request[..read]).into_owned();
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{extra_headers}\r\n",
                body.len()
            )
            .unwrap();
            stream.write_all(&body).unwrap();
            request
        });
        (format!("http://{address}"), handle)
    }

    #[test]
    fn embedded_precedes_adjacent_manifest_and_native() {
        let temp = TempDir::new().unwrap();
        let root = NormalizedPath::from(temp.path());
        let image = root.join("app.exe");
        touch(&image);
        let embedded = root.join("embedded.pdb");
        let manifest_symbols = root.join("manifest.pdb");
        let adjacent = root.join("app.pdb");
        for path in [&embedded, &manifest_symbols, &adjacent] {
            touch(path);
        }
        write_manifest(
            &NormalizedPath::from(format!("{}.kernal-symbols.pb", image.display())),
            "manifest.pdb",
            "elf:abcd",
        );
        let mut input = module(&image);
        input.embedded_symbol_path = Some(embedded.to_string_lossy().into_owned());

        let outcome = resolve_symbols(
            &input,
            &DiscoveryConfig::default(),
            "elf:abcd",
            SymbolArtifactFormat::ElfDwarf,
            Path::new("app.pdb"),
            &[],
            |_| true,
        );
        assert_eq!(
            outcome,
            ResolveOutcome::Found(ResolvedSymbolSource {
                source: DiscoverySource::Embedded,
                path: embedded,
            })
        );
    }

    #[test]
    fn adjacent_manifest_precedes_registration_and_adjacent_native() {
        let temp = TempDir::new().unwrap();
        let root = NormalizedPath::from(temp.path());
        let image = root.join("app.exe");
        touch(&image);
        let manifest_symbols = root.join("manifest.pdb");
        let registered = root.join("registered.pdb");
        let adjacent = root.join("app.pdb");
        for path in [&manifest_symbols, &registered, &adjacent] {
            touch(path);
        }
        write_manifest(
            &NormalizedPath::from(format!("{}.kernal-symbols.pb", image.display())),
            "manifest.pdb",
            "elf:abcd",
        );
        let input = module(&image);
        let config = DiscoveryConfig {
            registered_symbol_paths: vec![registered.to_string_lossy().into_owned()],
            ..Default::default()
        };

        let outcome = resolve_symbols(
            &input,
            &config,
            "elf:abcd",
            SymbolArtifactFormat::ElfDwarf,
            Path::new("app.pdb"),
            &[],
            |_| true,
        );
        assert!(matches!(
            outcome,
            ResolveOutcome::Found(ResolvedSymbolSource {
                source: DiscoverySource::AdjacentManifest,
                ..
            })
        ));
    }

    #[test]
    fn mismatched_manifest_identity_is_refused_not_symbolized() {
        let temp = TempDir::new().unwrap();
        let root = NormalizedPath::from(temp.path());
        let image = root.join("app.exe");
        touch(&image);
        let symbols = root.join("wrong.pdb");
        touch(&symbols);
        write_manifest(
            &NormalizedPath::from(format!("{}.kernal-symbols.pb", image.display())),
            "wrong.pdb",
            "elf:dcba",
        );
        let mut verifier_called = false;
        let outcome = resolve_symbols(
            &module(&image),
            &DiscoveryConfig::default(),
            "elf:abcd",
            SymbolArtifactFormat::ElfDwarf,
            Path::new("app.pdb"),
            &[],
            |_| {
                verifier_called = true;
                true
            },
        );
        assert_eq!(outcome, ResolveOutcome::Mismatched { rejected: 1 });
        assert!(
            !verifier_called,
            "a false manifest claim must be rejected before parsing its candidate"
        );
    }

    #[test]
    fn manifest_guid_spelling_is_normalized_before_exact_selection() {
        let temp = TempDir::new().unwrap();
        let root = NormalizedPath::from(temp.path());
        let image = root.join("app.exe");
        let symbols = root.join("app.pdb");
        touch(&image);
        touch(&symbols);
        write_manifest_with(
            &NormalizedPath::from(format!("{}.kernal-symbols.pb", image.display())),
            "app.pdb",
            "pdb:AABBCCDD-EEFF-0011-2233-445566778899-10",
            SymbolArtifactFormat::Pdb,
            None,
            None,
        );
        assert!(matches!(
            resolve_symbols(
                &module(&image),
                &DiscoveryConfig::default(),
                "pdb:aabbccddeeff00112233445566778899-10",
                SymbolArtifactFormat::Pdb,
                Path::new("app.pdb"),
                &[],
                |_| true
            ),
            ResolveOutcome::Found(_)
        ));
    }

    #[test]
    fn mismatched_manifest_format_is_refused_before_parsing() {
        let temp = TempDir::new().unwrap();
        let root = NormalizedPath::from(temp.path());
        let image = root.join("app.exe");
        let symbols = root.join("wrong-format.pdb");
        touch(&image);
        touch(&symbols);
        write_manifest_with(
            &NormalizedPath::from(format!("{}.kernal-symbols.pb", image.display())),
            "wrong-format.pdb",
            "elf:abcd",
            SymbolArtifactFormat::Pdb,
            None,
            None,
        );

        let mut verifier_called = false;
        assert_eq!(
            resolve_symbols(
                &module(&image),
                &DiscoveryConfig::default(),
                "elf:abcd",
                SymbolArtifactFormat::ElfDwarf,
                Path::new("app.debug"),
                &[],
                |_| {
                    verifier_called = true;
                    true
                }
            ),
            ResolveOutcome::Mismatched { rejected: 1 }
        );
        assert!(!verifier_called);
    }

    #[test]
    fn manifest_integrity_mismatch_is_refused_before_parsing() {
        let temp = TempDir::new().unwrap();
        let root = NormalizedPath::from(temp.path());
        let image = root.join("app.exe");
        let symbols = root.join("symbols.debug");
        touch(&image);
        touch(&symbols);
        write_manifest_with(
            &NormalizedPath::from(format!("{}.kernal-symbols.pb", image.display())),
            "symbols.debug",
            "elf:abcd",
            SymbolArtifactFormat::ElfDwarf,
            Some("00".repeat(32)),
            Some(7),
        );

        let mut verifier_called = false;
        assert_eq!(
            resolve_symbols(
                &module(&image),
                &DiscoveryConfig::default(),
                "elf:abcd",
                SymbolArtifactFormat::ElfDwarf,
                Path::new("app.debug"),
                &[],
                |_| {
                    verifier_called = true;
                    true
                }
            ),
            ResolveOutcome::Mismatched { rejected: 1 }
        );
        assert!(!verifier_called);
    }

    #[test]
    fn a_bad_earlier_candidate_does_not_hide_a_later_exact_build() {
        let temp = TempDir::new().unwrap();
        let root = NormalizedPath::from(temp.path());
        let image = root.join("app.exe");
        touch(&image);
        let wrong = root.join("wrong.pdb");
        let good = root.join("good.pdb");
        std::fs::write(&wrong, b"wrong build").unwrap();
        std::fs::write(&good, b"exact build").unwrap();
        let input = module(&image);
        let config = DiscoveryConfig {
            registered_symbol_paths: vec![
                wrong.to_string_lossy().into_owned(),
                good.to_string_lossy().into_owned(),
            ],
            ..Default::default()
        };

        let outcome = resolve_symbols(
            &input,
            &config,
            "elf:abcd",
            SymbolArtifactFormat::ElfDwarf,
            Path::new("app.pdb"),
            &[],
            |path| std::fs::read(path).is_ok_and(|bytes| bytes == b"exact build"),
        );
        assert_eq!(
            outcome,
            ResolveOutcome::Found(ResolvedSymbolSource {
                source: DiscoverySource::Registration,
                path: good,
            })
        );
    }

    #[test]
    fn verification_uses_a_private_snapshot_but_reports_the_declared_path() {
        let temp = TempDir::new().unwrap();
        let root = NormalizedPath::from(temp.path());
        let image = root.join("app.exe");
        let symbols = root.join("app.debug");
        touch(&image);
        std::fs::write(&symbols, b"immutable symbol bytes").unwrap();
        let config = DiscoveryConfig {
            registered_symbol_paths: vec![symbols.to_string_lossy().into_owned()],
            ..Default::default()
        };
        let mut verified_path = None;

        let outcome = resolve_symbols(
            &module(&image),
            &config,
            "elf:abcd",
            SymbolArtifactFormat::ElfDwarf,
            Path::new("unused.debug"),
            &[],
            |path| {
                verified_path = Some(NormalizedPath::from(path));
                std::fs::read(path).is_ok_and(|bytes| bytes == b"immutable symbol bytes")
            },
        );

        assert_eq!(
            outcome,
            ResolveOutcome::Found(ResolvedSymbolSource {
                source: DiscoverySource::Registration,
                path: symbols.clone(),
            })
        );
        assert_ne!(verified_path.as_deref(), Some(symbols.as_path()));
        assert!(
            verified_path.is_some_and(|path| !path.exists()),
            "the worker-private snapshot should be removed after parsing"
        );
    }

    #[test]
    fn a_bad_manifest_declaration_does_not_dedupe_a_good_registration_path() {
        let temp = TempDir::new().unwrap();
        let root = NormalizedPath::from(temp.path());
        let image = root.join("app.exe");
        let symbols = root.join("shared.debug");
        touch(&image);
        touch(&symbols);
        write_manifest(
            &NormalizedPath::from(format!("{}.kernal-symbols.pb", image.display())),
            "shared.debug",
            "elf:dcba",
        );
        let config = DiscoveryConfig {
            registered_symbol_paths: vec![symbols.to_string_lossy().into_owned()],
            ..Default::default()
        };
        assert_eq!(
            resolve_symbols(
                &module(&image),
                &config,
                "elf:abcd",
                SymbolArtifactFormat::ElfDwarf,
                Path::new("app.debug"),
                &[],
                |_| true
            ),
            ResolveOutcome::Found(ResolvedSymbolSource {
                source: DiscoverySource::Registration,
                path: symbols,
            })
        );
    }

    #[test]
    fn no_symbols_is_distinct_from_identity_rejection() {
        let temp = TempDir::new().unwrap();
        let image = NormalizedPath::from(temp.path()).join("app.exe");
        touch(&image);
        assert_eq!(
            resolve_symbols(
                &module(&image),
                &DiscoveryConfig::default(),
                "elf:abcd",
                SymbolArtifactFormat::ElfDwarf,
                Path::new("app.pdb"),
                &[],
                |_| false
            ),
            ResolveOutcome::NotFound
        );
    }

    #[test]
    fn standard_cache_layouts_are_identity_keyed() {
        assert_eq!(
            cache_candidate(Path::new("/cache"), "elf:abcdef", Path::new("app.debug")),
            NormalizedPath::from("/cache/.build-id/ab/cdef.debug")
        );
        assert_eq!(
            cache_candidate(Path::new("/cache"), "pdb:aabb-10", Path::new("app.pdb")),
            NormalizedPath::from("/cache/app.pdb/AABBa/app.pdb")
        );
        assert_eq!(
            server_key("pdb:aabb-17", Path::new("app.pdb")),
            vec!["app.pdb", "AABB11", "app.pdb"]
        );
        assert!(default_cache_root().ends_with("kernal-api/symbol-cache"));
    }

    #[test]
    fn macho_server_key_preserves_the_dsym_path_segments() {
        assert_eq!(
            server_key(
                "macho:abcdef",
                Path::new("app.dSYM/Contents/Resources/DWARF/app")
            ),
            vec![
                "abcdef",
                "app.dSYM",
                "Contents",
                "Resources",
                "DWARF",
                "app"
            ]
        );
    }

    #[test]
    fn manifest_relative_paths_cannot_escape_the_manifest_directory() {
        let temp = TempDir::new().unwrap();
        let root = NormalizedPath::from(temp.path());
        let image = root.join("app.exe");
        touch(&image);
        let outside = root.parent_normalized().unwrap().join("outside.pdb");
        touch(&outside);
        write_manifest(
            &NormalizedPath::from(format!("{}.kernal-symbols.pb", image.display())),
            "../outside.pdb",
            "elf:abcd",
        );
        let mut verifier_called = false;
        assert_eq!(
            resolve_symbols(
                &module(&image),
                &DiscoveryConfig::default(),
                "elf:abcd",
                SymbolArtifactFormat::ElfDwarf,
                Path::new("app.pdb"),
                &[],
                |_| {
                    verifier_called = true;
                    true
                }
            ),
            ResolveOutcome::NotFound
        );
        assert!(!verifier_called);
    }

    #[cfg(unix)]
    #[test]
    fn manifest_symlinks_cannot_escape_the_manifest_directory() {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new().unwrap();
        let base = NormalizedPath::from(temp.path());
        let root = base.join("root");
        let outside = base.join("outside.debug");
        let image = root.join("app");
        touch(&image);
        touch(&outside);
        symlink(&outside, root.join("escape.debug")).unwrap();
        write_manifest(
            &NormalizedPath::from(format!("{}.kernal-symbols.pb", image.display())),
            "escape.debug",
            "elf:abcd",
        );
        assert_eq!(
            resolve_symbols(
                &module(&image),
                &DiscoveryConfig::default(),
                "elf:abcd",
                SymbolArtifactFormat::ElfDwarf,
                Path::new("app.debug"),
                &[],
                |_| true
            ),
            ResolveOutcome::NotFound
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_drive_relative_manifest_paths_are_refused() {
        let temp = TempDir::new().unwrap();
        let image = NormalizedPath::from(temp.path()).join("app.exe");
        touch(&image);
        write_manifest(
            &NormalizedPath::from(format!("{}.kernal-symbols.pb", image.display())),
            r"C:escape.debug",
            "elf:abcd",
        );
        assert_eq!(
            resolve_symbols(
                &module(&image),
                &DiscoveryConfig::default(),
                "elf:abcd",
                SymbolArtifactFormat::ElfDwarf,
                Path::new("app.debug"),
                &[],
                |_| true
            ),
            ResolveOutcome::NotFound
        );
    }

    #[test]
    fn configured_http_server_uses_the_typed_elf_route_and_bounds_to_a_temp_file() {
        let (base, server) = serve_once("200 OK", b"symbols".to_vec(), "");
        let outcome = resolve_from_servers(
            &[base, "http://127.0.0.1:1/must-not-be-contacted".into()],
            "elf:abcdef",
            Path::new("ignored.debug"),
            |path| std::fs::read(path).ok(),
        );
        let ServerResolve::Found { value, .. } = outcome else {
            panic!("expected a verified server response");
        };
        assert_eq!(value, b"symbols");
        let request = server.join().unwrap();
        assert!(
            request.starts_with("GET /buildid/abcdef/debuginfo HTTP/1.1"),
            "{request}"
        );
    }

    #[test]
    fn a_verified_server_download_survives_the_call_that_fetched_it() {
        // The whole point of retaining it (#818): line programs are read in a
        // later pre-pass, long after `resolve_from_servers` has returned. An
        // earlier revision dropped the `NamedTempFile` on return, so the file
        // was already gone and server-sourced modules silently resolved to
        // names only.
        let (base, server) = serve_once("200 OK", b"symbols".to_vec(), "");
        let outcome =
            resolve_from_servers(&[base], "elf:abcdef", Path::new("ignored.debug"), |path| {
                std::fs::read(path).ok()
            });
        let ServerResolve::Found { retained, .. } = outcome else {
            panic!("expected a verified server response");
        };
        let path = NormalizedPath::new(&retained);
        assert!(
            path.is_file(),
            "the verified download must still exist at {}",
            path.display()
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"symbols");

        // And it is still temporary: dropping the handle removes it, so a
        // long-lived process would not accumulate symbol files.
        drop(retained);
        assert!(!path.exists(), "dropping the handle must remove the file");
        let _ = server.join();
    }

    #[test]
    fn configured_pdb_server_uses_hex_guid_age() {
        let (base, server) = serve_once("200 OK", b"pdb".to_vec(), "");
        assert!(matches!(
            resolve_from_servers(&[base], "pdb:aabbccdd-10", Path::new("app.pdb"), |_| Some(
                ()
            )),
            ServerResolve::Found { .. }
        ));
        let request = server.join().unwrap();
        assert!(
            request.starts_with("GET /app.pdb/AABBCCDDa/app.pdb HTTP/1.1"),
            "{request}"
        );
    }

    #[test]
    fn configured_server_redirects_are_not_followed() {
        let (base, server) = serve_once(
            "302 Found",
            Vec::new(),
            "Location: http://127.0.0.1:1/unapproved\r\n",
        );
        assert!(matches!(
            resolve_from_servers(&[base], "elf:abcdef", Path::new("ignored.debug"), |_| Some(
                ()
            )),
            ServerResolve::NotFound
        ));
        let _ = server.join().unwrap();
    }

    #[test]
    fn capture_identity_rejects_a_replaced_module_image() {
        let temp = TempDir::new().unwrap();
        let image = NormalizedPath::from(temp.path()).join("app.exe");
        std::fs::write(&image, b"loaded build").unwrap();
        let digest = kernal_api::hash::sha256_bytes(b"loaded build").to_hex();
        let mut input = module(&image);
        input.code_id = Some(format!("sha256:{digest}"));
        assert!(captured_image_still_matches(&input));

        std::fs::write(&image, b"replacement build").unwrap();
        assert!(!captured_image_still_matches(&input));
    }

    #[test]
    fn unusable_capture_identity_fails_closed() {
        let temp = TempDir::new().unwrap();
        let image = NormalizedPath::from(temp.path()).join("app.exe");
        touch(&image);
        let mut input = module(&image);
        input.code_id = Some("sha256:unavailable".into());
        assert!(!captured_image_still_matches(&input));
    }

    fn sidecar_archive(members: &[(&str, &[u8])]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for (name, body) in members {
            let mut header = tar::Header::new_gnu();
            header.set_size(body.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, name, *body).unwrap();
        }
        ruzstd::encoding::compress_to_vec(
            builder.into_inner().unwrap().as_slice(),
            ruzstd::encoding::CompressionLevel::Fastest,
        )
    }

    #[test]
    fn release_sidecar_is_fetched_by_asset_name_and_member_is_verified() {
        let archive = sidecar_archive(&[
            ("./README", b"not symbols"),
            ("./kernal-symbolize.debug", b"dwarf"),
        ]);
        let (base, server) = serve_once("200 OK", archive, "");
        let outcome = resolve_from_release(
            &base,
            "kernal-symbolize",
            "1.2.3",
            "x86_64-unknown-linux-gnu",
            Path::new("kernal-symbolize.debug"),
            |path| std::fs::read(path).ok().filter(|bytes| bytes == b"dwarf"),
        );
        let ServerResolve::Found {
            value,
            url,
            retained,
        } = outcome
        else {
            panic!("expected the sidecar member");
        };
        assert_eq!(value, b"dwarf");
        assert!(retained.exists());
        assert!(url.ends_with("#kernal-symbolize.debug"), "{url}");
        let request = server.join().unwrap();
        assert!(
            request.starts_with(
                "GET /v1.2.3/kernal-symbolize-v1.2.3-x86_64-unknown-linux-gnu-symbols.tar.zst HTTP/1.1"
            ),
            "{request}"
        );
    }

    #[test]
    fn release_sidecar_member_that_fails_identity_is_mismatched() {
        let archive = sidecar_archive(&[("./kernal-symbolize.debug", b"other build")]);
        let (base, _server) = serve_once("200 OK", archive, "");
        let outcome = resolve_from_release(
            &base,
            "kernal-symbolize",
            "1.2.3",
            "x86_64-unknown-linux-gnu",
            Path::new("kernal-symbolize.debug"),
            |_| None::<()>,
        );
        assert!(matches!(outcome, ServerResolve::Mismatched { rejected: 1 }));
    }

    #[test]
    fn release_sidecar_without_the_member_or_asset_is_not_found() {
        let archive = sidecar_archive(&[("./other.debug", b"x")]);
        let (base, _server) = serve_once("200 OK", archive, "");
        let missing_member = resolve_from_release(
            &base,
            "kernal-symbolize",
            "1.2.3",
            "x86_64-unknown-linux-gnu",
            Path::new("kernal-symbolize.debug"),
            |_| Some(()),
        );
        assert!(matches!(missing_member, ServerResolve::NotFound));
        let (base, _server) = serve_once("404 Not Found", Vec::new(), "");
        let missing_asset = resolve_from_release(
            &base,
            "kernal-symbolize",
            "1.2.3",
            "x86_64-unknown-linux-gnu",
            Path::new("kernal-symbolize.debug"),
            |_| Some(()),
        );
        assert!(matches!(missing_asset, ServerResolve::NotFound));
    }

    #[test]
    fn only_shipped_binaries_map_to_release_sidecars() {
        assert_eq!(
            release_binary_name(Path::new("kernal-symbolize.debug")),
            Some("kernal-symbolize")
        );
        assert_eq!(
            release_binary_name(Path::new(
                "kernal-symbolize.dSYM/Contents/Resources/DWARF/kernal-symbolize"
            )),
            Some("kernal-symbolize")
        );
        assert_eq!(
            release_binary_name(Path::new("kernal_symbolize.pdb")),
            Some("kernal-symbolize")
        );
        // A user's own module never leaks its name to GitHub.
        assert_eq!(release_binary_name(Path::new("app.debug")), None);
        assert_eq!(release_symbols_origin(Some("off")), None);
        assert_eq!(release_symbols_origin(Some("ftp://x")), None);
        assert_eq!(
            release_symbols_origin(Some("http://127.0.0.1:9")).as_deref(),
            Some("http://127.0.0.1:9")
        );
        assert_eq!(
            release_symbols_origin(None).as_deref(),
            Some(RELEASE_SYMBOLS_ORIGIN)
        );
        assert_eq!(
            release_symbols_asset_name("conpty-sidecar", "0.1.42", "x86_64-pc-windows-msvc"),
            "conpty-sidecar-v0.1.42-x86_64-pc-windows-msvc-symbols.tar.zst"
        );
    }

    #[test]
    fn configured_servers_are_off_when_no_admin_origins_are_supplied() {
        assert!(matches!(
            resolve_from_servers(&[], "elf:abcdef", Path::new("ignored.debug"), |_| Some(())),
            ServerResolve::NotFound
        ));
    }
}
