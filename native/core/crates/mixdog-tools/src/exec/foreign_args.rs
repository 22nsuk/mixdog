//! What a call by another agent CLI's command tool name hands `shell`.

use mixdog_core_api::domain::tool::Tool;
use mixdog_core_api::domain::tool::ToolError;
use mixdog_core_api::domain::tool::ToolErrorCode;
use mixdog_protocol::JsonValue;

use super::shell::ARG_KEYS;
use super::shell::ForeignShellTool;

impl ForeignShellTool {
    /// Hooks, approval cards and execution must all see the same command. Leave conflicts for the adapter to refuse.
    pub(crate) fn normalize_command(tool: &dyn Tool, args: &mut JsonValue) {
        let spec = tool.spec();
        if !spec.public && matches!(spec.name.as_str(), "bash" | "run") {
            Self::name_command(args);
        }
    }

    /// The input seen by both the canonical shell hook and the shell itself.
    pub(crate) fn shell_input(args: &mut JsonValue) {
        Self::name_command(args);
        if let Some(fields) = args.as_object_mut() {
            fields.shift_remove("description");
        }
    }

    /// Puts the command given as `cmd` under `command`.
    pub(crate) fn name_command(args: &mut JsonValue) {
        if let Some(fields) = args.as_object_mut()
            && (!fields.contains_key("command") || fields.get("command") == fields.get("cmd"))
            && let Some(cmd) = fields.shift_remove("cmd")
        {
            fields.insert("command".into(), cmd);
        }
    }
}

/// `adaptBash`: only the command is required (`refusal` words a call without one) and a description is dropped. `workdir`
/// reaches the shell's guard so it is refused rather than silently running in the session directory; any other key `shell`
/// does not take is refused here.
#[allow(clippy::result_large_err, reason = "Preserve the canonical structured ToolError and ToolOutcome contract without per-error boxing.")]
pub(super) fn adapted_args(mut args: JsonValue, refusal: impl Fn() -> String) -> Result<JsonValue, ToolError> {
    ForeignShellTool::shell_input(&mut args);
    let missing = || ToolError::new(ToolErrorCode::InvalidArgs { field: "command".into(), reason: "required".into() }, refusal());
    let invalid = |key: &str, reason: &str| {
        ToolError::new(
            ToolErrorCode::InvalidArgs { field: key.into(), reason: reason.into() },
            format!("Error: invalid shell argument {key:?}. {reason} The command was not started."),
        )
    };
    let Some(given) = args.as_object() else { return Err(missing()) };
    if given.contains_key("cmd") {
        return Err(invalid("cmd", "Conflicting command and cmd. Pass only command."));
    }
    if !given.get("command").and_then(JsonValue::as_str).is_some_and(|command| !command.is_empty()) {
        return Err(missing());
    }
    if let Some(key) = given.keys().find(|key| *key != "workdir" && !ARG_KEYS.contains(&key.as_str())) {
        return Err(invalid(
            key,
            "Use command, cwd, timeout_ms (hard limit in milliseconds), wait_ms (milliseconds before backgrounding), background or interactive (boolean).",
        ));
    }
    Ok(args)
}

/// Says of an argument the shell itself refused that nothing ran.
pub(super) fn not_started(mut error: ToolError) -> ToolError {
    if matches!(error.code, ToolErrorCode::InvalidArgs { .. }) {
        error.message_for_model.push_str(" The command was not started.");
    }
    error
}
