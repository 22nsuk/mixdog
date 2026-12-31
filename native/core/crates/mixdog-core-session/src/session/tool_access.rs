//! Whether a thread's gates let its model call `todo`, `task` and `agent`, which its prompt and reminders name only then.

use mixdog_store::schema::record::Header;
use mixdog_tools::policy::surface::SessionSurface;
use mixdog_tools::policy::surface::readonly_tool_spec;
use serde_json::Value;

use super::session_options::header_profile_allowlist;
use super::thread_settings::normalize_tool_mode;

/// Whether the prompt and reminders of a thread treat it as read-only: its mode or its tool spec says so.
///
/// Other places ask the same of a header for other ends, and a header can answer them differently: `thread/setToolMode` moves
/// `toolMode` on a conversation and leaves `toolSpec` and `deferredSurfaceMode` as its tools were built. Do not swap one for another.
///
/// | Judgement | Reads | Decides |
/// | --- | --- | --- |
/// | this one | `toolMode` or `toolSpec` | what the model is told |
/// | [`has_todo_tool`] | this one or `deferredSurfaceMode` | whether `todo` is named |
/// | [`SessionSurface`] | the three apart: `mode_readonly`, `readonly`, `deferred_readonly` | which calls are refused |
/// | `tool_surface::bridge_readonly_session` | `deferredSurfaceMode` or `toolSpec`, not `toolMode` | which deferred tools a bridge session lists and runs |
/// | `skill_session::readonly_selection` | a `toolSpec` that is `readonly` or names `tools:readonly`, even beside `full`; else a `deferredSurfaceMode` that is not empty; else read-only unless `toolSpec` is the string `full` or `mcp` | what a skill may load |
/// | `deferred_select::scope_mode` | a `deferredSurfaceMode` that is not empty, whatever it says; else a `toolSpec` it can read (`readonly`, `full`, `mcp` or a list that is not empty); else `thread_mode` | what `load_tool` may load |
/// | `surface_host::thread_mode` | `toolMode`; where there is none, whether `toolSpec` is exactly `["tools:readonly"]` | the mode a surface is built in |
pub fn readonly_session(header: &Header) -> bool {
    header.get("toolMode").and_then(Value::as_str).is_some_and(|mode| normalize_tool_mode(mode) == "readonly") || readonly_tool_spec(header.get("toolSpec"))
}

/// A stored list can outlive access to the tool. Both catalogs can supply it on demand.
pub fn has_todo_tool(header: &Header) -> bool {
    !readonly_session(header) && header.get("deferredSurfaceMode").and_then(Value::as_str) != Some("readonly") && has_tool(header, "todo")
}

/// The command list can survive a workflow switch that took task away.
pub fn has_task_tool(header: &Header) -> bool {
    has_tool(header, "task")
}

fn has_tool(header: &Header, tool: &str) -> bool {
    let lists = |key: &str| {
        header.get(key).and_then(Value::as_array).is_some_and(|items| {
            items.iter().any(|item| item.as_str().or_else(|| item.get("name").and_then(Value::as_str)).is_some_and(|name| name.eq_ignore_ascii_case(tool)))
        })
    };
    ["tools", "deferredToolCatalog", "deferredLateToolCatalog"].into_iter().any(lists)
        && header_profile_allowlist(header).is_none_or(|names| names.contains(&tool))
        && SessionSurface::from_header(header, Vec::new()).refusal(tool, None).is_none()
}

fn names_agent(list: Option<&Value>) -> Option<bool> {
    Some(list?.as_array()?.iter().any(|name| name.as_str().is_some_and(|name| name.eq_ignore_ascii_case("agent"))))
}

/// Whether the caller and profile gates let the Lead delegate: the agent list and a workflow switch name agents only then.
pub fn permits_agent_guidance(header: &Header) -> bool {
    !readonly_session(header)
        && header_profile_allowlist(header).is_none_or(|names| names.contains(&"agent"))
        && names_agent(header.get("schemaAllowedTools")) != Some(false)
        && names_agent(header.get("callerDisallowedTools")) != Some(true)
}

/// Whether the Lead can call `agent` as its gates and its workflow stand.
pub fn can_delegate(header: &Header) -> bool {
    let overlay = |key: &str| header.get("workflowOverlay").and_then(|overlay| overlay.get(key));
    let blocks = |list| names_agent(list) == Some(true);
    permits_agent_guidance(header) && ![header.get("disallowedTools"), overlay("deniedTools"), overlay("unavailableTools")].into_iter().any(blocks)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn task_and_todo_have_independent_workflow_gates() {
        let mut header = Header::new();
        header.insert("tools".into(), json!(["goal", "shell", "todo", {"name":"task"}]));
        for denied in ["task", "todo"] {
            header.insert("workflowOverlay".into(), json!({"deniedTools":[denied]}));
            assert_eq!(has_task_tool(&header), denied != "task");
            assert_eq!(has_todo_tool(&header), denied != "todo");
        }
    }

    #[test]
    fn a_stored_todo_or_frozen_tool_definition_does_not_grant_access() {
        let mut header = Header::new();
        header.insert("todo".into(), json!({"phases":[]}));
        assert!(!has_todo_tool(&header));
        header.insert("tools".into(), json!([{"name":"todo"}]));
        assert!(has_todo_tool(&header));
        for (key, value) in [
            ("toolMode", json!(" Readonly ")),
            ("toolSpec", json!(["tools:readonly"])),
            ("disallowedTools", json!(["todo"])),
            ("schemaAllowedTools", json!(["read"])),
            ("workflowOverlay", json!({"deniedTools":["todo"]})),
            ("toolProfile", json!("headless")),
            ("toolProfile", json!("heartbeat")),
        ] {
            header.insert(key.into(), value);
            assert!(!has_todo_tool(&header), "{key}");
            header.shift_remove(key);
        }
    }
}
