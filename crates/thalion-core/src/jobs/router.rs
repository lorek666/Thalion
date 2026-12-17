//! Stable dispatch for multiple background job kinds.

use std::{collections::BTreeMap, fmt, sync::Arc};

use async_trait::async_trait;

use crate::store::JobKind;

use super::{JobExecution, JobHandler, JobRunOutcome};

/// Safe configuration errors for a job router.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum JobRouterError {
    /// No job handlers were registered.
    #[error("at least one job route is required")]
    Empty,
    /// A handler was registered more than once for the same kind.
    #[error("a handler is already registered for this job kind")]
    DuplicateKind(JobKind),
}

/// Routes each job to its registered handler without changing its execution.
#[derive(Clone)]
pub struct JobRouter {
    routes: BTreeMap<JobKind, Arc<dyn JobHandler>>,
}

impl fmt::Debug for JobRouter {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("JobRouter")
            .field("registered_kinds", &self.registered_kinds())
            .finish()
    }
}

impl JobRouter {
    /// Start building a router.
    pub fn builder() -> JobRouterBuilder {
        JobRouterBuilder {
            routes: BTreeMap::new(),
        }
    }

    /// Whether this router handles `kind`.
    pub fn has_route(&self, kind: JobKind) -> bool {
        self.routes.contains_key(&kind)
    }

    /// Return registered kinds in their stable enum order.
    pub fn registered_kinds(&self) -> Vec<JobKind> {
        self.routes.keys().copied().collect()
    }
}

#[async_trait]
impl JobHandler for JobRouter {
    async fn run(&self, execution: JobExecution) -> JobRunOutcome {
        match self.routes.get(&execution.kind()) {
            Some(handler) => handler.run(execution).await,
            None => JobRunOutcome::Failed,
        }
    }
}

/// Incrementally register one handler for each supported job kind.
pub struct JobRouterBuilder {
    routes: BTreeMap<JobKind, Arc<dyn JobHandler>>,
}

impl JobRouterBuilder {
    /// Register an owned handler for `kind`.
    pub fn route(self, kind: JobKind, handler: impl JobHandler) -> Result<Self, JobRouterError> {
        self.route_arc(kind, Arc::new(handler))
    }

    /// Register a shared handler for `kind`.
    pub fn route_arc(
        mut self,
        kind: JobKind,
        handler: Arc<dyn JobHandler>,
    ) -> Result<Self, JobRouterError> {
        if self.routes.contains_key(&kind) {
            return Err(JobRouterError::DuplicateKind(kind));
        }
        self.routes.insert(kind, handler);
        Ok(self)
    }

    /// Finish configuration after at least one route has been added.
    pub fn build(self) -> Result<JobRouter, JobRouterError> {
        if self.routes.is_empty() {
            return Err(JobRouterError::Empty);
        }
        Ok(JobRouter {
            routes: self.routes,
        })
    }
}
