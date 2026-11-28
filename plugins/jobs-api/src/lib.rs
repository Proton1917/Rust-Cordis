#![forbid(unsafe_code)]
//! `cordis.jobs@1.0` 契约：提交-轮询-取消长任务队列，避免长耗时任务触及 UP/1 30 秒调用时限。

use cordis_sdk::Result;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobSpec {
    pub kind: String,
    pub payload_json: String,
    #[serde(default)]
    pub max_retries: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobInfo {
    pub id: String,
    pub caller: String,
    pub kind: String,
    pub state: String,
    pub attempt: u32,
    #[serde(default)]
    pub result_json: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
}

#[cordis_sdk::interface(name = "cordis.jobs", version = "1.0")]
pub trait Jobs: Send + Sync {
    fn submit(&self, spec: JobSpec) -> Result<String>;
    fn status(&self, id: &str) -> Result<Option<JobInfo>>;
    fn cancel(&self, id: &str) -> Result<bool>;
    fn list(&self) -> Result<Vec<JobInfo>>;
}
