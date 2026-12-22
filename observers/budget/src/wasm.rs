use serde_json::{Value, json};
use zenpie_plugin::guest::host;
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::net::{cas_pack, cas_unpack};
use zenpie_plugins_kit::wasm::{http_post_json_with_optional_pool, settings};
use zenpie_plugins_kit::{action_call, str_of};

use crate::{
    BudgetSettings, LEDGER_STORAGE_KEY, Ledger, WEBHOOK_SECRET_POOL, build_budget_status,
    build_ui_describe, round_usd,
};

const WEBHOOK_TIMEOUT_MS: u32 = 5_000;
const CAS_MAX_RETRIES: usize = 8;

fn current_settings() -> BudgetSettings {
    BudgetSettings::from_json(&settings("default"))
}

fn read_ledger_cas() -> (u64, Ledger) {
    let Ok(Some(raw)) = host::storage_read(LEDGER_STORAGE_KEY) else {
        return (0, Ledger::default());
    };
    let (ver, body) = cas_unpack(&raw);
    let ledger = serde_json::from_slice::<Value>(body)
        .map(|v| Ledger::from_json(&v))
        .unwrap_or_default();
    (ver, ledger)
}

fn load_ledger() -> Ledger {
    read_ledger_cas().1
}

fn update_ledger_cas<R>(mut f: impl FnMut(&mut Ledger) -> R) -> Result<R, PluginError> {
    for attempt in 0..CAS_MAX_RETRIES {
        let (ver, mut ledger) = read_ledger_cas();
        let out = f(&mut ledger);
        let payload = serde_json::to_vec(&ledger.to_json()).unwrap_or_default();
        match host::storage_write(LEDGER_STORAGE_KEY, &cas_pack(ver, &payload)) {
            Ok(()) => return Ok(out),
            Err(e) if e.code == "state-mismatch" && attempt + 1 < CAS_MAX_RETRIES => continue,
            Err(e) => return Err(e),
        }
    }
    Err(PluginError::internal("账本并发写入冲突次数过多"))
}

fn send_webhook(cfg: &BudgetSettings, payload: &Value) -> Result<u16, String> {
    let Some(url) = cfg.valid_webhook_url()? else {
        return Err("未配置告警通知地址".into());
    };
    http_post_json_with_optional_pool(
        url,
        payload,
        WEBHOOK_SECRET_POOL,
        "authorization",
        true,
        WEBHOOK_TIMEOUT_MS,
    )
}

pub fn on_event(args: Value) -> Option<Value> {
    result((|| {
        let event_type = str_of(&args, "event-type");
        let payload = args.get("payload").unwrap_or(&Value::Null);
        let cfg = current_settings();
        let pending_webhook = update_ledger_cas(|ledger| {
            let alert = ledger.apply_event(event_type, payload, &cfg)?;
            ledger.last_alert_key = alert.dedup_key.clone();
            let sev = if alert.severity == "exceeded" {
                "超限"
            } else {
                "预警"
            };
            if cfg.webhook_url.is_some() {
                Some((sev, alert.to_webhook_payload(ledger)))
            } else {
                ledger.last_alert_status = format!("已触发{sev}（未配置通知地址）");
                None
            }
        })?;
        if let Some((sev, body)) = pending_webhook {
            let send_res = send_webhook(&cfg, &body);
            let _ = update_ledger_cas(|ledger| match &send_res {
                Ok(status) => {
                    ledger.last_alert_status = format!("已发送{sev}告警（HTTP {status}）");
                    ledger.last_alert_error = None;
                }
                Err(err) => {
                    ledger.last_alert_status = "告警推送失败".into();
                    ledger.last_alert_error = Some(err.clone());
                }
            });
        }
        Ok(Value::Null)
    })())
}

pub fn flush(_: Value) -> Option<Value> {
    result(Ok(Value::Null))
}

pub fn ui_describe(_: Value) -> Option<Value> {
    let cfg = current_settings();
    let ledger = load_ledger();
    result(
        serde_json::to_value(build_ui_describe(&ledger, &cfg))
            .map_err(|e| PluginError::internal(e.to_string())),
    )
}

pub fn ui_render_view(_: Value) -> Option<Value> {
    ui_describe(Value::Null)
}

pub fn ui_invoke_action(args: Value) -> Option<Value> {
    let (call, action) = action_call(&args);
    result(match action {
        "budget-status" => {
            let cfg = current_settings();
            let ledger = load_ledger();
            Ok(build_budget_status(&ledger, &cfg, call))
        }
        "reset_ledger" => {
            let _ = host::storage_delete(LEDGER_STORAGE_KEY);
            Ok(json!({
                "ok": true,
                "message": "已清空本地费用与用量账单。",
            }))
        }
        "export_ledger" => {
            let ledger = load_ledger();
            Ok(json!({
                "ok": true,
                "ledger": ledger.to_json(),
            }))
        }
        "test_alert" => {
            let cfg = current_settings();
            let snapshot = load_ledger();
            let sample = json!({
                "source": "observer-budget",
                "event": "budget.test_alert",
                "severity": "test",
                "estimated_spend_usd": round_usd(snapshot.total.estimated_cost_usd),
                "total_requests": snapshot.total.requests,
            });
            match send_webhook(&cfg, &sample) {
                Ok(status) => {
                    let _ = update_ledger_cas(|ledger| {
                        ledger.last_alert_status = format!("测试告警已送达（HTTP {status}）");
                        ledger.last_alert_error = None;
                    });
                    Ok(json!({
                        "ok": true,
                        "status": status,
                        "message": format!("测试告警已成功发送（HTTP {status}）。"),
                    }))
                }
                Err(err) => {
                    let _ = update_ledger_cas(|ledger| {
                        ledger.last_alert_status = "测试告警失败".into();
                        ledger.last_alert_error = Some(err.clone());
                    });
                    Err(PluginError::internal(format!("测试告警发送失败：{err}")))
                }
            }
        }
        other => Err(PluginError::invalid_input(format!(
            "费用预算插件不支持操作 `{other}`"
        ))),
    })
}
