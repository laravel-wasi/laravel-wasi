/// The kind of process that runs the application: the server, a queue worker, or a long-running
/// command that runs [ticks](crate::task::Ticks).
///
/// Read it anywhere in the application with [`host`], or from code that holds the application
/// with [`Application::host`](crate::Application::host). A tick's
/// [`when`](crate::task::Tick::when) condition receives it.
///
/// ```
/// use laravel::foundation::{self, Host};
///
/// # async fn example() {
/// match foundation::host() {
///     Some(Host::Server) => {}
///     Some(Host::Worker { connection, queues }) => {}
///     Some(Host::Command(name)) => {}
///     None => {} // A one-off command, or a test.
/// }
///
/// if foundation::host().is_some_and(|host| host.is_worker()) {
///     // ...
/// }
/// # }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Host {
    /// The `serve` command, or [`Application::serve`](crate::Application::serve).
    Server,
    /// The `queue:work` command.
    Worker {
        /// The queue connection the worker processes, such as `redis`.
        connection: String,
        /// The queues the worker processes, in priority order.
        queues: Vec<String>,
    },
    /// A command with the `with_ticks` option of [`command`](crate::console::command), such as
    /// `feeds:watch`.
    Command(String),
}

impl Host {
    /// Whether the process is the server.
    #[must_use]
    pub const fn is_server(&self) -> bool {
        matches!(self, Self::Server)
    }

    /// Whether the process is a queue worker, for any connection and queues.
    #[must_use]
    pub const fn is_worker(&self) -> bool {
        matches!(self, Self::Worker { .. })
    }

    /// Whether the process is a long-running command that runs ticks, whatever its name.
    #[must_use]
    pub const fn is_command(&self) -> bool {
        matches!(self, Self::Command(_))
    }
}
