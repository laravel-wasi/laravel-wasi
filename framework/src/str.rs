//! String helpers, random strings, and identifiers.
//!
//! Applications often turn a post's title into a slug, a model's name into a table name, or a
//! long comment into a preview. [`Str`] adds those helpers as methods on every string, and this
//! module's functions make random strings, passwords, UUIDs, and ULIDs:
//!
//! ```
//! use laravel::str::Str;
//!
//! assert_eq!("userName".snake(), "user_name");
//! assert_eq!("user_name".studly(), "UserName");
//! assert_eq!("Hello World!".slug(), "hello-world");
//! assert_eq!(Str::kebab("userName"), "user-name");
//! assert_eq!("photo".plural(), "photos");
//!
//! let token = laravel::str::random(40);
//! ```
//!
//! [`Str`] is in the [prelude](crate::prelude) too, and works on `String`s
//! through `&str`. See [Strings](https://github.com/laravel/rust-framework/blob/0.x/docs/strings.md).

#[doc(inline)]
pub use laravel_core::str::{Str, Ulid, Uuid, password, random, ulid, uuid, uuid7};
