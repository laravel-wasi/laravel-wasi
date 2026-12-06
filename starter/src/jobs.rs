use laravel::mail::{self, Message};
use laravel::queue::Queueable;

/// Sends a welcome email to a newly registered user through the configured mailer.
#[derive(Queueable)]
pub struct SendWelcomeEmail {
    pub name: String,
    pub email: String,
}

#[laravel::queue::job(name = "starter.welcome_email")]
impl SendWelcomeEmail {
    async fn handle(self) -> laravel::Result<()> {
        let message = Message::new()
            .subject(format!("Welcome to Laravel WASI, {}!", self.name))
            .text(format!(
                "Hi {}, thanks for registering with {}.",
                self.name,
                laravel::config().app.name,
            ));

        mail::to(self.email.as_str()).send(message).await?;
        Ok(())
    }
}
