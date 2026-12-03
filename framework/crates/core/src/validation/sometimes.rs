use std::fmt;
use std::marker::PhantomData;

use serde::de::{self, Deserialize, Deserializer, Visitor};

/// An input field that the request may leave out, for a form or API that sends only the fields it
/// changes.
///
/// A field that the request leaves out is [`Missing`](Self::Missing), and a field that it sends is
/// [`Present`](Self::Present). A `Sometimes<Option<T>>` field holds `Present(None)` when the request
/// sends `null`, or sends an empty text input that `ConvertEmptyStringsToNull` turns into `null`.
///
/// A [`Fill`](crate::model::Fill) struct skips a `Missing` field, so an update keeps the column's
/// value and a create leaves the column to its database default. Validation skips every rule of a
/// missing field, including `required`.
///
/// [`Valid`](super::Valid), [`Json`](crate::http::Json), and
/// [`Request::parse`](crate::http::Request::parse) decode a field the request leaves out as
/// `Missing`. Other deserializers, such as `serde_json`, need `#[serde(default)]` on the field.
/// [`#[laravel::input]`](crate::input) adds that attribute for you.
///
/// ```
/// use laravel::validation::{Sometimes, Valid, Validate};
/// use serde::Deserialize;
///
/// #[derive(Deserialize, Validate)]
/// #[validate(anyone)]
/// pub struct EditProfile {
///     #[validate(required, max_length(255))]
///     pub name: Sometimes<String>,
///     #[validate(max_length(1000))]
///     pub bio: Sometimes<Option<String>>,
/// }
///
/// async fn update(Valid(input): Valid<EditProfile>) -> &'static str {
///     match input.bio {
///         Sometimes::Missing => "Kept the bio",
///         Sometimes::Present(None) => "Removed the bio",
///         Sometimes::Present(Some(_)) => "Saved the bio",
///     }
/// }
/// ```
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Sometimes<T> {
    /// The request left the field out.
    #[default]
    Missing,
    /// The request sent the field.
    Present(T),
}

impl<T> Sometimes<T> {
    /// Returns the value the request sent, or `None` when it left the field out.
    pub const fn present(&self) -> Option<&T> {
        match self {
            Self::Missing => None,
            Self::Present(value) => Some(value),
        }
    }

    /// Returns whether the request left the field out.
    pub const fn is_missing(&self) -> bool {
        matches!(self, Self::Missing)
    }
}

impl<T> Sometimes<Option<T>> {
    /// Returns whether the request sent `null`, which clears the column that the field fills.
    pub const fn is_null(&self) -> bool {
        matches!(self, Self::Present(None))
    }
}

// A newtype struct, so the framework's decoder can offer a left-out field, which decodes as `Missing`...
// Other deserializers visit the value, which decodes as `Present`...
impl<'de, T: Deserialize<'de>> Deserialize<'de> for Sometimes<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct SometimesVisitor<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for SometimesVisitor<T> {
            type Value = Sometimes<T>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a value")
            }

            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(Sometimes::Missing)
            }

            fn visit_newtype_struct<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
                T::deserialize(deserializer).map(Sometimes::Present)
            }
        }

        deserializer.deserialize_newtype_struct("Sometimes", SometimesVisitor(PhantomData))
    }
}
