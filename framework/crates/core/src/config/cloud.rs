//! The `cloud` configuration section, which [Laravel Cloud](https://cloud.laravel.com) sets.

use super::Section;

/// Where the application sends Laravel Cloud its log lines and events.
///
/// Laravel Cloud sets these variables, so an application doesn't set them itself.
///
/// | Field | Variable | Default |
/// | --- | --- | --- |
/// | `socket` | `LARAVEL_CLOUD_LOG_SOCKET` | `unix:///tmp/cloud-init.sock` |
///
/// The [`laravel-cloud-socket`](super::logging::LogChannel::laravel_cloud_socket) log channel
/// writes JSON log lines to this socket.
#[derive(Debug, Clone, PartialEq, Eq, Section)]
pub struct Cloud {
    /// The socket where Laravel Cloud receives log lines and events, such as
    /// `unix:///tmp/cloud-init.sock` or `tcp://127.0.0.1:9000`.
    #[env("LARAVEL_CLOUD_LOG_SOCKET", default = "unix:///tmp/cloud-init.sock")]
    pub socket: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Env;

    #[test]
    fn socket_defaults_and_reads_from_the_environment() {
        assert_eq!(Cloud::from_env(&Env::default()).socket, "unix:///tmp/cloud-init.sock");

        let env = Env::from_iter([("LARAVEL_CLOUD_LOG_SOCKET", "tcp://127.0.0.1:9000")]);
        assert_eq!(Cloud::from_env(&env).socket, "tcp://127.0.0.1:9000");
    }
}
