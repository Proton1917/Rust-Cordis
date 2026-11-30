#![forbid(unsafe_code)]
//! E4：`cordis.jobs@1.0` 长任务队列参考插件。
//!
//! 职责边界：
//! - 消除长耗时任务触及 UP/1 30 秒调用超时问题：`submit` 立即返回 `job_id`，后台任务由
//!   `Context::spawn` 效应托管并在组件卸载或热替换时优雅退出；
//! - 按核心提供的 `caller(metadata)` 强隔离各调用方作业，禁止越权查询或取消他人作业；
//! - 通过 `jobs.state@1` 支持跨热替换状态继承。

use cordis_sdk::{Caller, caller as parse_caller, prelude::*};
use jobs_api::{JobInfo, JobSpec, Jobs};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::Mutex,
    time::Duration,
};

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// 后台工作循环轮询间隔（毫秒）。
    pub poll_interval_ms: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            poll_interval_ms: 25,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct JobsSnapshot {
    jobs: BTreeMap<String, StoredJob>,
    queue: VecDeque<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredJob {
    info: JobInfo,
    payload_json: String,
    max_retries: u32,
}

struct JobsStore {
    state: Mutex<JobsSnapshot>,
    // 检查点等待已领取的作业发布结果；状态查询和取消仍使用状态锁。
    execution: Mutex<()>,
    frozen: Frozen,
}

impl JobsStore {
    fn restore(mut state: JobsSnapshot) -> Self {
        // 旧版检查点可能记录已出队且执行结果未知的作业。
        for job in state
            .jobs
            .values_mut()
            .filter(|job| job.info.state == "running")
        {
            job.info.state = "failed".into();
            job.info.error = Some("原执行已中断，检查点缺少作业结果".into());
        }
        Self {
            state: Mutex::new(state),
            execution: Mutex::new(()),
            frozen: Frozen::new(),
        }
    }

    fn checkpoint(&self) -> JobsSnapshot {
        let _execution = self.execution.lock().unwrap();
        self.state.lock().unwrap().clone()
    }

    fn run_next(&self) -> bool {
        let _execution = self.execution.lock().unwrap();
        let Some((id, kind, payload)) = self.process_next() else {
            return false;
        };
        self.finish_job(&id, execute_builtin_job(&kind, &payload));
        true
    }

    fn submit_for(&self, caller: &str, spec: JobSpec) -> Result<String> {
        if spec.kind.trim().is_empty() {
            return Err(Error::new(2, "job kind 不能为空"));
        }
        let mut guard = self.state.lock().unwrap();
        self.frozen.check()?;
        let id = uuid::Uuid::new_v4().to_string();
        guard.jobs.insert(
            id.clone(),
            StoredJob {
                info: JobInfo {
                    id: id.clone(),
                    caller: caller.to_owned(),
                    kind: spec.kind,
                    state: "queued".into(),
                    attempt: 0,
                    result_json: None,
                    error: None,
                },
                payload_json: spec.payload_json,
                max_retries: spec.max_retries,
            },
        );
        guard.queue.push_back(id.clone());
        Ok(id)
    }

    fn status_for(&self, caller: &str, id: &str) -> Result<Option<JobInfo>> {
        let guard = self.state.lock().unwrap();
        Ok(guard
            .jobs
            .get(id)
            .filter(|job| job.info.caller == caller)
            .map(|job| job.info.clone()))
    }

    fn cancel_for(&self, caller: &str, id: &str) -> Result<bool> {
        let mut guard = self.state.lock().unwrap();
        self.frozen.check()?;
        let Some(job) = guard.jobs.get_mut(id) else {
            return Ok(false);
        };
        if job.info.caller != caller {
            return Err(Error::new(9, "禁止取消其他调用方的作业"));
        }
        if matches!(job.info.state.as_str(), "queued" | "running") {
            job.info.state = "cancelled".into();
            guard.queue.retain(|queued| queued != id);
            return Ok(true);
        }
        Ok(false)
    }

    fn list_for(&self, caller: &str) -> Result<Vec<JobInfo>> {
        let guard = self.state.lock().unwrap();
        Ok(guard
            .jobs
            .values()
            .filter(|job| job.info.caller == caller)
            .map(|job| job.info.clone())
            .collect())
    }

    fn process_next(&self) -> Option<(String, String, String)> {
        let mut guard = self.state.lock().unwrap();
        if self.frozen.check().is_err() {
            return None;
        }
        while let Some(id) = guard.queue.pop_front() {
            if let Some(job) = guard.jobs.get_mut(&id) {
                if job.info.state != "queued" {
                    continue;
                }
                job.info.state = "running".into();
                job.info.attempt = job.info.attempt.saturating_add(1);
                return Some((id, job.info.kind.clone(), job.payload_json.clone()));
            }
        }
        None
    }

    fn finish_job(&self, id: &str, result: std::result::Result<String, JobError>) {
        let mut guard = self.state.lock().unwrap();
        if let Some(job) = guard.jobs.get_mut(id) {
            if job.info.state == "cancelled" {
                return;
            }
            match result {
                Ok(output) => {
                    job.info.state = "succeeded".into();
                    job.info.result_json = Some(output);
                    job.info.error = None;
                }
                Err(problem) => {
                    let retry = matches!(problem, JobError::Execution(_))
                        && job.info.attempt <= job.max_retries
                        && job.info.attempt < u32::MAX;
                    let (JobError::Input(message) | JobError::Execution(message)) = problem;
                    job.info.error = Some(message);
                    if retry {
                        job.info.state = "queued".into();
                        guard.queue.push_back(id.to_owned());
                    } else {
                        job.info.state = "failed".into();
                    }
                }
            }
        }
    }
}

enum JobError {
    Input(String),
    Execution(String),
}

fn execute_builtin_job(kind: &str, payload_json: &str) -> std::result::Result<String, JobError> {
    let payload: serde_json::Value = serde_json::from_str(payload_json)
        .map_err(|e| JobError::Input(format!("无效 payload_json：{e}")))?;
    match kind {
        "echo" => Ok(serde_json::json!({ "kind": "echo", "payload": payload }).to_string()),
        "word-count" => {
            let text = payload
                .get("text")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| JobError::Input("word-count 需要字符串字段 text".into()))?;
            let words = text.split_whitespace().count();
            Ok(serde_json::json!({ "words": words, "chars": text.chars().count() }).to_string())
        }
        "fail" => Err(JobError::Execution("simulated job failure".into())),
        other => Err(JobError::Input(format!("未知作业类型：{other}"))),
    }
}

struct ScopedJobs {
    store: Arc<JobsStore>,
    caller: Option<String>,
}

impl ScopedJobs {
    fn require_caller(&self) -> Result<&str> {
        self.caller
            .as_deref()
            .ok_or_else(|| Error::new(9, "cordis.jobs@1.0 需要核心验证的调用方身份"))
    }
}

#[cordis_sdk::interface]
impl Jobs for ScopedJobs {
    fn submit(&self, spec: JobSpec) -> Result<String> {
        self.store.submit_for(self.require_caller()?, spec)
    }

    fn status(&self, id: &str) -> Result<Option<JobInfo>> {
        self.store.status_for(self.require_caller()?, id)
    }

    fn cancel(&self, id: &str) -> Result<bool> {
        self.store.cancel_for(self.require_caller()?, id)
    }

    fn list(&self) -> Result<Vec<JobInfo>> {
        self.store.list_for(self.require_caller()?)
    }
}

fn caller_id(meta: &cordis_sdk::CborValue) -> Option<String> {
    match parse_caller(meta) {
        Ok(Some(Caller::Instance(name))) => Some(format!("instance:{name}")),
        Ok(Some(Caller::PageOf(page_of))) => Some(format!("page:{page_of}")),
        _ => None,
    }
}

pub struct JobsComponent;

impl Component for JobsComponent {
    const NAME: &'static str = "jobs";
    type Config = Config;

    fn provides() -> Provides {
        Provides::new().with::<dyn Jobs>()
    }

    fn state() -> StateSchema {
        StateSchema::new("jobs.state", 1, 1)
    }

    fn resolve(config: &Config) -> Result<()> {
        if config.poll_interval_ms == 0 {
            return Err(Error::new(2, "poll_interval_ms 需要正整数"));
        }
        Ok(())
    }

    async fn apply(ctx: Context, config: Config) -> Result<()> {
        let snapshot = match ctx.inherited_state()? {
            Some(blob) if blob.schema() == "jobs.state" && blob.version() == 1 => {
                blob.decode::<JobsSnapshot>()?
            }
            Some(_) => return Err(Error::new(2, "jobs 需要 jobs.state 版本 1")),
            None => JobsSnapshot::default(),
        };
        let store = Arc::new(JobsStore::restore(snapshot));
        ctx.export_state_with("jobs.state", 1, store.frozen.clone(), {
            let store = store.clone();
            move || Ok(store.checkpoint())
        })?;

        let worker_store = store.clone();
        let worker_ctx = ctx.clone();
        let interval = Duration::from_millis(config.poll_interval_ms);
        ctx.spawn(async move {
            loop {
                if !worker_store.run_next() && worker_ctx.sleep(interval).await.is_err() {
                    break;
                }
            }
            Ok(())
        })?;

        let base: Arc<dyn Jobs> = Arc::new(ScopedJobs {
            store: store.clone(),
            caller: None,
        });
        ctx.provide_scoped::<dyn Jobs>(Scoped::new(base, move |meta: cordis_sdk::CborValue| {
            Ok(Arc::new(ScopedJobs {
                store: store.clone(),
                caller: caller_id(&meta),
            }) as Arc<dyn Jobs>)
        }))
    }
}

cordis_sdk::export_plugin!(
    name = "jobs",
    tokio = false,
    version = env!("CARGO_PKG_VERSION"),
    components = [JobsComponent]
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejected_work_has_an_error_instead_of_a_result() {
        let store = JobsStore::restore(JobsSnapshot::default());
        for (kind, payload, diagnostic) in [
            ("word-cout", r#"{"text":"hello"}"#, "word-cout"),
            ("word-count", r#"{"message":"hello"}"#, "text"),
        ] {
            let id = store
                .submit_for(
                    "instance:alpha",
                    JobSpec {
                        kind: kind.into(),
                        payload_json: payload.into(),
                        max_retries: 2,
                    },
                )
                .unwrap();
            assert!(store.run_next());
            let job = store.status_for("instance:alpha", &id).unwrap().unwrap();
            assert_eq!(job.state, "failed");
            assert!(job.result_json.is_none());
            assert!(job.error.unwrap().contains(diagnostic));
        }
    }

    #[test]
    fn jobs_isolate_callers_and_process_word_count() {
        let store = JobsStore::restore(JobsSnapshot::default());
        let id = store
            .submit_for(
                "instance:alpha",
                JobSpec {
                    kind: "word-count".into(),
                    payload_json: r#"{"text":"rust cordis ecosystem"}"#.into(),
                    max_retries: 0,
                },
            )
            .unwrap();
        assert!(store.status_for("instance:beta", &id).unwrap().is_none());
        assert!(store.cancel_for("instance:beta", &id).is_err());

        let (qid, kind, payload) = store.process_next().unwrap();
        assert_eq!(qid, id);
        let legacy = JobsStore::restore(store.state.lock().unwrap().clone());
        assert_eq!(
            legacy
                .status_for("instance:alpha", &id)
                .unwrap()
                .unwrap()
                .state,
            "failed"
        );
        assert!(!legacy.run_next());
        let out = execute_builtin_job(&kind, &payload);
        store.finish_job(&qid, out);
        let done = store.status_for("instance:alpha", &id).unwrap().unwrap();
        assert_eq!(done.state, "succeeded");
        assert!(done.result_json.unwrap().contains("\"words\":3"));
    }
}
