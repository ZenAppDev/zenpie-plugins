//! agent 插件的导出宏：`zenpie_plugins_kit::agent_plugin!(PROFILE);`，或用到
//! [`Profile::file_edits`](super::Profile::file_edits) 时的 `agent_plugin_with_file_edits!`。
//!
//! `#[macro_export]` 把宏放到 crate 根，插件按 `zenpie_plugins_kit::agent_plugin!` 引用；宏体里一律走
//! `$crate::agent::…`，与宏所在的模块无关。

/// 一行导出一个 agent 插件：`zenpie_plugins_kit::agent_plugin!(PROFILE);`
///
/// [`Profile::file_edits`](super::Profile::file_edits) 在这里不执行：用到了它的插件要用
/// [`agent_plugin_with_file_edits!`] 导出，否则单测会报出来。
#[macro_export]
macro_rules! agent_plugin {
    (clean_dimensions($profile:path)) => {
        $crate::__zenpie_agent_plugin!($profile, plan_clean, true);
    };
    ($profile:path) => {
        $crate::__zenpie_agent_plugin!($profile, plan, true);
    };
}

/// 一行导出一个用到 [`Profile::file_edits`](super::Profile::file_edits) 的 agent 插件：
/// `zenpie_plugins_kit::agent_plugin_with_file_edits!(PROFILE);`
#[macro_export]
macro_rules! agent_plugin_with_file_edits {
    ($profile:path) => {
        $crate::__zenpie_agent_plugin!($profile, plan_file_edits, false);
    };
}

/// 两个导出宏的公共部分：`$plan` 是生成计划的函数，`$no_file_edits` 说明它是否不执行 `file_edits`。
#[doc(hidden)]
#[macro_export]
macro_rules! __zenpie_agent_plugin {
    ($profile:path, $plan:ident, $no_file_edits:expr) => {
        zenpie_plugin::abi_section!("agent-plugin");
        zenpie_plugin::export!("agent", "list-agents", __zenpie_list_agents);
        zenpie_plugin::export!("agent", "detect", __zenpie_detect);
        zenpie_plugin::export!("agent", "plan-sync", __zenpie_plan_sync);
        zenpie_plugin::export!("agent", "plan-unsync", __zenpie_plan_unsync);
        zenpie_plugin::export!("ui-decl", "describe", __zenpie_describe);
        zenpie_plugin::export!("ui-decl", "render-view", __zenpie_describe);
        zenpie_plugin::export!("ui-decl", "invoke-action", __zenpie_invoke_action);

        fn __zenpie_list_agents(
            _: zenpie_plugin::serde_json::Value,
        ) -> Option<zenpie_plugin::serde_json::Value> {
            zenpie_plugin::result(Ok($crate::agent::list_agents(&$profile)))
        }

        fn __zenpie_detect(
            args: zenpie_plugin::serde_json::Value,
        ) -> Option<zenpie_plugin::serde_json::Value> {
            zenpie_plugin::result($crate::agent::detect(&$profile, &args))
        }

        fn __zenpie_plan_sync(
            args: zenpie_plugin::serde_json::Value,
        ) -> Option<zenpie_plugin::serde_json::Value> {
            zenpie_plugin::result($crate::agent::$plan(&$profile, &args["input"], false))
        }

        fn __zenpie_plan_unsync(
            args: zenpie_plugin::serde_json::Value,
        ) -> Option<zenpie_plugin::serde_json::Value> {
            zenpie_plugin::result($crate::agent::$plan(&$profile, &args["input"], true))
        }

        fn __zenpie_describe(
            _: zenpie_plugin::serde_json::Value,
        ) -> Option<zenpie_plugin::serde_json::Value> {
            zenpie_plugin::result(Ok($crate::agent::describe(&$profile)))
        }

        #[cfg(all(test, not(target_arch = "wasm32")))]
        mod __zenpie_self_check {
            use super::*;

            #[test]
            fn manifest_whitelist_covers_every_planned_write() {
                $crate::agent::self_check(
                    &$profile,
                    include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/plugin.toml")),
                )
                .expect("插件自检");
            }

            #[test]
            fn file_edits_are_declared_only_with_the_macro_that_runs_them() {
                assert_eq!(
                    $profile.file_edits.is_empty(),
                    $no_file_edits,
                    "Profile::file_edits 与导出宏不匹配：声明了钩子就要用 agent_plugin_with_file_edits! 导出，没声明就用 agent_plugin!"
                );
            }
        }

        fn __zenpie_invoke_action(
            _: zenpie_plugin::serde_json::Value,
        ) -> Option<zenpie_plugin::serde_json::Value> {
            zenpie_plugin::result(Err(zenpie_plugin::PluginError::unsupported(
                "该 AI 工具接入插件无需单独操作，请在「AI 工具」页面一键同步配置",
            )))
        }
    };
}
