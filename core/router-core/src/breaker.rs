//! 50 样本 `p50/p90` 动态超时与统一 30 秒冷却半开单探测熔断器（`mem.lat.<group>`）。

use serde_json::{Value, json};

use crate::affinity::{JsonState, StorageBackend, cas_update_json, read_cas_json};
use crate::config::DecisionConfig;

/// 滑动延迟窗口样本容量。
pub const LATENCY_WINDOW_CAP: usize = 50;
/// 启用分位数动态超时与窗口熔断规则的最小样本数。
pub const MIN_QUANTILE_SAMPLES: usize = 10;
/// 动态超时下限（毫秒）。
pub const MIN_EFFECTIVE_TIMEOUT_MS: u64 = 200;
/// 连续超时/5xx/断连触发立即熔断的阈值。
pub const CONSECUTIVE_FAILURE_LIMIT: u32 = 3;
/// 半开探测并发租约宽限余量（毫秒），防止探测实例陷阱后永久卡死。
const PROBE_LEASE_GRACE_MS: u64 = 500;

/// 归一化延迟窗口存储键名，确保符合宿主 `1..=128` 字节 `[A-Za-z0-9._-]` 约束。
pub fn latency_storage_key(group_name: &str) -> String {
    let clean_ascii = !group_name.is_empty()
        && group_name.len() <= 80
        && group_name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if clean_ascii {
        format!("mem.lat.{group_name}")
    } else {
        let prefix: String = group_name
            .bytes()
            .filter(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            .take(32)
            .map(char::from)
            .collect();
        format!(
            "mem.lat.{prefix}_{:016x}",
            zenpie_plugins_kit::fnv1a_64(group_name.as_bytes())
        )
    }
}

/// 单次决策调用的延迟与成败样本。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LatencySample {
    pub latency_ms: u64,
    pub failed: bool,
}

/// 统一熔断器状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BreakerState {
    #[default]
    Closed,
    Open,
    HalfOpen,
}

impl BreakerState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Closed => "closed",
            Self::Open => "open",
            Self::HalfOpen => "half_open",
        }
    }

    fn from_str(s: &str) -> Self {
        match s {
            "open" => Self::Open,
            "half_open" => Self::HalfOpen,
            _ => Self::Closed,
        }
    }
}

/// 单路由组滑动延迟窗口与熔断器状态（存于宿主内存 `mem.lat.<group>`）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GroupLatencyWindow {
    pub samples: Vec<LatencySample>,
    pub consecutive_failures: u32,
    pub state: BreakerState,
    pub cooldown_until_ms: u64,
    pub probe_in_flight_until_ms: u64,
}

impl JsonState for GroupLatencyWindow {
    fn from_json(v: &Value) -> Self {
        let samples = v
            .get("samples")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| {
                        if let Some(pair) = item.as_array() {
                            Some(LatencySample {
                                latency_ms: pair.first()?.as_u64()?,
                                failed: pair.get(1).and_then(Value::as_bool).unwrap_or(false),
                            })
                        } else {
                            Some(LatencySample {
                                latency_ms: item.get("latency_ms")?.as_u64()?,
                                failed: item
                                    .get("failed")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(false),
                            })
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self {
            samples,
            consecutive_failures: v
                .get("consecutive_failures")
                .and_then(Value::as_u64)
                .unwrap_or(0) as u32,
            state: v
                .get("state")
                .and_then(Value::as_str)
                .map_or(BreakerState::Closed, BreakerState::from_str),
            cooldown_until_ms: v
                .get("cooldown_until_ms")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            probe_in_flight_until_ms: v
                .get("probe_in_flight_until_ms")
                .and_then(Value::as_u64)
                .unwrap_or(0),
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "samples": self.samples.iter().map(|s| json!([s.latency_ms, s.failed])).collect::<Vec<_>>(),
            "consecutive_failures": self.consecutive_failures,
            "state": self.state.as_str(),
            "cooldown_until_ms": self.cooldown_until_ms,
            "probe_in_flight_until_ms": self.probe_in_flight_until_ms,
        })
    }
}

/// Step 2 发起外部决策前的调用许可。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallPermit {
    /// 熔断器关闭：使用动态计算的 `effective_timeout_ms`。
    Normal { effective_timeout_ms: u64 },
    /// 冷却到期后的唯一半开探测：使用配置上限 `timeout_ms`。
    Probe { effective_timeout_ms: u64 },
    /// 处于冷却期或已有并发探测在途：0ms 直接跳过决策。
    SkipBreakerOpen,
}

/// 单次外部决策调用对熔断器窗口的反馈类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreakerFeedback {
    /// 合法 200 判定（含 `selected` / `low_confidence` / `none_matched`）。
    SuccessLatency(u64),
    /// 超时、网络断连或 HTTP 5xx。
    FailureLatency(u64),
    /// 200 但返回内容非法：Closed 态不刷熔断，HalfOpen 探测态拒绝假恢复重入冷却。
    InvalidOutput,
    /// 未出网或交 KeyPool 处理的错误：不记样本，若占了探测租约则释放。
    NoSampleReleaseProbe,
}

/// 管理面 `/api/v1/router/status` 单组状态快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupStatusView {
    pub name: String,
    pub sample_count: usize,
    pub p50_ms: Option<u64>,
    pub p90_ms: Option<u64>,
    pub effective_timeout_ms: u64,
    pub breaker_state: String,
    pub cooldown_remaining_ms: u64,
}

impl GroupStatusView {
    pub fn to_json(&self) -> Value {
        let mut obj = serde_json::Map::new();
        obj.insert("name".into(), Value::String(self.name.clone()));
        obj.insert("sample_count".into(), Value::from(self.sample_count));
        if let Some(p50) = self.p50_ms {
            obj.insert("p50_ms".into(), Value::from(p50));
        }
        if let Some(p90) = self.p90_ms {
            obj.insert("p90_ms".into(), Value::from(p90));
        }
        obj.insert(
            "effective_timeout_ms".into(),
            Value::from(self.effective_timeout_ms),
        );
        obj.insert(
            "breaker_state".into(),
            Value::String(self.breaker_state.clone()),
        );
        obj.insert(
            "cooldown_remaining_ms".into(),
            Value::from(self.cooldown_remaining_ms),
        );
        Value::Object(obj)
    }
}

/// 纯整数最近秩分位数：返回 `(p50_ms, p90_ms)`。
pub fn quantiles_ms(samples: &[LatencySample]) -> Option<(u64, u64)> {
    if samples.is_empty() {
        return None;
    }
    let mut sorted: Vec<u64> = samples.iter().map(|s| s.latency_ms).collect();
    sorted.sort_unstable();
    let n = sorted.len();
    let idx50 = (50 * n).div_ceil(100) - 1;
    let idx90 = (90 * n).div_ceil(100) - 1;
    Some((sorted[idx50], sorted[idx90]))
}

/// 计算动态超时：样本 `< 10` 用配置上限 `timeout_ms`；`>= 10` 按四舍五入 `round(p90 * 1.5)` 钳制到 `200..=timeout_ms`。
pub fn compute_effective_timeout_ms(samples: &[LatencySample], timeout_ms: u64) -> u64 {
    if samples.len() < MIN_QUANTILE_SAMPLES {
        return timeout_ms;
    }
    let Some((_, p90)) = quantiles_ms(samples) else {
        return timeout_ms;
    };
    let scaled = p90.saturating_mul(3).saturating_add(1) / 2;
    scaled.clamp(MIN_EFFECTIVE_TIMEOUT_MS, timeout_ms)
}

/// 判断是否满足 `Closed -> Open` 三条件之一。
pub fn should_trip_breaker(win: &GroupLatencyWindow, timeout_ms: u64) -> bool {
    if win.consecutive_failures >= CONSECUTIVE_FAILURE_LIMIT {
        return true;
    }
    let n = win.samples.len();
    if n < MIN_QUANTILE_SAMPLES {
        return false;
    }
    if let Some((p50, _)) = quantiles_ms(&win.samples)
        && p50 > timeout_ms / 2
    {
        return true;
    }
    let failed_count = win.samples.iter().filter(|s| s.failed).count();
    failed_count * 10 > n * 3
}

fn push_sample(samples: &mut Vec<LatencySample>, sample: LatencySample) {
    if samples.len() >= LATENCY_WINDOW_CAP {
        let excess = samples.len() + 1 - LATENCY_WINDOW_CAP;
        samples.drain(0..excess);
    }
    samples.push(sample);
}

/// Step 1 只读快速判断：当前是否正处于不可探测的冷却/在途探测期（是则 0ms 短路，不请求 `prompt_digest`）。
pub fn is_open_readonly<S: StorageBackend>(storage: &S, group_name: &str, now_ms: u64) -> bool {
    let key = latency_storage_key(group_name);
    let (_, win) = read_cas_json::<S, GroupLatencyWindow>(storage, &key);
    match win.state {
        BreakerState::Closed => false,
        BreakerState::Open => now_ms < win.cooldown_until_ms,
        BreakerState::HalfOpen => now_ms < win.probe_in_flight_until_ms,
    }
}

/// Step 2 发起外部决策前的原子许可申请（CAS 单探测租约，严防冷却到期并发雷群）。
pub fn acquire_call_slot<S: StorageBackend>(
    storage: &S,
    group_name: &str,
    cfg: &DecisionConfig,
    now_ms: u64,
) -> CallPermit {
    let key = latency_storage_key(group_name);
    cas_update_json::<S, GroupLatencyWindow, _, _>(storage, &key, |win| match win.state {
        BreakerState::Closed => {
            let eff = compute_effective_timeout_ms(&win.samples, cfg.timeout_ms);
            (
                false,
                CallPermit::Normal {
                    effective_timeout_ms: eff,
                },
            )
        }
        BreakerState::Open => {
            if now_ms < win.cooldown_until_ms {
                (false, CallPermit::SkipBreakerOpen)
            } else {
                win.state = BreakerState::HalfOpen;
                win.probe_in_flight_until_ms = now_ms
                    .saturating_add(cfg.timeout_ms)
                    .saturating_add(PROBE_LEASE_GRACE_MS);
                (
                    true,
                    CallPermit::Probe {
                        effective_timeout_ms: cfg.timeout_ms,
                    },
                )
            }
        }
        BreakerState::HalfOpen => {
            if now_ms < win.probe_in_flight_until_ms {
                (false, CallPermit::SkipBreakerOpen)
            } else {
                win.probe_in_flight_until_ms = now_ms
                    .saturating_add(cfg.timeout_ms)
                    .saturating_add(PROBE_LEASE_GRACE_MS);
                (
                    true,
                    CallPermit::Probe {
                        effective_timeout_ms: cfg.timeout_ms,
                    },
                )
            }
        }
    })
}

/// 记录一次外部决策结果并原子推进熔断器状态机。
pub fn record_feedback<S: StorageBackend>(
    storage: &S,
    group_name: &str,
    cfg: &DecisionConfig,
    now_ms: u64,
    is_probe: bool,
    feedback: BreakerFeedback,
) {
    let key = latency_storage_key(group_name);
    cas_update_json::<S, GroupLatencyWindow, _, _>(storage, &key, |win| match feedback {
        BreakerFeedback::SuccessLatency(elapsed_ms) => {
            if is_probe {
                if elapsed_ms <= cfg.timeout_ms / 2 {
                    win.state = BreakerState::Closed;
                    win.consecutive_failures = 0;
                    win.cooldown_until_ms = 0;
                    win.probe_in_flight_until_ms = 0;
                    // 清空旧慢/失败窗口，仅填入本次成功样本，防止历史 >30% 失败率立即再次误熔断
                    win.samples.clear();
                    win.samples.push(LatencySample {
                        latency_ms: elapsed_ms,
                        failed: false,
                    });
                } else {
                    push_sample(
                        &mut win.samples,
                        LatencySample {
                            latency_ms: elapsed_ms,
                            failed: false,
                        },
                    );
                    win.state = BreakerState::Open;
                    win.cooldown_until_ms = now_ms.saturating_add(cfg.cooldown_ms());
                    win.probe_in_flight_until_ms = 0;
                }
            } else {
                win.consecutive_failures = 0;
                push_sample(
                    &mut win.samples,
                    LatencySample {
                        latency_ms: elapsed_ms,
                        failed: false,
                    },
                );
                if should_trip_breaker(win, cfg.timeout_ms) {
                    win.state = BreakerState::Open;
                    win.cooldown_until_ms = now_ms.saturating_add(cfg.cooldown_ms());
                    win.probe_in_flight_until_ms = 0;
                }
            }
            (true, ())
        }
        BreakerFeedback::FailureLatency(latency_ms) => {
            push_sample(
                &mut win.samples,
                LatencySample {
                    latency_ms,
                    failed: true,
                },
            );
            win.consecutive_failures = win.consecutive_failures.saturating_add(1);
            if is_probe || should_trip_breaker(win, cfg.timeout_ms) {
                win.state = BreakerState::Open;
                win.cooldown_until_ms = now_ms.saturating_add(cfg.cooldown_ms());
                win.probe_in_flight_until_ms = 0;
            }
            (true, ())
        }
        BreakerFeedback::InvalidOutput => {
            if is_probe {
                win.state = BreakerState::Open;
                win.cooldown_until_ms = now_ms.saturating_add(cfg.cooldown_ms());
                win.probe_in_flight_until_ms = 0;
                (true, ())
            } else {
                (false, ())
            }
        }
        BreakerFeedback::NoSampleReleaseProbe => {
            if is_probe {
                win.state = BreakerState::Open;
                win.probe_in_flight_until_ms = 0;
                (true, ())
            } else {
                (false, ())
            }
        }
    });
}

/// 生成单组管理面只读状态快照。
pub fn group_status<S: StorageBackend>(
    storage: &S,
    group_name: &str,
    cfg: &DecisionConfig,
    now_ms: u64,
) -> GroupStatusView {
    let key = latency_storage_key(group_name);
    let (_, win) = read_cas_json::<S, GroupLatencyWindow>(storage, &key);
    let q = quantiles_ms(&win.samples);
    let (breaker_state, cooldown_remaining_ms, effective_timeout_ms) = match win.state {
        BreakerState::Closed => (
            "closed",
            0,
            compute_effective_timeout_ms(&win.samples, cfg.timeout_ms),
        ),
        BreakerState::Open if now_ms < win.cooldown_until_ms => (
            "open",
            win.cooldown_until_ms.saturating_sub(now_ms),
            compute_effective_timeout_ms(&win.samples, cfg.timeout_ms),
        ),
        BreakerState::Open | BreakerState::HalfOpen => ("half_open", 0, cfg.timeout_ms),
    };
    GroupStatusView {
        name: group_name.to_string(),
        sample_count: win.samples.len(),
        p50_ms: q.map(|(p50, _)| p50),
        p90_ms: q.map(|(_, p90)| p90),
        effective_timeout_ms,
        breaker_state: breaker_state.to_string(),
        cooldown_remaining_ms,
    }
}
