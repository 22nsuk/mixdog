//! Which rules a thread's prompt carries for its tools and route, and when a conversation's are composed again. The rule files
//! say which tools each rule is for: a tool is named here only to know a variant an earlier build stored.

use std::sync::Arc;

use async_trait::async_trait;
use mixdog_core_api::ids::ThreadId;
use mixdog_core_prompt::prompt::notice::OwnedSections;
use mixdog_core_session::session::tool_access::readonly_session;
use mixdog_store::schema::record::Header;
use serde_json::Map;
use serde_json::Value;
use serde_json::json;

use super::FoldPoint;
use super::LeadSurfaceHost;
use super::push_unique;
use super::rule_omissions;
use super::strings;
use crate::run_host::prompt_rebuild::PromptRebuild;
use crate::run_host::prompt_rebuild::RebuildRequest;
use crate::run_host::prompt_session::SessionPrompt;
use crate::run_host::sent_list;
use crate::run_host::tool_availability::sorted_lower_names;
use crate::run_host::tool_surface::ENTRY_KEYS;
use crate::run_host::tool_surface::readonly_selectable;
use crate::run_host::tool_surface::tool_name;
use crate::run_host::tool_surface::truthy;
use crate::run_host::tool_surface::unique;

/// The header keys a prompt's rules are composed from, as `header` holds them, added to a fold's `expect`: a writer that
/// moved one meanwhile has the fold decided again.
pub(super) fn expecting_rule_sources(mut expect: Map<String, Value>, header: &Header) -> Map<String, Value> {
    for key in ["toolMode", "toolSpec", "provider", "model", "promptIdentity", "disallowedTools", "schemaAllowedTools"].iter().chain(&ENTRY_KEYS) {
        expect.insert((*key).to_owned(), header.get(*key).cloned().unwrap_or(Value::Null));
    }
    expect
}

/// Records on each prompt what its rules were composed for: the route and the tools they leave out
/// (`promptIdentity.ruleVariant`) and, for a readonly thread, `readonlyTools`.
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
}

impl LeadSurfaceHost {
    /// Only a known route change can require new rules between requests. An official session has
    /// no fork stamp, so use the route change recorded by the session itself in that case.
    pub(super) fn rule_route_changed(&self, thread: &ThreadId, header: &Header) -> bool {
        let Some(identity) = header.get("promptIdentity").filter(|id| id.is_object()) else { return false };
        let variant = identity.get("ruleVariant");
        let field = |key: &str| variant?.get(key)?.as_str();
        let (Some(provider), Some(model)) = (field("provider"), field("model")) else {
            return sent_list::route_changed_since_send(header);
        };
        let route = self.seated_route(thread, header);
        provider != route.0 || model != route.1
    }

    /// Empty threads can adopt a different mode immediately. A sent prompt keeps its rules until
    /// the same renewal as the tool list, including when its variant predates this build.
    pub(super) fn holds_rules(&self, thread: &ThreadId, header: &Header) -> bool {
        let Some(identity) = header.get("promptIdentity").filter(|id| id.is_object()) else { return true };
        identity.get("ruleVariant").is_some_and(|variant| variant.get("explore").is_none())
            && !self.rule_route_changed(thread, header)
            && (identity.get("readonlyTools") == Some(&Value::Bool(true))) == readonly_session(header)
    }

    /// `request` leaving out, as it does the denied tools, the ones `header` and `extra` keep out of reach: the product's own
    /// tools they hold no definition of, deferred ones included, and in a readonly thread the held ones its readonly selection
    /// refuses (`load_tool` refuses them there). A tool outside the pool is a connected server's, and its server may still
    /// connect: that no definition of it is held leaves nothing out.
    pub(super) fn for_held_tools(&self, mut request: RebuildRequest, header: &Header, extra: &[Value]) -> RebuildRequest {
        push_unique(&mut request.denied, self.out_of_reach(header, extra));
        request
    }

    fn out_of_reach(&self, header: &Header, extra: &[Value]) -> Vec<String> {
        let held: Vec<&Value> = ENTRY_KEYS.iter().filter_map(|key| header.get(*key)?.as_array()).flatten().chain(extra).collect();
        // No surface was built for this header yet: only its denials and allowlist are known.
        if held.is_empty() {
            return Vec::new();
        }
        let readonly = readonly_session(header);
        let (reached, refused): (Vec<&Value>, Vec<&Value>) = held.into_iter().partition(|tool| !readonly || readonly_selectable(tool));
        let name = |tool: &Value| tool.as_str().map_or_else(|| tool_name(tool), str::to_owned);
        let reached: Vec<String> = reached.into_iter().map(name).collect();
        let own = self.sources.pool.iter().map(|tool| tool.spec().name.clone());
        unique(refused.into_iter().map(name).chain(own).filter(|name| !reached.iter().any(|held| held.eq_ignore_ascii_case(name))))
    }

    /// Account for tools arriving without a gate (including late definitions) in the same
    /// seven-day hold as other prompt changes. Keep the route of the prompt actually sent.
    pub(super) fn note_rule_change(&self, thread: &ThreadId, header: &mut Header) {
        if truthy(header.get("promptFoldPending")) {
            return;
        }
        // An official prompt may share our build number but lack a variant.
        // Only the tool comparison needs a stamp. holds_rules still detects its absence.
        let changed = || {
            let Some(denied) = header.get("promptIdentity").and_then(|id| id.get("ruleVariant")).and_then(|variant| variant.get("denied")) else {
                return false;
            };
            let mut live = rule_omissions(header, &strings(header.get("disallowedTools")));
            push_unique(&mut live, self.out_of_reach(header, &[]));
            // The workflow's own notice accounts for delegation changes.
            let tools = |names: &[String]| sorted_lower_names(names).into_iter().filter(|name| name != "agent");
            !tools(&strings(Some(denied))).eq(tools(&live))
        };
        if !self.holds_rules(thread, header) || changed() {
            header.insert("promptFoldPending".into(), Value::Bool(true));
        }
    }

    /// A fallback inside the turn lands after the turn start's reconcile: its request takes the rules of its route. `None`
    /// when the thread holds them.
    pub(super) async fn fold_route_rules(&self, thread: &ThreadId, header: &Header) -> Result<Option<Header>, String> {
        if !self.rule_route_changed(thread, header) {
            return Ok(None);
        }
        self.fold_prompt(thread, FoldPoint::RouteChange).await.map_err(|error| format!("{error:?}"))
    }
}
