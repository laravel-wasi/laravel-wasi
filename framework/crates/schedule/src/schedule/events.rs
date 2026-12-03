//! Events the scheduler dispatches as tasks start, finish, fail, or are skipped.
//!
//! Listen for them to report a failed task or record how long tasks take.
//!
//! A failed task dispatches [`ScheduledTaskFinished`] and then [`ScheduledTaskFailed`]. A failed
//! constraint or a failed [`on_one_runner`](super::Task::on_one_runner) claim dispatches only
//! `ScheduledTaskFailed`. A task that its environments or its schedule exclude dispatches nothing.
//! An error from a listener makes `schedule:run` fail, but it doesn't stop any task.
//!
//! ```
//! use laravel::Application;
//! use laravel::event::Event;
//! use laravel::schedule::events::ScheduledTaskFailed;
//!
//! Application::configure().with_events(|events, _| {
//!     events.listen(|event: Event<ScheduledTaskFailed>| async move {
//!         let result = &event.result;
//!
//!         tracing::error!(task = %result.task.name, error = ?result.error, "Scheduled task failed");
//!     });
//! });
//! ```

use super::{TaskInfo, TaskResult};

/// Dispatched before a task's `before` callbacks and the task itself run.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ScheduledTaskStarting {
    /// The task about to run.
    pub task: TaskInfo,
}

/// Dispatched after a task and its hooks finish, whether the task succeeded or failed.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ScheduledTaskFinished {
    /// How the task ended, including its hooks' errors.
    pub result: TaskResult,
}

/// Dispatched when a due task doesn't run because a `when` or `skip` predicate excluded it,
/// another server claimed it with [`on_one_runner`](super::Task::on_one_runner), or an earlier
/// run holds its overlap lock.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ScheduledTaskSkipped {
    /// The task that didn't run.
    pub task: TaskInfo,
}

/// Dispatched when a task, one of its predicates or hooks, or a cache lock fails.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ScheduledTaskFailed {
    /// How the task ended, including the error.
    pub result: TaskResult,
}
