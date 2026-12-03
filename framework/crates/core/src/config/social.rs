//! The `social` configuration section, which holds the OAuth clients that
//! [social login](crate::auth::social) uses for each provider.

use std::collections::BTreeMap;
use std::fmt;

use super::{Env, Section};

/// Each social login provider's OAuth client, and the settings of the built-in providers.
///
/// A provider reads its client from variables named after it: the `gitlab` provider reads
/// `GITLAB_CLIENT_ID`, `GITLAB_CLIENT_SECRET`, and `GITLAB_REDIRECT_URI`. A `-` in the name reads
/// as `_`, so `github-enterprise` reads `GITHUB_ENTERPRISE_CLIENT_ID`. A provider is configured
/// only when both its client ID and its client secret are set.
///
/// | Field | Variables | Default |
/// | --- | --- | --- |
/// | `clients` | `{PROVIDER}_CLIENT_ID`, `{PROVIDER}_CLIENT_SECRET`, `{PROVIDER}_REDIRECT_URI` | None |
/// | `github_url` | `GITHUB_URL` | `https://github.com` |
/// | `microsoft_tenant` | `MICROSOFT_TENANT` | `common` |
///
/// The `Debug` output never includes a secret.
///
/// ```
/// use laravel::config::Env;
/// use laravel::config::social::Social;
///
/// let social = Social::from_env(&Env::from_iter([
///     ("GITHUB_CLIENT_ID", "Iv1.8a61f9b3a7aba766"),
///     ("GITHUB_CLIENT_SECRET", "secret"),
///     ("GITLAB_CLIENT_ID", "4f2c"),
///     ("GITLAB_CLIENT_SECRET", "secret"),
/// ]));
///
/// assert_eq!(social.client("github").unwrap().client_id, "Iv1.8a61f9b3a7aba766");
/// assert_eq!(social.client("gitlab").unwrap().client_id, "4f2c");
/// assert!(social.client("google").is_none());
/// assert_eq!(social.microsoft_tenant, "common");
/// ```
#[derive(Debug, Clone, Section)]
pub struct Social {
    /// The OAuth clients, by provider name with each `-` written as `_`, such as `github` or
    /// `github_enterprise`. [`client`](Self::client) looks one up by the provider's name.
    #[env(with = clients_from_env)]
    pub clients: BTreeMap<String, Credentials>,
    /// The GitHub server that the `github` provider logs users in with. Set it to a GitHub
    /// Enterprise Server's address, or to a mock's in browser tests. The provider then reads
    /// profiles from the server's API at `/api/v3`.
    #[env("GITHUB_URL", default = "https://github.com")]
    pub github_url: String,
    /// The Microsoft tenant that users log in through. Use `common` for work and personal
    /// accounts, `organizations` for work accounts, `consumers` for personal accounts, or a
    /// tenant's ID or domain.
    #[env("MICROSOFT_TENANT", default = "common")]
    pub microsoft_tenant: String,
}

impl Social {
    /// Returns the provider's OAuth client, or `None` when its client ID or secret isn't set.
    #[must_use]
    pub fn client(&self, provider: &str) -> Option<&Credentials> {
        self.clients.get(&key(provider))
    }

    /// The prefix of the variables that the provider reads its client from, such as `GITLAB`.
    #[must_use]
    pub fn env_prefix(provider: &str) -> String {
        key(provider).to_ascii_uppercase()
    }
}

/// Every pair of `{PROVIDER}_CLIENT_ID` and `{PROVIDER}_CLIENT_SECRET` variables becomes a client.
fn clients_from_env(env: &Env) -> Option<BTreeMap<String, Credentials>> {
    let clients: BTreeMap<_, _> = env
        .keys()
        .filter_map(|key| key.strip_suffix("_CLIENT_ID"))
        .filter(|prefix| !prefix.is_empty())
        .filter_map(|prefix| Some((prefix.to_ascii_lowercase(), Credentials::from_env(env, prefix)?)))
        .collect();

    (!clients.is_empty()).then_some(clients)
}

fn key(provider: &str) -> String {
    provider.to_ascii_lowercase().replace('-', "_")
}

/// One provider's OAuth client.
#[derive(Clone)]
pub struct Credentials {
    /// The client ID, read from `{PROVIDER}_CLIENT_ID`.
    pub client_id: String,
    /// The client secret, read from `{PROVIDER}_CLIENT_SECRET`. The `Debug` output never includes
    /// it.
    pub client_secret: String,
    /// The callback URL registered with the provider, read from `{PROVIDER}_REDIRECT_URI`. A path,
    /// such as `/login/google/callback`, is relative to the application's URL. When it's `None`,
    /// the callback URL is `/auth/{provider}/callback`.
    pub redirect: Option<String>,
}

impl Credentials {
    /// Reads the client from `{prefix}_CLIENT_ID`, `{prefix}_CLIENT_SECRET`, and
    /// `{prefix}_REDIRECT_URI`, or returns `None` when the ID or secret isn't set.
    pub fn from_env(env: &Env, prefix: &str) -> Option<Self> {
        Some(Self {
            client_id: env.get(&format!("{prefix}_CLIENT_ID"))?,
            client_secret: env.get(&format!("{prefix}_CLIENT_SECRET"))?,
            redirect: env.get(&format!("{prefix}_REDIRECT_URI")),
        })
    }
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials")
            .field("client_id", &self.client_id)
            .field("client_secret", &"[redacted]")
            .field("redirect", &self.redirect)
            .finish()
    }
}
