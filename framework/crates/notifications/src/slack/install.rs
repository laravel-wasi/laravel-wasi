use std::fmt;

use serde::Deserialize;
use url::Url;

use super::channel::{CLIENT, failed};
use crate::Result;
use crate::http::client;

const AUTHORIZE_URL: &str = "https://slack.com/oauth/v2/authorize";
const ACCESS_URL: &str = "https://slack.com/api/oauth.v2.access";

/// The OAuth credentials and workspace details returned by [`install`] after a workspace adds your
/// Slack app.
///
/// The `Debug` output never includes `bot_token`.
#[derive(Clone, PartialEq, Eq)]
pub struct Installation {
    /// The bot token that authorizes API calls to the workspace. Pass it to
    /// [`Route::token`](super::Route::token) and store it encrypted at rest.
    pub bot_token: String,
    /// Your app's bot user ID in the workspace.
    pub bot_user_id: String,
    /// The Slack ID of the workspace that installed the app.
    pub team_id: String,
    /// The display name of the workspace.
    pub team_name: String,
    /// The OAuth scopes granted to `bot_token`, such as `"chat:write"`.
    pub scopes: Vec<String>,
    /// The incoming webhook created on Slack's consent screen when the app requested the
    /// `incoming-webhook` scope.
    pub webhook: Option<Webhook>,
}

impl fmt::Debug for Installation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Installation")
            .field("bot_token", &"[redacted]")
            .field("bot_user_id", &self.bot_user_id)
            .field("team_id", &self.team_id)
            .field("team_name", &self.team_name)
            .field("scopes", &self.scopes)
            .field("webhook", &self.webhook)
            .finish()
    }
}

/// An incoming webhook created during a Slack OAuth installation.
///
/// The `Debug` output never includes `url`.
#[derive(Clone, PartialEq, Eq)]
pub struct Webhook {
    /// The Slack channel ID, such as `"C0123ABCDEF"`.
    pub channel_id: String,
    /// The channel name, such as `"#deploys"`.
    pub channel: String,
    /// The URL that posts messages directly to the channel without a bot token.
    pub url: String,
}

impl fmt::Debug for Webhook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Webhook")
            .field("channel_id", &self.channel_id)
            .field("channel", &self.channel)
            .field("url", &"[redacted]")
            .finish()
    }
}

/// Builds Slack's OAuth consent URL for the requested bot scopes.
///
/// After the user approves your app, Slack redirects back to your app's redirect URL with `state`
/// and an authorization code to pass to [`install`]. Pass a random `state` value stored in the
/// session and verify it in your callback to prevent CSRF.
///
/// ```no_run
/// use laravel::prelude::*;
/// use laravel::slack;
///
/// pub async fn connect(session: Session) -> laravel::Result<Redirect> {
///     let state = laravel::str::random(40);
///
///     session.put("slack_state", &state);
///
///     Ok(Redirect::to(slack::authorize_url(
///         &state,
///         ["chat:write", "incoming-webhook"],
///     )?))
/// }
/// ```
///
/// # Errors
///
/// Returns an error if `SLACK_CLIENT_ID` isn't configured or is empty.
///
/// # Panics
///
/// Panics if called outside an application context.
#[track_caller]
pub fn authorize_url<S: AsRef<str>>(state: &str, scopes: impl IntoIterator<Item = S>) -> Result<String> {
    let config = crate::config();
    let Some(client_id) = config.slack.client_id.as_deref().filter(|id| !id.is_empty()) else {
        return Err(crate::error::fail(
            "slack::authorize_url needs your Slack app's client ID; set `SLACK_CLIENT_ID`",
        ));
    };

    let scope = scopes
        .into_iter()
        .map(|scope| scope.as_ref().to_owned())
        .collect::<Vec<_>>()
        .join(",");

    let mut url = Url::parse(AUTHORIZE_URL).expect("Slack's OAuth authorize URL is valid");
    url.query_pairs_mut()
        .append_pair("client_id", client_id)
        .append_pair("scope", &scope)
        .append_pair("state", state);

    Ok(url.into())
}

/// Exchanges an OAuth authorization code from Slack's consent screen for a workspace
/// [`Installation`] via `oauth.v2.access`.
///
/// ```no_run
/// use laravel::slack;
///
/// # async fn finish(code: &str) -> laravel::Result<()> {
/// let installation = slack::install(code).await?;
/// let _token = installation.bot_token;
/// # Ok(())
/// # }
/// ```
///
/// # Errors
///
/// Returns an error if `SLACK_CLIENT_ID` or `SLACK_CLIENT_SECRET` isn't configured, if the HTTP
/// request fails, if Slack responds with a non-2xx status or `ok: false`, or if the response
/// cannot be decoded.
///
/// # Panics
///
/// Panics if called outside an application context.
pub async fn install(code: &str) -> Result<Installation> {
    let config = crate::config();
    let client_id = config.slack.client_id.as_deref().filter(|id| !id.is_empty());
    let client_secret = config
        .slack
        .client_secret
        .as_deref()
        .filter(|secret| !secret.is_empty());
    let (Some(client_id), Some(client_secret)) = (client_id, client_secret) else {
        return Err(crate::error::fail(
            "slack::install needs your Slack app's credentials; set `SLACK_CLIENT_ID` and `SLACK_CLIENT_SECRET`",
        ));
    };

    let response = CLIENT
        .post(ACCESS_URL)
        .form([
            ("code", code),
            ("client_id", client_id),
            ("client_secret", client_secret),
        ])
        .timeout(config.slack.timeout)
        .send()
        .await
        .map_err(|error| failed(error, "couldn't reach Slack to install the app"))?;
    if !response.successful() {
        let reason = format!(
            "Slack refused the installation with HTTP {}",
            response.status().as_u16()
        );
        return Err(failed(client::Error::Status(Box::new(response)), reason));
    }

    #[derive(Deserialize)]
    struct Answer {
        ok: bool,
        error: Option<String>,
        #[serde(default)]
        access_token: String,
        #[serde(default)]
        scope: String,
        #[serde(default)]
        bot_user_id: String,
        #[serde(default)]
        team: Team,
        incoming_webhook: Option<IncomingWebhook>,
    }

    #[derive(Default, Deserialize)]
    struct Team {
        #[serde(default)]
        id: String,
        #[serde(default)]
        name: String,
    }

    #[derive(Deserialize)]
    struct IncomingWebhook {
        #[serde(default)]
        channel_id: String,
        #[serde(default)]
        channel: String,
        #[serde(default)]
        url: String,
    }

    let answer: Answer = response
        .json()
        .map_err(|error| failed(error, "Slack's answer doesn't decode"))?;
    if !answer.ok {
        let reason = match answer.error.as_deref().filter(|error| !error.is_empty()) {
            Some(error) => format!("Slack refused the installation: {error}"),
            None => "Slack refused the installation".to_owned(),
        };
        return Err(crate::error::fail(reason));
    }
    if answer.access_token.is_empty() {
        return Err(crate::error::fail("Slack's answer had no `access_token`"));
    }

    let scopes = answer
        .scope
        .split(',')
        .filter(|scope| !scope.is_empty())
        .map(str::to_owned)
        .collect();
    let webhook = answer.incoming_webhook.map(|webhook| Webhook {
        channel_id: webhook.channel_id,
        channel: webhook.channel,
        url: webhook.url,
    });

    Ok(Installation {
        bot_token: answer.access_token,
        bot_user_id: answer.bot_user_id,
        team_id: answer.team.id,
        team_name: answer.team.name,
        scopes,
        webhook,
    })
}
