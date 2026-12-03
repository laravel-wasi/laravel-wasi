/// One or more notifiables.
///
/// This may be a reference to one notifiable, a slice or `Vec` of notifiables, a `Vec` of
/// references, an `Authenticated` user, or a loaded relationship.
///
/// ```no_run
/// use laravel::auth::Authenticated;
/// use laravel::mail::{Address, Message};
/// use laravel::notification::{self, Mail, Notification, ReceivesMail, ToMail};
///
/// # pub struct User { pub email: String, pub admin: bool }
/// # impl ReceivesMail for User {
/// #     fn mail_address(&self) -> Option<Address> { Some(Address::new(&self.email)) }
/// # }
/// # struct Deployed;
/// # impl Notification<User> for Deployed { type Channels = Mail; }
/// # impl ToMail<User> for Deployed {
/// #     fn mail(&self, _: &User) -> laravel::Result<impl laravel::mail::Mailable> { Ok(Message::new()) }
/// # }
/// # async fn example(user: Authenticated<User>, team: Vec<User>) -> laravel::Result<()> {
/// notification::to(&user).send(Deployed).await?;
/// notification::to(&team).send(Deployed).await?;
/// notification::to(&team[1..]).send(Deployed).await?;
/// notification::to(team.iter().filter(|user| user.admin).collect::<Vec<_>>()).send(Deployed).await?;
/// # Ok(()) }
/// ```
pub trait Notifiables<'a, N> {
    /// The notifiables, in order.
    fn into_notifiables(self) -> Vec<&'a N>;
}

impl<'a, N> Notifiables<'a, N> for &'a N {
    fn into_notifiables(self) -> Vec<&'a N> {
        vec![self]
    }
}

impl<'a, N> Notifiables<'a, N> for &'a [N] {
    fn into_notifiables(self) -> Vec<&'a N> {
        self.iter().collect()
    }
}

impl<'a, N> Notifiables<'a, N> for &'a Vec<N> {
    fn into_notifiables(self) -> Vec<&'a N> {
        self.iter().collect()
    }
}

impl<'a, N> Notifiables<'a, N> for Vec<&'a N> {
    fn into_notifiables(self) -> Vec<&'a N> {
        self
    }
}
