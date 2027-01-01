use super::ToolRegistry;
use crate::agents::computer::ComputerState;
use crate::skills::SkillRegistryStore;
use std::sync::Arc;

pub fn register_all(reg: &ToolRegistry, task_board_store: Arc<crate::task_board::TaskBoardStore>) {
    register_all_with_trigger_plugin_hooks(
        reg,
        task_board_store,
        crate::server_admin_settings::effective_trigger_plugin_hooks_enabled(),
    );
}

fn register_all_with_trigger_plugin_hooks(
    reg: &ToolRegistry,
    task_board_store: Arc<crate::task_board::TaskBoardStore>,
    trigger_plugin_hooks_enabled: bool,
) {
    crate::tools::terminal::register_all(reg);
    crate::tools::ask_user::register_all(reg);
    crate::agents::coder::read_lints::register_all(reg);
    crate::tools::file::register_all(reg);
    crate::tools::web_search::register_all(reg);
    crate::tools::web_fetch::register_all(reg);
    crate::tools::media_generate::register_all(reg);
    crate::tools::media_understand::register_all(reg);
    crate::tools::run_subagent::register_all(reg);
    crate::tools::job::register_all(reg);
    crate::tools::tool_search::register_all(reg);
    if trigger_plugin_hooks_enabled {
        crate::tools::trigger_plugin_hooks::register_all(reg);
    }
    crate::tools::defer_execute::register_all(reg);
    crate::task_board::register_task_board_tool(reg, task_board_store.clone());
}

pub fn register_skill_tools(reg: &ToolRegistry, skill_store: Arc<SkillRegistryStore>) {
    crate::tools::skill::register_all(reg, skill_store);
}

pub fn register_computer_tools(reg: &ToolRegistry, state: Arc<ComputerState>) {
    crate::agents::computer::tools::register_all(reg, state);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allow_trigger() -> Vec<String> {
        vec!["trigger_plugin_hooks".to_string()]
    }

    #[test]
    fn trigger_plugin_hooks_is_hidden_from_tools_and_prompt_when_disabled() {
        let reg = ToolRegistry::new();
        let store = Arc::new(crate::task_board::TaskBoardStore::new());
        register_all_with_trigger_plugin_hooks(&reg, store, false);

        let allow = allow_trigger();
        assert!(reg.get_def("trigger_plugin_hooks").is_none());
        assert!(reg.openai_tools(&allow).is_empty());
        let appendix = crate::tools_system_appendix::generate_tools_system_appendix(&reg, &allow);
        assert!(appendix.is_empty(), "unexpected appendix: {appendix}");
    }

    #[test]
    fn trigger_plugin_hooks_is_registered_and_documented_when_enabled() {
        let reg = ToolRegistry::new();
        let store = Arc::new(crate::task_board::TaskBoardStore::new());
        register_all_with_trigger_plugin_hooks(&reg, store, true);

        let allow = allow_trigger();
        assert!(reg.get_def("trigger_plugin_hooks").is_some());
        assert_eq!(reg.openai_tools(&allow).len(), 1);
        let appendix = crate::tools_system_appendix::generate_tools_system_appendix(&reg, &allow);
        assert!(appendix.contains("### `trigger_plugin_hooks`"));
    }
}
