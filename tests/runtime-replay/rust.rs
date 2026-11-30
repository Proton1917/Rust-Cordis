use cordis::{AsyncKind, ComponentDef, Context, Error, Event, Inject, Result, Spawn};
use cordis_testkit::TestExecutor;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io,
    sync::{Arc, Mutex},
};
use tokio::sync::oneshot;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Step {
    Mount,
    Start { id: String, file: String },
    Replace,
    Reply { id: String, outcome: Outcome },
    Probe,
    Unmount,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Ok(String),
    Error(String),
}

#[derive(Default)]
struct Files {
    pending: Mutex<BTreeMap<String, oneshot::Sender<Result<String>>>>,
    events: Mutex<Vec<Value>>,
    epoch_events: Mutex<Vec<Value>>,
}

impl Files {
    fn record(&self, event: Value) {
        self.events.lock().unwrap().push(event);
    }

    async fn read(&self, owner: &str, id: &str, file: &str) -> Result<String> {
        self.record(json!(["request", owner, id, "read", file]));
        let (send, receive) = oneshot::channel();
        let previous = self.pending.lock().unwrap().insert(id.to_owned(), send);
        assert!(previous.is_none(), "重复的工具请求 {id}");
        receive.await.expect("工具应答通道提前关闭")
    }
}

struct ToolCall;
impl Event for ToolCall {
    const NAME: &'static str = "tool-call";
    type Args = (String, String);
    type Output = String;
    type Kind = AsyncKind;
}

fn reader(owner: &'static str) -> ComponentDef {
    ComponentDef::new(
        owner,
        Inject::new().with_named("files"),
        move |ctx, ()| async move {
            let files = ctx.get_named("files")?.downcast::<Files>().unwrap();
            let observed = files.clone();
            ctx.on_named("probe", move |_| {
                observed.record(json!(["listener", owner]));
                Ok(None)
            })?;
            let view = ctx.for_epoch(Arc::new(ctx.fiber().epoch()));
            let service = files.clone();
            ctx.on_async::<ToolCall>(
                move |(id, file)| {
                    let files = service.clone();
                    let view = view.clone();
                    Box::pin(async move {
                        let result = files.read(owner, &id, &file).await;
                        files.record(json!(["handled", owner, id]));
                        // 回调沿发起调用时捕获的视图登记监听器，随后由外部事件观察其寿命。
                        let observed = files.clone();
                        let registration = view.on_named("completion-probe", move |_| {
                            observed
                                .epoch_events
                                .lock()
                                .unwrap()
                                .push(json!(["heard", owner]));
                            Ok(None)
                        });
                        let outcome = match registration {
                            Ok(_) => json!(["admitted", owner]),
                            Err(error) => json!(["rejected", owner, error.message.as_ref()]),
                        };
                        files.epoch_events.lock().unwrap().push(outcome);
                        result.map(Some)
                    })
                },
                Default::default(),
            )?;
            let cleaned = files.clone();
            ctx.effect("reader", move |scope| {
                scope.defer(move || {
                    cleaned.record(json!(["clean", owner]));
                    Ok(())
                })
            })?;
            files.record(json!(["active", owner]));
            Ok(())
        },
    )
}

fn main() {
    let steps: Vec<Step> = serde_json::from_reader(io::stdin().lock()).unwrap();
    let host = TestExecutor::new();
    let root = Context::new(host.clone());
    let files = Arc::new(Files::default());
    let _provider = root.provide_named("files", files.clone()).unwrap();
    let old = reader("old");
    let new = reader("new");
    let mut fiber = None;
    for step in steps {
        match step {
            Step::Mount => {
                let mounted = root.mount_with(&old, ()).unwrap();
                host.finish(mounted.settled()).unwrap();
                fiber = Some(mounted);
            }
            Step::Start { id, file } => {
                let call = root.serial::<ToolCall>((id.clone(), file));
                let observed = files.clone();
                host.spawn(Box::pin(async move {
                    let outcome = match call.await {
                        Ok(value) => json!({"ok": value}),
                        Err(error) => json!({"error": error.message.as_ref()}),
                    };
                    observed.record(json!(["caller", id, outcome]));
                }));
            }
            Step::Replace => {
                root.registry().replace(&old, &new);
                host.finish(fiber.as_ref().unwrap().settled()).unwrap();
            }
            Step::Reply { id, outcome } => {
                let sender = files
                    .pending
                    .lock()
                    .unwrap()
                    .remove(&id)
                    .expect("缺少对应的工具调用");
                let result = match outcome {
                    Outcome::Ok(value) => Ok(value),
                    Outcome::Error(code) => Err(Error::new(code)),
                };
                sender.send(result).expect("工具调用已提前结束");
            }
            Step::Probe => {
                let args: cordis::AnyArc = Arc::new(());
                root.emit_named("probe", &args).unwrap();
                root.emit_named("completion-probe", &args).unwrap();
            }
            Step::Unmount => host.finish(fiber.take().unwrap().dispose()).unwrap(),
        }
        host.run_until_stalled();
        let checkpoint = json!({
            "shared": std::mem::take(&mut *files.events.lock().unwrap()),
            "epoch": std::mem::take(&mut *files.epoch_events.lock().unwrap()),
        });
        println!("{checkpoint}");
    }
    host.finish(root.fiber().dispose()).unwrap();
}
