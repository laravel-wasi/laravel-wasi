use std::fmt;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// A token that names the type of the values it takes.
///
/// A typed token keeps the wait and the code that resumes it from disagreeing about the value's
/// type. Define the token once, such as in a function next to the workflow, and use it on both
/// sides:
///
/// ```no_run
/// use laravel::workflow::{self, Run, Token};
///
/// #[derive(serde::Serialize, serde::Deserialize)]
/// pub enum Decision {
///     Approved,
///     Rejected,
/// }
///
/// pub fn decision(expense_id: i64) -> Token<Decision> {
///     Token::new(format!("expenses.{expense_id}.decision"))
/// }
///
/// # async fn example(run: &Run) -> laravel::Result<()> {
/// // In the workflow...
/// let decided = run.wait_for(decision(7)).await?;
///
/// // In a controller...
/// workflow::resume(decision(7), Decision::Approved).await?;
/// # Ok(()) }
/// ```
///
/// Resuming a typed token with a value of another type doesn't compile:
///
/// ```compile_fail
/// # use laravel::workflow::{self, Token};
/// # #[derive(serde::Serialize, serde::Deserialize)] pub enum Decision { Approved }
/// # async fn example() -> laravel::Result<()> {
/// let decision: Token<Decision> = Token::new("expenses.7.decision");
/// workflow::resume(decision, "approved").await?;
/// # Ok(()) }
/// ```
///
/// A string converts into a token of any type, so `run.wait_for::<Decision>("expenses.7.decision")`
/// and `workflow::resume("expenses.7.decision", Decision::Approved)` also work. With a string, the
/// run checks the type only when it decodes the value. A token serializes as its string, so a
/// workflow struct or a model may hold one.
pub struct Token<T> {
    name: String,
    value: PhantomData<fn() -> T>,
}

impl<T> Token<T> {
    /// Create a token with this name, such as `expenses.7.decision`.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            value: PhantomData,
        }
    }

    /// The token's name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.name
    }
}

impl<T> From<String> for Token<T> {
    fn from(name: String) -> Self {
        Self::new(name)
    }
}

impl<T> From<&str> for Token<T> {
    fn from(name: &str) -> Self {
        Self::new(name)
    }
}

impl<T> From<&String> for Token<T> {
    fn from(name: &String) -> Self {
        Self::new(name.as_str())
    }
}

impl<T> From<&Self> for Token<T> {
    fn from(token: &Self) -> Self {
        token.clone()
    }
}

impl<T> From<Token<T>> for String {
    fn from(token: Token<T>) -> Self {
        token.name
    }
}

impl<T> From<&Token<T>> for String {
    fn from(token: &Token<T>) -> Self {
        token.name.clone()
    }
}

impl<T> AsRef<str> for Token<T> {
    fn as_ref(&self) -> &str {
        &self.name
    }
}

impl<T> Clone for Token<T> {
    fn clone(&self) -> Self {
        Self::new(self.name.clone())
    }
}

impl<T> PartialEq for Token<T> {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
    }
}

impl<T> Eq for Token<T> {}

impl<T> Hash for Token<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.name.hash(state);
    }
}

impl<T> fmt::Debug for Token<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Token").field(&self.name).finish()
    }
}

impl<T> fmt::Display for Token<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name)
    }
}

impl<T> Serialize for Token<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.name)
    }
}

impl<'de, T> Deserialize<'de> for Token<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(Self::new)
    }
}
