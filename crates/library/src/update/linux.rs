use semver::Version;
use serde_json::Value;

use super::{Product, Release, Result};

/// Releases for Linux are installed by hand, so there is never one of these.
#[derive(Clone, Debug, PartialEq)]
pub enum Package {}

pub enum Ready {}

pub(super) fn package(_: &Value, _: &str, _: &Version, _: &Product) -> Option<Package> {
    None
}

pub(super) fn can_install(_: &Product) -> bool {
    false
}

pub fn prepare(_: &Product, _: Release) -> Result<Ready> {
    Err("Open the GitHub release to update manually.".into())
}

impl Ready {
    pub fn install(self) -> Result<()> {
        match self {}
    }
}
