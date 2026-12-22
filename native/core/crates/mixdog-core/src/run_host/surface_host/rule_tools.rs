//! Which rules a thread's prompt carries for its tools and route, and when a conversation's are composed again. The rule files
//! say which tools each rule is for: a tool is named here only to read a variant an earlier build stored.

use std::sync::Arc;

use async_trait::async_trait;
use mixdog_core_api::CoreError;
use mixdog_core_api::ids::ThreadId;
use mixdog_core_base::support::failed;
use mixdog_core_prompt::prompt::notice::OwnedSections;
use mixdog_core_session::session::session_options::readonly_session;
use mixdog_store::schema::record::Header;
use serde_json::Map;
use serde_json::Value;
use serde_json::json;

use super::FoldPoint;
use super::LeadSurfaceHost;
use super::rule_omissions;
use super::strings;
use crate::run_host::prompt_rebuild::PromptRebuild;
use crate::run_host::prompt_rebuild::RebuildRequest;
use crate::run_host::prompt_session::SessionPrompt;
use crate::run_host::tool_availability::sorted_lower_names;
use crate::run_host::tool_surface::ENTRY_KEYS;
use crate::run_host::tool_surface::readonly_selectable;
use crate::run_host::tool_surface::tool_name;
use crate::run_host::tool_surface::truthy;
use crate::run_host::tool_surface::unique;

/// `request` for the definitions `header` and `extra` hold, deferred ones included: a tool a thread has no definition of
/// leaves its rules out though nothing denies it, and in a readonly thread the rules name only the tools its readonly
/// selection keeps (`load_tool` refuses the rest there).
pub(super) fn for_held_tools(mut request: RebuildRequest, header: &Header, extra: &[Value]) -> RebuildRequest {
    let held: Vec<&Value> = ENTRY_KEYS.iter().filter_map(|key| header.get(*key)?.as_array()).flatten().chain(extra).collect();
    // No surface was built for this header yet: only its denials and allowlist are known.
    if held.is_empty() {
        return request;
    }
    let readonly = readonly_session(header);
    let allowed = request.allow.take();
    let permitted = |name: &String| allowed.as_ref().is_none_or(|list| list.iter().any(|entry| entry.eq_ignore_ascii_case(name)));
    let names = held.into_iter().filter(|tool| !readonly || readonly_selectable(tool)).map(|tool| tool.as_str().map_or_else(|| tool_name(tool), str::to_owned));
    request.allow = Some(unique(names.filter(permitted)));
    request
}

/// The header keys a prompt's rules are composed from, as `header` holds them, added to a fold's `expect`: a writer that
/// moved one meanwhile has the fold decided again.
pub(super) fn expecting_rule_sources(mut expect: Map<String, Value>, header: &Header) -> Map<String, Value> {
    for key in ["toolMode", "toolSpec", "provider", "model", "promptIdentity", "disallowedTools", "schemaAllowedTools"].iter().chain(&ENTRY_KEYS) {
        expect.insert((*key).to_owned(), header.get(*key).cloned().unwrap_or(Value::Null));
    }
    expect
}

/// Records on each prompt what its rules were composed for: the route and the denied tools (`promptIdentity.ruleVariant`)
/// and, for a readonly thread, `readonlyTools`.
pub(super) struct RecordedRules(pub(super) Arc<dyn PromptRebuild>);

#[async_trait]
impl PromptRebuild for RecordedRules {
    async fn rebuild(&self, request: RebuildRequest) -> Result<SessionPrompt, String> {
        let variant = json!({ "provider": request.provider, "model": request.model, "denied": request.denied });
        let readonly = readonly_session(&request.header);
        let mut prompt = self.0.rebuild(request).await?;
        if let Some(identity) = prompt.prompt_identity.as_object_mut() {
            identity.insert("ruleVariant".to_owned(), variant);
            identity.shift_remove("readonlyTools");
            if readonly {
                identity.insert("readonlyTools".to_owned(), Value::Bool(true));
            }
        }
        Ok(prompt)
    }

    async fn sections(&self, request: &RebuildRequest) -> Result<Option<OwnedSections>, String> {
        self.0.sections(request).await
    }

    async fn rules(&self, request: RebuildRequest) -> Result<String, String> {
        self.0.rules(request).await
    }
}

/// The denials behind a variant stored before it named them: those `header` holds and the ones a workflow switch lifted
/// since, except where the variant itself says of a tool whether its rules are there (`edit`, `browser`, `explore`).
fn older_denials(variant: &Value, header: &Header) -> Vec<String> {
    let mut denied = [strings(header.get("disallowedTools")), strings(header.get("workflowOpenedTools"))].concat();
    let edit = variant.get("edit").and_then(Value::as_str);
    let recorded = [
        ("edit", edit.as_ref().map_or(&["edit", "apply_patch"][..], std::slice::from_ref)),
        ("browser", &["browser", "browser_devtools"]),
        ("explore", &["explore"]),
    ];
    for (key, tools) in recorded.into_iter().filter(|(key, _)| variant.get(*key).is_some()) {
        let is_denied = |tool: &&str| denied.iter().any(|name| name.eq_ignore_ascii_case(tool));
        if !truthy(variant.get(key)) {
            denied.extend(tools.iter().map(|tool| (*tool).to_owned()));
        } else if tools.iter().all(is_denied) {
            denied.retain(|name| !tools.iter().any(|tool| name.eq_ignore_ascii_case(tool)));
        }
    }
    denied
}

impl LeadSurfaceHost {
    /// Whether the thread's rules were composed for its mode and route as they stand, and no moved gate owes it others
    /// ([`Self::owe_moved_rules`]).
    pub(super) fn holds_rules(&self, thread: &ThreadId, header: &Header) -> bool {
        let Some(identity) = header.get("promptIdentity").filter(|identity| identity.is_object()) else { return true };
        let (provider, model) = self.seated_route(thread, header);
        let composed_for = |key: &str| identity.get("ruleVariant").and_then(|variant| variant.get(key)).and_then(Value::as_str);
        composed_for("provider") == Some(provider.as_str())
            && composed_for("model") == Some(model.as_str())
            && (identity.get("readonlyTools") == Some(&Value::Bool(true))) == readonly_session(header)
    }

    /// Compares the rules of the tools a conversation was composed without with those of the ones `after` denies, once the
    /// settings gates moved it there from `before`. Where they differ `after` loses its variant, so its rules are composed
    /// again ([`Self::holds_rules`]); where no rule depends on what moved it keeps its prompt and records the new denials.
    /// Both sides are composed from the rule files as they are now: an edited rule file rebuilds no prompt.
    pub(super) async fn owe_moved_rules(&self, thread: &ThreadId, before: &Header, after: &mut Header) -> Result<(), CoreError> {
        let Some(variant) = after.get("promptIdentity").and_then(|identity| identity.get("ruleVariant")) else { return Ok(()) };
        // A harness change composes the rules again itself.
        if truthy(after.get("harnessFoldPending")) {
            return Ok(());
        }
        // The workflow decides `agent`, and its own notice says so.
        let (agent, live): (Vec<String>, Vec<String>) = strings(after.get("disallowedTools")).into_iter().partition(|name| name.eq_ignore_ascii_case("agent"));
        let mut composed_without = variant.get("denied").map_or_else(|| older_denials(variant, before), |denied| strings(Some(denied)));
        composed_without.retain(|name| !name.eq_ignore_ascii_case("agent"));
        if sorted_lower_names(&composed_without) == sorted_lower_names(&live) {
            return Ok(());
        }
        let failed = |message| failed("tools", message);
        let (request, _) = self.rebuild_request(thread, after).await.map_err(failed)?;
        let rules = async |header: &Header, denied: &[String]| {
            let request = RebuildRequest {
                header: header.clone(),
                denied: rule_omissions(header, &[denied, &agent].concat()),
                allow: self.honored_allowlist(header),
                ..request.clone()
            };
            self.sources.prompt.rules(for_held_tools(request, header, &[])).await.map_err(failed)
        };
        let same = rules(before, &composed_without).await? == rules(after, &live).await?;
        let identity = after.get_mut("promptIdentity").and_then(Value::as_object_mut).expect("the variant's identity");
        if same {
            identity["ruleVariant"]["denied"] = json!(live);
        } else {
            identity.shift_remove("ruleVariant");
        }
        Ok(())
    }

    /// A fallback inside the turn lands after the turn start's reconcile: its request takes the rules of its route. `None`
    /// when the thread holds them.
    pub(super) async fn fold_route_rules(&self, thread: &ThreadId, header: &Header) -> Result<Option<Header>, String> {
        if self.holds_rules(thread, header) {
            return Ok(None);
        }
        self.fold_prompt(thread, FoldPoint::RouteChange).await.map_err(|error| format!("{error:?}"))
    }
}
