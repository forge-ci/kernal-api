//! Shared serialization, data formats, semantic versions, and URL types.

#![allow(unknown_lints)]
#![allow(
    kernal_api_boundary,
    reason = "serialization and format interoperability is the purpose of this opt-in module"
)]

#[cfg(feature = "codec-prost")]
pub use prost;

#[cfg(feature = "codec-semver")]
pub use semver;

#[cfg(feature = "codec-serde")]
pub use serde;

#[cfg(feature = "codec-serde-json")]
pub use serde_json;

#[cfg(feature = "codec-toml")]
pub use toml;

#[cfg(feature = "codec-toml-edit")]
pub use toml_edit;

#[cfg(feature = "codec-url")]
pub use url;
