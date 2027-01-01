//! 按浏览器连接和会话路由。连接断开后，未决动作一律报告结果未知，不重放。
use axum::extract::ws::{Message, WebSocket};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    time::{Duration, Instant},
};
use tokio::{
    sync::{mpsc, oneshot},
    time::timeout,
};
use tools_browser::MAX_REPLY;
use zenpie_plugins_kit::{mcp_error_result, mcp_text_result, str_of};

use crate::{
    Call, Shared,
    auth::{nonce, sign, valid_hex, verify},
};

const OFFLINE: &str = "BROWSER_OFFLINE: 未连接浏览器，请在 Chrome 或 Microsoft Edge 的 ZenPie Browser 扩展中配对或恢复连接。";
const LOST: &str = "OUTCOME_UNKNOWN: 浏览器超时或断开。请重新读取页面确认结果，避免重复操作。";
const BUSY: &str = "BUSY: 此会话还有一个动作正在执行，请稍后再试。";
const CALL_TIMEOUT: Duration = Duration::from_secs(55);

// 浏览器导入另一份资料时可能保留扩展的本地标识，跨浏览器不能据此接管已有会话。
#[derive(Clone, PartialEq, Eq)]
struct Profile {
    name: String,
    id: String,
}

struct Browser {
    profile: Profile,
    version: String,
    tx: mpsc::Sender<Job>,
}

struct Job {
    call: Call,
    reply: oneshot::Sender<Value>,
}

enum Dispatch {
    Reply(Value),
    Queued {
        receiver: oneshot::Receiver<Value>,
        local_text: Option<Value>,
    },
}

#[derive(Default)]
pub struct Relay {
    sequence: u64,
    browsers: BTreeMap<u64, Browser>,
    chosen: HashMap<String, (Profile, Instant)>,
}

impl Relay {
    pub fn expire(&mut self) {
        self.chosen
            .retain(|_, (_, at)| at.elapsed() < Duration::from_secs(24 * 3600));
    }

    fn current(&self, session: &str) -> Option<u64> {
        if let Some((chosen, _)) = self.chosen.get(session) {
            self.browsers
                .iter()
                .rev()
                .find(|(_, b)| &b.profile == chosen)
                .map(|(id, _)| *id)
        } else {
            self.browsers.keys().next_back().copied()
        }
    }

    fn list(&self, session: &str) -> Value {
        if self.browsers.is_empty() {
            return mcp_error_result(OFFLINE);
        }
        let current = self.current(session);
        let mut lines = vec!["已连接的浏览器（* 为本会话选择）".to_string()];
        for (id, b) in &self.browsers {
            let mark = if Some(*id) == current { "*" } else { " " };
            lines.push(format!(
                "{mark} b{id} {} · ZenPie Browser {}",
                b.profile.name, b.version
            ));
        }
        mcp_text_result(&Value::String(lines.join("\n")))
    }

    fn dispatch(&mut self, call: Call) -> Result<Dispatch, Value> {
        let action = str_of(&call.args, "action");
        if action == "browsers" && call.args["screenshot"] != true {
            return Ok(Dispatch::Reply(self.list(&call.session)));
        }
        if self.browsers.is_empty() {
            return Err(mcp_error_result(OFFLINE));
        }
        let id = if action == "use_browser" {
            let which = str_of(&call.args, "browser").trim();
            let which = if which.eq_ignore_ascii_case("Microsoft Edge") {
                "Edge"
            } else {
                which
            };
            let mut matches = self.browsers.iter().filter(|(id, b)| {
                which.eq_ignore_ascii_case(&format!("b{id}"))
                    || b.profile.name.eq_ignore_ascii_case(which)
            });
            let Some((&id, _)) = matches.next() else {
                return Err(mcp_error_result("未找到该浏览器，请先调用 browsers。"));
            };
            if matches.next().is_some() {
                return Err(mcp_error_result(
                    "有多个同名浏览器，请用 b1 这样的编号选择。",
                ));
            }
            id
        } else {
            self.current(&call.session).ok_or_else(|| {
                mcp_error_result("所选浏览器已断开，请重新连接或用 use_browser 切换。")
            })?
        };
        let b = &self.browsers[&id];
        if self.chosen.len() >= 4096 && !self.chosen.contains_key(&call.session) {
            return Err(mcp_error_result("浏览器会话过多，请复用已有会话。"));
        }
        self.chosen
            .insert(call.session.clone(), (b.profile.clone(), Instant::now()));
        // 浏览器选择由本机维护。只有需要附图时才将这两个动作交给扩展。
        let local_text = match action {
            "browsers" => Some(self.list(&call.session)),
            "use_browser" => Some(mcp_text_result(&Value::String(format!(
                "已选择 b{id} {}",
                b.profile.name
            )))),
            _ => None,
        };
        if call.args["screenshot"] != true
            && let Some(result) = local_text
        {
            return Ok(Dispatch::Reply(result));
        }
        let (reply, rx) = oneshot::channel();
        b.tx.try_send(Job { call, reply })
            .map_err(|_| mcp_error_result(BUSY))?;
        Ok(Dispatch::Queued {
            receiver: rx,
            local_text,
        })
    }
}

pub async fn call(s: &Shared, call: Call) -> Value {
    let recording = call.args["action"] == "record_stop";
    let (rx, local_text) = match s.relay.lock().unwrap().dispatch(call) {
        Ok(Dispatch::Queued {
            receiver,
            local_text,
        }) => (receiver, local_text),
        Ok(Dispatch::Reply(reply)) | Err(reply) => return reply,
    };
    let Ok(Ok(mut result)) = timeout(CALL_TIMEOUT, rx).await else {
        return mcp_error_result(LOST);
    };
    let clip = result
        .as_object_mut()
        .and_then(|obj| obj.remove("download"));
    let Some(content) = result["content"].as_array_mut() else {
        return mcp_error_result("浏览器响应格式无效");
    };
    if recording && let Some(item) = clip {
        let mut saved = s.clips.lock().unwrap().add(&item, s.port);
        if saved["isError"] == true {
            return saved;
        }
        // 只替换录制提示，保留用户要求的截图和其他诊断。
        if let Some(first) = content.first_mut() {
            *first = saved["content"][0].take();
        }
    } else if let Some(mut local) = local_text {
        content.insert(0, local["content"][0].take());
    }
    if serde_json::to_vec(&result).is_ok_and(|b| b.len() > MAX_REPLY) {
        return mcp_error_result("浏览器响应超过 6 MiB，请缩小截图或指定 maxChars。");
    }
    result
}

fn message(data: Value) -> Message {
    Message::Text(data.to_string().into())
}

async fn handshake(
    socket: &mut WebSocket,
    key: &str,
    tx: mpsc::Sender<Job>,
) -> Option<(Browser, String)> {
    let server = nonce();
    socket
        .send(message(json!({"type":"challenge","nonce":server})))
        .await
        .ok()?;
    let Message::Text(text) = socket.recv().await?.ok()? else {
        return None;
    };
    if text.len() > 1024 {
        return None;
    }
    let hello: Value = serde_json::from_str(&text).ok()?;
    let client = str_of(&hello, "nonce");
    let profile = str_of(&hello, "profile");
    let name = str_of(&hello, "name");
    let version = str_of(&hello, "version");
    if hello["type"] != "hello"
        || !valid_hex(client, 32)
        || !valid_hex(profile, 32)
        || !matches!(name, "Edge" | "Chrome" | "Chromium" | "Brave")
        || version.is_empty()
        || version.len() > 30
        || !version.bytes().all(|b| b.is_ascii_digit() || b == b'.')
    {
        return None;
    }
    let data = format!("v1:{server}:{client}:{profile}:{name}:{version}");
    if !verify(key, &format!("extension:{data}"), str_of(&hello, "proof")) {
        return None;
    }
    let proof = sign(key, &format!("bridge:{data}"));
    Some((
        Browser {
            profile: Profile {
                name: name.to_owned(),
                id: profile.to_owned(),
            },
            version: version.to_owned(),
            tx,
        },
        proof,
    ))
}

pub async fn serve(s: Shared, mut socket: WebSocket) {
    let (tx, mut rx) = mpsc::channel::<Job>(16);
    let Ok(Some((browser, proof))) =
        timeout(Duration::from_secs(5), handshake(&mut socket, &s.key, tx)).await
    else {
        let _ = socket.send(message(json!({"type":"rejected"}))).await;
        return;
    };
    let id = {
        let mut r = s.relay.lock().unwrap();
        r.browsers.retain(|_, b| b.profile != browser.profile);
        if r.browsers.len() >= 32 {
            return;
        }
        r.sequence += 1;
        let id = r.sequence;
        r.browsers.insert(id, browser);
        id
    };
    if socket
        .send(message(
            json!({"type":"ready","id":format!("b{id}"),"proof":proof}),
        ))
        .await
        .is_ok()
    {
        relay(&mut socket, &mut rx).await;
    }
    s.relay.lock().unwrap().browsers.remove(&id);
}

async fn relay(socket: &mut WebSocket, rx: &mut mpsc::Receiver<Job>) {
    let mut pending = HashMap::<String, (String, oneshot::Sender<Value>)>::new();
    let mut tick = tokio::time::interval(Duration::from_secs(15));
    let mut last = Instant::now();
    loop {
        tokio::select! {
            job = rx.recv() => {
                let Some(Job { call, reply }) = job else { break };
                if reply.is_closed() {
                    continue;
                }
                pending.retain(|_, (_, tx)| !tx.is_closed());
                if pending.len() >= 16 || pending.values().any(|(session, _)| session == &call.session) {
                    let _ = reply.send(mcp_error_result(BUSY));
                    continue;
                }
                let id = nonce();
                let frame = message(json!({
                    "type": "call", "id": id, "session": call.session, "args": call.args
                }));
                pending.insert(id, (call.session, reply));
                if socket.send(frame).await.is_err() {
                    break;
                }
            }
            msg = socket.recv() => {
                let Some(Ok(msg)) = msg else { break };
                last = Instant::now();
                match msg {
                    Message::Text(raw) => {
                        let Ok(mut frame) = serde_json::from_str::<Value>(&raw) else { break };
                        if frame["type"] == "result"
                            && let Some((_, tx)) = pending.remove(str_of(&frame, "id"))
                        {
                            let _ = tx.send(frame["result"].take());
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
            _ = tick.tick() => {
                pending.retain(|_, (_, tx)| !tx.is_closed());
                if last.elapsed() > Duration::from_secs(45)
                    || socket.send(message(json!({"type": "ping"}))).await.is_err()
                {
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn add(relay: &mut Relay, id: u64, name: &str, profile: &str) -> mpsc::Receiver<Job> {
        let (tx, rx) = mpsc::channel(1);
        relay.browsers.insert(
            id,
            Browser {
                profile: Profile {
                    name: name.into(),
                    id: profile.into(),
                },
                version: "0.0.1".into(),
                tx,
            },
        );
        rx
    }

    fn request(session: &str, args: Value) -> Call {
        Call {
            session: session.into(),
            args,
        }
    }

    #[test]
    fn selection_survives_disconnect_without_falling_back() {
        let mut r = Relay::default();
        let _first = add(&mut r, 10, "Chrome", "first");
        let _second = add(&mut r, 11, "Chrome", "second");
        let choose = |id| request("work", json!({"action":"use_browser","browser":id}));
        assert!(r.dispatch(choose("Chrome")).is_err());
        assert!(matches!(r.dispatch(choose("b10")), Ok(Dispatch::Reply(_))));
        assert_eq!(r.current("work"), Some(10));
        assert_eq!(r.current("other"), Some(11));
        r.browsers.remove(&10);
        assert!(
            r.dispatch(request("work", json!({"action":"text"})))
                .is_err()
        );
        let _reconnected = add(&mut r, 12, "Chrome", "first");
        assert_eq!(r.current("work"), Some(12));
        r.chosen.get_mut("work").unwrap().1 -= Duration::from_secs(24 * 3600);
        r.expire();
        assert!(r.chosen.is_empty());
    }

    #[test]
    fn edge_selection_is_session_scoped_even_for_imported_profiles() {
        let mut r = Relay::default();
        let _chrome = add(&mut r, 1, "Chrome", "shared");
        let _edge = add(&mut r, 2, "Edge", "shared");
        let choose =
            |session, name| request(session, json!({"action":"use_browser","browser":name}));
        assert!(r.dispatch(choose("personal", "chrome")).is_ok());
        assert!(r.dispatch(choose("work", "Microsoft Edge")).is_ok());
        assert_eq!(r.current("personal"), Some(1));
        assert_eq!(r.current("work"), Some(2));
        r.browsers.remove(&2);
        assert!(
            r.dispatch(request("work", json!({"action":"tabs"})))
                .is_err()
        );
        let _again = add(&mut r, 3, "Edge", "shared");
        assert_eq!(r.current("work"), Some(3));
        assert!(r.dispatch(choose("work", "eDgE")).is_ok());
        let _extra = add(&mut r, 4, "Edge", "other");
        assert!(r.dispatch(choose("work", "Microsoft Edge")).is_err());
        assert_eq!(r.current("work"), Some(3));
        assert!(r.dispatch(choose("work", "b4")).is_ok());
        assert_eq!(r.current("work"), Some(4));
        assert_eq!(r.current("personal"), Some(1));
    }

    #[tokio::test]
    async fn disconnected_call_is_not_sent_to_another_browser() {
        let s = crate::Bridge::new(3697, nonce());
        let mut rx = add(&mut s.relay.lock().unwrap(), 1, "Chrome", "first");
        let mut other = add(&mut s.relay.lock().unwrap(), 0, "Chrome", "other");
        let work = call(&s, request("test", json!({"action":"click","ref":"e1"})));
        let (answer, ()) = tokio::join!(work, async {
            let job = rx.recv().await.unwrap();
            assert_eq!(job.call.session, "test");
            drop(job);
        });
        assert_eq!(answer["isError"], true);
        assert!(
            answer["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("OUTCOME_UNKNOWN")
        );
        assert!(other.try_recv().is_err());
    }
}
