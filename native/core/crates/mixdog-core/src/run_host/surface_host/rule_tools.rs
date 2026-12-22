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
use super::push_unique;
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

    async fn rules(&self, request: RebuildRequest) -> Result<String, String> {
        self.0.rules(request).await
    }
}

/// What a variant stored before it named the tools its rules leave out records instead: whether its rules have those of these.
const OLDER_KEYS: [&str; 3] = ["edit", "browser", "explore"];

/// What a variant stored before it named the tools its rules leave out was composed without: `left_out` of `header` as it
/// stands and the denials a workflow switch lifted since, except where the variant itself says of a tool whether its rules are
/// there ([`OLDER_KEYS`]).
fn older_denials(variant: &Value, header: &Header, left_out: Vec<String>) -> Vec<String> {
    let mut denied = [left_out, strings(header.get("workflowOpenedTools"))].concat();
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

    /// Compares the rules of a conversation as it was composed, without the tools its variant names, with those it reads now,
    /// once a gate moved `before` to `after` or a tool arrived. Where they differ `after` loses its variant, so its rules are
    /// composed again ([`Self::holds_rules`]); where no rule depends on what moved it keeps its prompt and records what is
    /// left out now. Both sides are composed from the rule files as they are now: an edited rule file rebuilds no prompt.
    pub(super) async fn owe_moved_rules(&self, thread: &ThreadId, before: &Header, after: &mut Header) -> Result<(), CoreError> {
        let Some(identity) = after.get("promptIdentity") else { return Ok(()) };
        let Some(variant) = identity.get("ruleVariant") else { return Ok(()) };
        // A harness change composes the rules again itself.
        if truthy(after.get("harnessFoldPending")) {
            return Ok(());
        }
        let older_readonly = identity.get("readonlyTools") == Some(&Value::Bool(true)) && OLDER_KEYS.iter().any(|key| variant.get(*key).is_some());
        // Not compared: a build since named the denied tools in such a variant without composing the prompt again, so which
        // rules it has is not known, and one of a thread that left readonly is composed again anyway.
        if older_readonly && (variant.get("denied").is_some() || !readonly_session(before)) {
            after["promptIdentity"].as_object_mut().expect("the variant's identity").shift_remove("ruleVariant");
            return Ok(());
        }
        let left_out = |header: &Header| rule_omissions(header, &[strings(header.get("disallowedTools")), self.out_of_reach(header, &[])].concat());
        // The workflow decides `agent`, and its own notice says so.
        let (agent, live): (Vec<String>, Vec<String>) = left_out(after).into_iter().partition(|name| name.eq_ignore_ascii_case("agent"));
        // A readonly prompt stored before its variant named what it leaves out has rules for the tools it held then, and which
        // of the servers' those were is not recorded: they count as left out.
        let own_only = older_readonly.then(|| {
            let honored = self.honored_allowlist(before);
            let own = self.sources.pool.iter().map(|tool| tool.spec().name.clone());
            own.filter(|name| honored.as_ref().is_none_or(|list| list.iter().any(|entry| entry.eq_ignore_ascii_case(name)))).collect::<Vec<_>>()
        });
        let mut composed_without = variant.get("denied").map_or_else(|| older_denials(variant, before, left_out(before)), |denied| strings(Some(denied)));
        composed_without.retain(|name| !name.eq_ignore_ascii_case("agent"));
        if own_only.is_none() && sorted_lower_names(&composed_without) == sorted_lower_names(&live) {
            return Ok(());
        }
        let failed = |message| failed("tools", message);
        let (request, _) = self.rebuild_request(thread, after).await.map_err(failed)?;
        let rules = async |header: &Header, left_out: &[String], allow: Option<Vec<String>>| {
            let request = RebuildRequest { header: header.clone(), denied: [left_out, &agent].concat(), allow, ..request.clone() };
            self.sources.prompt.rules(request).await.map_err(failed)
        };
        let composed = rules(before, &composed_without, own_only.or_else(|| self.honored_allowlist(before))).await?;
        let same = composed == rules(after, &live, self.honored_allowlist(after)).await?;
        let identity = after.get_mut("promptIdentity").and_then(Value::as_object_mut).expect("the variant's identity");
        if same {
            let variant = identity["ruleVariant"].as_object_mut().expect("the variant");
            variant.retain(|key, _| !OLDER_KEYS.contains(&key.as_str()));
            variant.insert("denied".to_owned(), json!(live));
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
