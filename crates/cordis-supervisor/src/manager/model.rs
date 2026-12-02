//! DOC-15 CP-4、CP-6：监管配置、部署记录、失败报告与接口版本的边界表示。

use crate::PeerOptions;
use cordis_up::{Value, payload};
use serde::{Deserialize, Serialize};
use std::{path::PathBuf, time::Duration};

#[derive(Clone)]
pub struct GroupSpec<C = Vec<String>> {
    pub name: String,
    pub command: C,
    pub directory: PathBuf,
    pub peer: PeerOptions,
    pub restart: RestartPolicy,
}

#[derive(Clone)]
pub enum GroupProgram {
    Process(Vec<String>),
    Embedded(cordis_host::host::HostOptions),
}

pub type GroupLaunch = GroupSpec<GroupProgram>;

impl From<GroupSpec> for GroupLaunch {
    fn from(spec: GroupSpec) -> Self {
        Self {
            name: spec.name,
            command: GroupProgram::Process(spec.command),
            directory: spec.directory,
            peer: spec.peer,
            restart: spec.restart,
        }
    }
}

#[derive(Clone, Debug)]
pub struct RestartPolicy {
    pub max: u32,
    pub backoff: Duration,
}
impl Default for RestartPolicy {
    fn default() -> Self {
        Self {
            max: 5,
            backoff: Duration::from_millis(500),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ManagerOptions {
    pub operation_queue_capacity: usize,
    pub max_exports: usize,
    pub max_registrations_per_context: usize,
    pub max_retained_metadata_bytes: usize,
    pub handshake_timeout: Duration,
    pub apply_timeout: Duration,
    pub cleanup_timeout: Duration,
    pub export_timeout: Duration,
    pub invoke_timeout: Duration,
    pub swap_timeout: Duration,
    pub confirm: Duration,
    pub retired_image_limit: u64,
    pub retired_image_basis: RetiredImageBasis,
}

/// Select the resource fact used for native group recovery.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum RetiredImageBasis {
    #[default]
    Cumulative,
    OpenHandles,
    MappedImages,
}

impl RetiredImageBasis {
    pub(super) fn pressure(
        self,
        cumulative: u64,
        measured: Option<&payload::LibraryRetirement>,
    ) -> u64 {
        match (self, measured) {
            (Self::OpenHandles, Some(measured)) => measured.open_retired_handles,
            (Self::MappedImages, Some(measured)) => {
                measured.mapped_retired_images.unwrap_or(cumulative)
            }
            _ => cumulative,
        }
    }
}

impl Default for ManagerOptions {
    fn default() -> Self {
        Self {
            operation_queue_capacity: 64,
            max_exports: 65_536,
            max_registrations_per_context: 65_536,
            max_retained_metadata_bytes: 64 * 1024 * 1024,
            handshake_timeout: Duration::from_secs(10),
            apply_timeout: Duration::from_secs(30),
            cleanup_timeout: Duration::from_secs(10),
            export_timeout: Duration::from_secs(5),
            invoke_timeout: Duration::from_secs(30),
            swap_timeout: Duration::from_secs(30),
            confirm: Duration::from_secs(10),
            retired_image_limit: 20,
            retired_image_basis: RetiredImageBasis::Cumulative,
        }
    }
}

#[derive(Clone, Debug)]
pub struct InstanceSpec {
    pub name: String,
    pub group: String,
    pub plugin: String,
    pub component: String,
    pub config: Value,
}

#[derive(Clone, Debug, Serialize)]
pub struct Failure {
    pub code: u32,
    pub message: String,
}
impl From<&cordis_up::WireError> for Failure {
    fn from(value: &cordis_up::WireError) -> Self {
        Self {
            code: value.code,
            message: super::metadata::clipped(&value.message),
        }
    }
}

pub use cordis_types::{LogOrigin, LogRecord};
pub type LogSink = std::sync::Arc<dyn Fn(LogRecord) + Send + Sync>;
pub type GroupSnapshot = cordis_types::GroupInfo<payload::Plugin, Failure>;
pub type InstanceSnapshot = cordis_types::InstanceInfo<Failure>;
pub type ReplaceReport = cordis_types::GroupReplaceReport<Failure>;
pub type Snapshot = cordis_types::ProcessSnapshot<payload::Plugin, Failure>;

#[cfg(test)]
mod retirement_tests {
    use super::*;

    #[test]
    fn retirement_basis_preserves_legacy_default_and_fallback() {
        let metrics = payload::LibraryRetirement {
            retired_total: 21,
            closed_total: 20,
            open_retired_handles: 1,
            mapped_retired_images: Some(2),
            ..Default::default()
        };
        assert_eq!(
            ManagerOptions::default().retired_image_basis,
            RetiredImageBasis::Cumulative
        );
        assert_eq!(
            RetiredImageBasis::Cumulative.pressure(21, Some(&metrics)),
            21
        );
        assert_eq!(
            RetiredImageBasis::OpenHandles.pressure(21, Some(&metrics)),
            1
        );
        assert_eq!(
            RetiredImageBasis::MappedImages.pressure(21, Some(&metrics)),
            2
        );
        assert_eq!(RetiredImageBasis::OpenHandles.pressure(21, None), 21);
        let unavailable = payload::LibraryRetirement {
            mapped_retired_images: None,
            ..metrics
        };
        assert_eq!(
            RetiredImageBasis::MappedImages.pressure(21, Some(&unavailable)),
            21
        );
        let legacy = Value::Map(vec![
            ("libraries".into(), Value::Array(Vec::new())),
            ("retired_images".into(), 21u64.into()),
        ]);
        let decoded: payload::LibraryStatus = legacy.deserialized().unwrap();
        assert!(decoded.retirement.is_none());
    }
}
