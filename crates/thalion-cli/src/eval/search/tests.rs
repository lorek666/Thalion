use thalion_core::agent::{Agent, SessionHistory};
use thalion_core::permission::{
    CallOrigin, Decision, DefaultPermissionService, DenyReason, PermissionService, UserAnswer,
};
use thalion_core::provider::ToolCall;
use thalion_core::session::TaskOutcome;
use thalion_core::tool::new_tool_id;
use thalion_providers::mock::MockProvider;
use thalion_tools::InvocationStatus;

use super::*;
use crate::{app, eval::EvalApprover};

struct BlockSearch;

impl PermissionService for BlockSearch {
    fn decide(
        &self,
        _: &CallOrigin<'_>,
        call: &ToolCall,
        _: &str,
        request: &AccessRequest,
    ) -> Decision {
        assert_eq!(call.name, "tool_search");
        assert_eq!(request.kind, AccessKind::Read);
        Decision::Deny(DenyReason::OutsideWorkspace)
    }
    fn record_answer(&self, _: &CallOrigin<'_>, _: &str, _: &str, _: UserAnswer) {}
    fn mark_untrusted_service_data(&self, _: &CallOrigin<'_>) {}
    fn clear_untrusted_service_data(&self, _: &CallOrigin<'_>) {}
}

#[tokio::test]
async fn search_is_local_permission_checked_and_resets_between_tasks() -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    let folder = tempfile::tempdir()?;
    let workspace = crate::cli::canonicalize_path(folder.path())?;
    let mut registry = app::create_eval_registry(home.path(), "en")?;
    let store = app::open_checkpoints(&workspace, home.path(), "en")?;
    let mut ctx = app::create_context(&workspace, new_tool_id(), new_tool_id(), store, "en")?;
    let search = || call("find", "tool_search", json!({"query":NAME}));
    let policy = DefaultPermissionService::new();
    assert!(matches!(registry.invoke(search(),&ctx,&policy).await,
        InvocationStatus::Completed(result) if result.error_code==Some(thalion_core::tool::ToolErrorCode::InvalidArguments)));
    assert!(
        registry
            .register(Arc::new(Slot("tool_search".into())))
            .is_err()
    );
    configure(&mut registry)?;
    assert!(matches!(
        registry.invoke(search(), &ctx, &BlockSearch).await,
        InvocationStatus::Denied(_)
    ));
    let provider = MockProvider::new([
        tool_reply(vec![search()]),
        tool_reply(vec![call("bad", "tool_search", json!({"query":"  "}))]),
        text_reply("Done."),
        text_reply("Next."),
    ]);
    let approve = EvalApprover(UserAnswer::Refused);
    let agent = Agent::new(&provider, &registry, &policy, &approve);
    let mut history = SessionHistory::default();
    for message in ["Look up a slot.", "Next task."] {
        ctx.task_id = new_tool_id();
        let result = agent
            .run_task(
                &mut history,
                app::task_settings("mock", message.into(), 6, false, "en"),
                &ctx,
                |_| {},
            )
            .await;
        assert_eq!(result.outcome, TaskOutcome::Completed);
    }
    let requests = provider.requests();
    assert_eq!(requests.len(), 4);
    assert!(requests[1].tools.iter().any(|spec| spec.name == NAME));
    assert_eq!(requests[1].tools, requests[2].tools);
    assert_eq!(requests[0].tools, requests[3].tools);
    assert!(!requests[3].tools.iter().any(|spec| spec.name == NAME));
    Ok(())
}
