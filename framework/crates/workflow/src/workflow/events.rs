//! Events that a workflow run dispatches when it ends.
//!
//! The run's jobs also dispatch the queue's [`JobProcessed`](crate::queue::events::JobProcessed)
//! and [`JobFailed`](crate::queue::events::JobFailed) events. Listeners run in the run's context,
//! so they see the context values the run started with:
//!
//! ```
//! use laravel::Application;
//! use laravel::event::Event;
//! use laravel::workflow::events::RunFailed;
//!
//! Application::configure().with_events(|events, _| {
//!     events.listen(|event: Event<RunFailed>| async move {
//!         tracing::error!(run = %event.run_id, error = %event.error, "A workflow run failed");
//!     });
//! });
//! ```

use super::RunId;

/// Dispatched when a run's workflow returns.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct RunCompleted {
    /// The run's ID.
    pub run_id: RunId,
    /// The workflow's registered name.
    pub workflow: String,
}

/// Dispatched when [`workflow::cancel`](super::cancel) or `workflow:cancel` cancels a run.
///
/// Listeners run in the context of the code that cancelled the run.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct RunCancelled {
    /// The run's ID.
    pub run_id: RunId,
    /// The workflow's registered name.
    pub workflow: String,
    /// Why the run was cancelled, set with [`PendingCancel::reason`](super::PendingCancel::reason)
    /// or `workflow:cancel --reason`.
    pub reason: Option<String>,
}

/// Dispatched when a run fails for good, after the workflow's `failed` hook runs.
///
/// Laravel also reports the failure to the error handler, as it does for a failed job.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct RunFailed {
    /// The run's ID.
    pub run_id: RunId,
    /// The workflow's registered name.
    pub workflow: String,
    /// The error the run failed with, such as a [`StepFailed`](super::StepFailed).
    pub error: crate::Error,
}
