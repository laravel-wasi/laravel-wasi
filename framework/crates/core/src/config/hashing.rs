//! The `hashing` configuration section.

use std::str::FromStr;

use super::{Env, Section};

/// The cost of password hashing.
///
/// [`Hashing::from_env`] reads the section from the environment:
///
/// ```
/// use laravel::config::Env;
/// use laravel::config::hashing::Hashing;
///
/// let hashing = Hashing::from_env(&Env::from_iter([("BCRYPT_ROUNDS", "13")]));
///
/// assert_eq!(hashing.rounds, 13);
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Section)]
pub struct Hashing {
    /// The bcrypt cost, read from `BCRYPT_ROUNDS`. Each extra round doubles the time a hash
    /// takes. The rounds must be between 4 and 31. A value outside that range stops the
    /// application from starting, whether it comes from `BCRYPT_ROUNDS` or from code.
    #[env(with = rounds_from_env, default = 12)]
    pub rounds: u32,
}

fn rounds_from_env(env: &Env) -> Option<u32> {
    env.get::<Rounds>("BCRYPT_ROUNDS").map(|rounds| rounds.0)
}

struct Rounds(u32);

impl FromStr for Rounds {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let rounds: u32 = value.parse().map_err(|error| format!("{error}"))?;

        crate::hash::valid_rounds(rounds).map(Self)
    }
}
