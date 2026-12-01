//! DOC-16 §11、ADR-0041：转发连接授权、独立逻辑连接和有界二进制消息桥接。
#![forbid(unsafe_code)]

pub use cordis_up::payload::{ChannelClose as Close, ChannelFrame as Frame, ChannelOpen as Open};
use cordis_up::{
    Value, WireError,
    rpc::{Connection, ConnectionOptions, Handler, HandlerFuture, Outgoing, Payload},
};
use parking_lot::Mutex;
use std::{collections::HashMap, sync::Arc};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::mpsc,
};

type Result<T> = std::result::Result<T, WireError>;

#[derive(Clone, Debug)]
/// CP-2、CP-3：通道继承 UP/1 预算，每个转发方单独限制页面数量。
pub struct Options {
    pub connection: ConnectionOptions,
    pub max_channels: usize,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            connection: ConnectionOptions::default(),
            max_channels: 64,
        }
    }
}

struct Entry {
    connection: Connection,
    input: mpsc::Sender<Vec<u8>>,
}
struct Forwarder {
    last: u64,
    channels: HashMap<u64, Entry>,
}

#[derive(Clone)]
/// DOC-15 §11.3：只有运行时按配置授权的物理连接可以创建页面连接。
pub struct Channels {
    options: Options,
    forwarders: Arc<Mutex<HashMap<u64, Forwarder>>>,
}

impl Channels {
    pub fn new(options: Options) -> Result<Self> {
        if options.max_channels == 0 {
            return Err(WireError::new(2, "通道数量上限需要正整数"));
        }
        Ok(Self {
            options,
            forwarders: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    /// ADR-0041：配置来源由运行时验证，授权按真实物理连接编号保存。
    pub fn authorize(&self, connection: u64) {
        self.forwarders
            .lock()
            .entry(connection)
            .or_insert_with(|| Forwarder {
                last: 0,
                channels: HashMap::new(),
            });
    }

    /// DOC-16 §11：登记唯一页面编号并接入完整 UP/1；握手交由现有监管器执行。
    pub fn open(
        &self,
        parent: Connection,
        request: &Open,
        id: u64,
        handler: Arc<dyn Handler>,
    ) -> Result<Connection> {
        let mut forwarders = self.forwarders.lock();
        let forwarder = forwarders
            .get_mut(&parent.id())
            .ok_or_else(|| WireError::new(9, "当前连接缺少转发授权"))?;
        if request.channel == 0 || request.channel <= forwarder.last {
            return Err(WireError::new(2, "通道编号需要单调递增"));
        }
        if forwarder.channels.len() >= self.options.max_channels {
            return Err(WireError::new(8, "转发方页面数量超过上限"));
        }
        let options = self.options.connection.clone();
        let (core, bridge) = tokio::io::duplex(options.limits.max_frame + 4);
        let (read, write) = tokio::io::split(core);
        let connection =
            Connection::attach(id, read, write, options.clone(), Arc::new(Logical(handler)))?;
        let (input, received) = mpsc::channel(options.queue_capacity);
        forwarder.last = request.channel;
        forwarder.channels.insert(
            request.channel,
            Entry {
                connection: connection.clone(),
                input,
            },
        );
        drop(forwarders);
        let channels = self.clone();
        let logical = connection.clone();
        let channel = request.channel;
        tokio::spawn(async move {
            channels
                .bridge(parent, channel, logical, bridge, received)
                .await;
        });
        Ok(connection)
    }

    /// CP-2、CP-3：浏览器帧进入该页面独有的有界队列，错误只结束目标页面。
    pub fn frame(&self, parent: u64, request: Frame) -> Result<()> {
        let forwarders = self.forwarders.lock();
        let forwarder = forwarders
            .get(&parent)
            .ok_or_else(|| WireError::new(9, "当前连接缺少转发授权"))?;
        let Some(entry) = forwarder.channels.get(&request.channel) else {
            return if request.channel <= forwarder.last {
                Ok(())
            } else {
                Err(WireError::new(4, "页面通道编号缺席"))
            };
        };
        let Value::Bytes(bytes) = request.frame else {
            entry.connection.terminate("通道帧需要 CBOR 字节串");
            return Ok(());
        };
        if bytes.len() > self.options.connection.limits.max_frame {
            entry.connection.terminate("页面帧超过长度上限");
        } else if let Err(problem) = entry.input.try_send(bytes) {
            entry
                .connection
                .terminate(&format!("页面入站队列结束或耗尽：{problem}"));
        }
        Ok(())
    }

    /// DOC-16 §11：关闭单个页面，其他页面和转发方继续运行。
    pub fn close(&self, parent: u64, request: Close) -> Result<()> {
        let mut forwarders = self.forwarders.lock();
        let forwarder = forwarders
            .get_mut(&parent)
            .ok_or_else(|| WireError::new(9, "当前连接缺少转发授权"))?;
        if let Some(entry) = forwarder.channels.remove(&request.channel) {
            entry.connection.terminate(&request.reason);
        }
        Ok(())
    }

    /// DOC-15 AU-15：转发方结束时撤销授权并结束它拥有的全部逻辑连接。
    pub fn revoke(&self, parent: u64, reason: &str) {
        if let Some(forwarder) = self.forwarders.lock().remove(&parent) {
            for entry in forwarder.channels.into_values() {
                entry.connection.terminate(reason);
            }
        }
    }

    /// DOC-16 §11：两向桥接与关闭信号共用生命周期，结束后释放页面队列。
    async fn bridge(
        &self,
        parent: Connection,
        channel: u64,
        logical: Connection,
        stream: tokio::io::DuplexStream,
        input: mpsc::Receiver<Vec<u8>>,
    ) {
        let (read, write) = tokio::io::split(stream);
        let outbound = relay_output(
            read,
            parent.clone(),
            channel,
            self.options.connection.limits.max_frame,
        );
        let inbound = relay_input(write, input);
        let reason = tokio::select! {
            reason = logical.closed() => reason,
            reason = parent.closed() => format!("转发方连接结束：{reason}"),
            result = inbound => result.err().map_or_else(|| "页面输入结束".into(), |problem| problem.to_string()),
            result = outbound => result.err().map_or_else(|| "页面输出结束".into(), |problem| problem.to_string()),
        };
        logical.terminate(&reason);
        if !parent.is_alive() {
            self.revoke(parent.id(), "转发方连接结束");
        }
        if let Some(forwarder) = self.forwarders.lock().get_mut(&parent.id()) {
            forwarder.channels.remove(&channel);
        }
        if parent.is_alive() {
            let result = async {
                let value = Value::serialized(&Close { channel, reason })
                    .map_err(|problem| WireError::new(2, problem.to_string()))?;
                parent.notify("channel_close", value).await
            }
            .await;
            if let Err(problem) = result {
                parent.terminate(&problem.to_string());
            }
        }
    }
}

/// DOC-16 §2：固定四字节长度头复用现有连接解码，转发层保留原始 CBOR 字节。
async fn relay_input(
    mut write: tokio::io::WriteHalf<tokio::io::DuplexStream>,
    mut input: mpsc::Receiver<Vec<u8>>,
) -> std::io::Result<()> {
    while let Some(frame) = input.recv().await {
        write.write_u32(frame.len() as u32).await?;
        write.write_all(&frame).await?;
    }
    write.shutdown().await
}

/// DOC-16 §11：核心输出转换为外层 channel_frame，外层预算由物理 Connection 检查。
async fn relay_output(
    mut read: tokio::io::ReadHalf<tokio::io::DuplexStream>,
    parent: Connection,
    channel: u64,
    max_frame: usize,
) -> Result<()> {
    loop {
        let length =
            read.read_u32()
                .await
                .map_err(|problem| WireError::new(4, problem.to_string()))? as usize;
        if length > max_frame {
            return Err(WireError::new(8, "页面输出帧超过长度上限"));
        }
        let mut frame = vec![0; length];
        read.read_exact(&mut frame)
            .await
            .map_err(|problem| WireError::new(4, problem.to_string()))?;
        let value = Value::serialized(&Frame {
            channel,
            frame: Value::Bytes(frame),
        })
        .map_err(|problem| WireError::new(2, problem.to_string()))?;
        parent.notify("channel_frame", value).await?;
    }
}

struct Logical(Arc<dyn Handler>);
impl Handler for Logical {
    fn immediate_notification(&self, method: &str) -> bool {
        self.0.immediate_notification(method)
    }
    /// CP-8：页面连接承载普通宿主方法，转发控制由外层连接管理。
    fn request(
        &self,
        peer: Connection,
        method: String,
        params: Payload,
    ) -> HandlerFuture<'_, Result<Outgoing>> {
        if method.starts_with("channel_") {
            peer.terminate("页面连接出现嵌套转发请求");
            return Box::pin(async { Err(WireError::new(9, "页面连接缺少转发权限")) });
        }
        self.0.request(peer, method, params)
    }
    fn notify(
        &self,
        peer: Connection,
        method: String,
        params: Payload,
    ) -> HandlerFuture<'_, Result<()>> {
        if method.starts_with("channel_") {
            peer.terminate("页面连接出现嵌套转发通知");
            return Box::pin(async { Err(WireError::new(9, "页面连接缺少转发权限")) });
        }
        self.0.notify(peer, method, params)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cordis_up::{Limits, Message, decode, encode};
    use std::time::Duration;
    use tokio::time::timeout;

    struct RecordingHandler {
        events: mpsc::UnboundedSender<(String, Value)>,
    }

    impl Handler for RecordingHandler {
        fn request(
            &self,
            _peer: Connection,
            method: String,
            params: Payload,
        ) -> HandlerFuture<'_, Result<Outgoing>> {
            let value = params.value().clone();
            let _ = self.events.send((format!("req:{method}"), value.clone()));
            Box::pin(async move {
                Ok(Outgoing::new(Value::Map(vec![
                    (Value::Text("echo_method".into()), Value::Text(method)),
                    (Value::Text("echo_params".into()), value),
                ])))
            })
        }

        fn notify(
            &self,
            _peer: Connection,
            method: String,
            params: Payload,
        ) -> HandlerFuture<'_, Result<()>> {
            let _ = self
                .events
                .send((format!("notify:{method}"), params.value().clone()));
            Box::pin(async { Ok(()) })
        }
    }

    type EventRx = mpsc::UnboundedReceiver<(String, Value)>;

    fn connected_pair(
        parent_id: u64,
        remote_id: u64,
    ) -> (Connection, Connection, EventRx, EventRx) {
        let (a, b) = tokio::io::duplex(64 * 1024);
        let (a_read, a_write) = tokio::io::split(a);
        let (b_read, b_write) = tokio::io::split(b);
        let (parent_tx, parent_rx) = mpsc::unbounded_channel();
        let (remote_tx, remote_rx) = mpsc::unbounded_channel();
        let options = ConnectionOptions::default();
        let parent = Connection::attach(
            parent_id,
            a_read,
            a_write,
            options.clone(),
            Arc::new(RecordingHandler { events: parent_tx }),
        )
        .unwrap();
        let remote = Connection::attach(
            remote_id,
            b_read,
            b_write,
            options,
            Arc::new(RecordingHandler { events: remote_tx }),
        )
        .unwrap();
        (parent, remote, parent_rx, remote_rx)
    }

    fn dummy_handler() -> (Arc<dyn Handler>, mpsc::UnboundedReceiver<(String, Value)>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (Arc::new(RecordingHandler { events: tx }), rx)
    }

    fn open_req(channel: u64) -> Open {
        Open {
            channel,
            metadata: Value::Null,
        }
    }

    #[tokio::test]
    async fn unauthorized_connection_is_rejected_with_code_9() {
        let invalid = Channels::new(Options {
            max_channels: 0,
            ..Default::default()
        });
        assert_eq!(invalid.err().unwrap().code, 2);

        let channels = Channels::new(Options::default()).unwrap();
        let (parent, remote, _parent_rx, _remote_rx) = connected_pair(10, 11);
        let (handler, _rx) = dummy_handler();

        let open_err = channels
            .open(parent.clone(), &open_req(1), 100, handler)
            .err()
            .expect("未授权连接 open 必须返回错误");
        assert_eq!(open_err.code, 9, "{open_err}");

        let frame_err = channels
            .frame(
                parent.id(),
                Frame {
                    channel: 1,
                    frame: Value::Bytes(vec![1, 2, 3]),
                },
            )
            .unwrap_err();
        assert_eq!(frame_err.code, 9, "{frame_err}");

        let close_err = channels
            .close(
                parent.id(),
                Close {
                    channel: 1,
                    reason: "bye".into(),
                },
            )
            .unwrap_err();
        assert_eq!(close_err.code, 9, "{close_err}");

        parent.terminate("done");
        remote.terminate("done");
    }

    #[tokio::test]
    async fn non_monotonic_channel_id_is_rejected_with_code_2() {
        let channels = Channels::new(Options::default()).unwrap();
        let (parent, remote, _parent_rx, _remote_rx) = connected_pair(20, 21);
        channels.authorize(parent.id());

        let (handler, _rx) = dummy_handler();
        let zero_err = channels
            .open(parent.clone(), &open_req(0), 200, handler.clone())
            .err()
            .expect("channel 0 必须被拒绝");
        assert_eq!(zero_err.code, 2, "{zero_err}");

        let ch5 = channels
            .open(parent.clone(), &open_req(5), 201, handler.clone())
            .expect("首次打开 channel 5 应成功");
        assert!(ch5.is_alive());

        let equal_err = channels
            .open(parent.clone(), &open_req(5), 202, handler.clone())
            .err()
            .expect("重复 channel 5 必须被拒绝");
        assert_eq!(equal_err.code, 2, "{equal_err}");

        let lower_err = channels
            .open(parent.clone(), &open_req(3), 203, handler)
            .err()
            .expect("小于 last 的 channel 3 必须被拒绝");
        assert_eq!(lower_err.code, 2, "{lower_err}");

        channels.revoke(parent.id(), "cleanup");
        let _ = timeout(Duration::from_secs(2), ch5.closed()).await;
        parent.terminate("done");
        remote.terminate("done");
    }

    #[tokio::test]
    async fn exceeding_channel_budget_is_rejected_with_code_8() {
        let channels = Channels::new(Options {
            max_channels: 2,
            ..Default::default()
        })
        .unwrap();
        let (parent, remote, _parent_rx, _remote_rx) = connected_pair(30, 31);
        channels.authorize(parent.id());

        let (handler, _rx) = dummy_handler();
        let ch1 = channels
            .open(parent.clone(), &open_req(1), 301, handler.clone())
            .unwrap();
        let ch2 = channels
            .open(parent.clone(), &open_req(2), 302, handler.clone())
            .unwrap();

        let over_err = channels
            .open(parent.clone(), &open_req(3), 303, handler.clone())
            .err()
            .expect("超过 max_channels 上限必须返回 code 8");
        assert_eq!(over_err.code, 8, "{over_err}");

        channels
            .close(
                parent.id(),
                Close {
                    channel: 1,
                    reason: "release slot".into(),
                },
            )
            .unwrap();
        let _ = timeout(Duration::from_secs(2), ch1.closed())
            .await
            .expect("ch1 应关闭");

        let ch3 = channels
            .open(parent.clone(), &open_req(3), 303, handler)
            .expect("释放额度后应允许打开新通道");
        assert!(ch3.is_alive());

        channels.revoke(parent.id(), "cleanup");
        let _ = timeout(Duration::from_secs(2), ch2.closed()).await;
        let _ = timeout(Duration::from_secs(2), ch3.closed()).await;
        parent.terminate("done");
        remote.terminate("done");
    }

    #[tokio::test]
    async fn unknown_channel_frame_and_close_are_rejected() {
        let channels = Channels::new(Options::default()).unwrap();
        let (parent, remote, _parent_rx, _remote_rx) = connected_pair(40, 41);
        channels.authorize(parent.id());

        // 未打开过的未知通道编号（channel > last）必须以 code 4 拒绝。
        let unknown_frame = channels
            .frame(
                parent.id(),
                Frame {
                    channel: 99,
                    frame: Value::Bytes(vec![0xa0]),
                },
            )
            .unwrap_err();
        assert_eq!(unknown_frame.code, 4, "{unknown_frame}");

        // 未授权父连接的 close 返回 code 9。
        let unauth_close = channels
            .close(
                9999,
                Close {
                    channel: 99,
                    reason: "unknown".into(),
                },
            )
            .unwrap_err();
        assert_eq!(unauth_close.code, 9, "{unauth_close}");

        // 打开通道 2，随后关闭；对已授权连接关闭未知通道 99 为幂等空操作，不影响存活通道。
        let (handler, _rx) = dummy_handler();
        let ch2 = channels
            .open(parent.clone(), &open_req(2), 402, handler.clone())
            .unwrap();
        let ch3 = channels
            .open(parent.clone(), &open_req(3), 403, handler)
            .unwrap();

        channels
            .close(
                parent.id(),
                Close {
                    channel: 99,
                    reason: "non-existent".into(),
                },
            )
            .unwrap();
        assert!(ch2.is_alive());
        assert!(ch3.is_alive());

        // 传入非字节串载荷的 frame 仅结束目标逻辑通道，不破坏父连接或其他通道。
        channels
            .frame(
                parent.id(),
                Frame {
                    channel: 2,
                    frame: Value::Text("not-bytes".into()),
                },
            )
            .unwrap();
        let reason = timeout(Duration::from_secs(2), ch2.closed())
            .await
            .expect("非法载荷类型应关闭目标逻辑通道");
        assert!(reason.contains("CBOR"), "关闭原因：{reason}");
        assert!(parent.is_alive());
        assert!(ch3.is_alive());

        // 已关闭通道（channel <= last）上晚到的 frame 被静默忽略，仍未打开的 100 返回 code 4。
        channels
            .close(
                parent.id(),
                Close {
                    channel: 3,
                    reason: "done".into(),
                },
            )
            .unwrap();
        let _ = timeout(Duration::from_secs(2), ch3.closed()).await;
        channels
            .frame(
                parent.id(),
                Frame {
                    channel: 3,
                    frame: Value::Bytes(vec![0xa0]),
                },
            )
            .unwrap();
        let still_unknown = channels
            .frame(
                parent.id(),
                Frame {
                    channel: 100,
                    frame: Value::Bytes(vec![0xa0]),
                },
            )
            .unwrap_err();
        assert_eq!(still_unknown.code, 4, "{still_unknown}");

        channels.revoke(parent.id(), "cleanup");
        parent.terminate("done");
        remote.terminate("done");
    }

    #[tokio::test]
    async fn open_frame_close_and_revoke_close_owned_channels() {
        let channels = Channels::new(Options::default()).unwrap();
        let (parent, remote, _parent_rx, mut remote_rx) = connected_pair(50, 51);
        channels.authorize(parent.id());

        let (handler1, mut logical1_rx) = dummy_handler();
        let (handler2, _logical2_rx) = dummy_handler();
        let (handler3, _logical3_rx) = dummy_handler();

        let ch1 = channels
            .open(parent.clone(), &open_req(1), 501, handler1)
            .unwrap();
        let ch2 = channels
            .open(parent.clone(), &open_req(2), 502, handler2)
            .unwrap();
        let ch3 = channels
            .open(parent.clone(), &open_req(3), 503, handler3)
            .unwrap();

        // 通过 channel_frame 注入真实 UP/1 请求，验证逻辑通道处理并将响应作为 channel_frame 回传到外层连接。
        let req_bytes = encode(
            &Message::Request {
                id: 7,
                method: "ping".into(),
                params: Value::Map(vec![(Value::Text("k".into()), Value::Text("v".into()))]),
            },
            &Limits::DEFAULT,
        )
        .unwrap();
        channels
            .frame(
                parent.id(),
                Frame {
                    channel: 1,
                    frame: Value::Bytes(req_bytes),
                },
            )
            .unwrap();

        let (logical_event, logical_params) = timeout(Duration::from_secs(2), logical1_rx.recv())
            .await
            .expect("等待逻辑处理器收到请求超时")
            .unwrap();
        assert_eq!(logical_event, "req:ping");
        assert_eq!(
            logical_params,
            Value::Map(vec![(Value::Text("k".into()), Value::Text("v".into()))])
        );

        let (outer_event, outer_params) = timeout(Duration::from_secs(2), remote_rx.recv())
            .await
            .expect("等待外层连接收到 channel_frame 通知超时")
            .unwrap();
        assert_eq!(outer_event, "notify:channel_frame");
        let relayed: Frame = outer_params.deserialized().unwrap();
        assert_eq!(relayed.channel, 1);
        let Value::Bytes(response_bytes) = relayed.frame else {
            panic!("channel_frame 载荷应为字节串");
        };
        let response = decode(&response_bytes, &Limits::DEFAULT).unwrap();
        assert_eq!(
            response,
            Message::Response {
                id: 7,
                result: Ok(Value::Map(vec![
                    (
                        Value::Text("echo_method".into()),
                        Value::Text("ping".into()),
                    ),
                    (
                        Value::Text("echo_params".into()),
                        Value::Map(vec![(Value::Text("k".into()), Value::Text("v".into()))]),
                    ),
                ])),
            }
        );

        // 逻辑通道内尝试嵌套转发请求（channel_open）必须返回 code 9 并终止该通道。
        let nested_req = encode(
            &Message::Request {
                id: 8,
                method: "channel_open".into(),
                params: Value::Map(vec![(Value::Text("channel".into()), Value::from(1u64))]),
            },
            &Limits::DEFAULT,
        )
        .unwrap();
        channels
            .frame(
                parent.id(),
                Frame {
                    channel: 3,
                    frame: Value::Bytes(nested_req),
                },
            )
            .unwrap();
        let ch3_closed = timeout(Duration::from_secs(2), ch3.closed())
            .await
            .expect("嵌套转发请求应终止 ch3");
        assert!(ch3_closed.contains("嵌套转发"), "关闭原因：{ch3_closed}");
        assert!(ch1.is_alive());
        assert!(ch2.is_alive());

        // 显式关闭 ch1：ch1 关闭且外层收到 channel_close，ch2 仍存活。
        channels
            .close(
                parent.id(),
                Close {
                    channel: 1,
                    reason: "tab closed".into(),
                },
            )
            .unwrap();
        let ch1_closed = timeout(Duration::from_secs(2), ch1.closed())
            .await
            .expect("ch1 应关闭");
        assert!(ch1_closed.contains("tab closed"), "关闭原因：{ch1_closed}");
        assert!(ch2.is_alive());

        // 等待外层连接收到 ch1 的 channel_close 通知（忽略此前 ch3 的关闭通知）。
        let mut saw_ch1_close = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some((event, payload))) =
                timeout(Duration::from_millis(200), remote_rx.recv()).await
                && event == "notify:channel_close"
                && let Ok(closed) = payload.deserialized::<Close>()
                && closed.channel == 1
            {
                saw_ch1_close = true;
                break;
            }
        }
        assert!(saw_ch1_close, "外层连接应收到 ch1 的 channel_close 通知");

        // revoke 必须撤销父连接授权并终止所有剩余逻辑通道（ch2）。
        channels.revoke(parent.id(), "forwarder retired");
        let ch2_closed = timeout(Duration::from_secs(2), ch2.closed())
            .await
            .expect("revoke 必须关闭所有归属通道");
        assert!(
            ch2_closed.contains("forwarder retired"),
            "关闭原因：{ch2_closed}"
        );

        let (after_handler, _rx) = dummy_handler();
        let after_revoke = channels
            .open(parent.clone(), &open_req(4), 504, after_handler)
            .err()
            .expect("revoke 后再 open 必须以 code 9 拒绝");
        assert_eq!(after_revoke.code, 9, "{after_revoke}");

        parent.terminate("done");
        remote.terminate("done");
    }
}
