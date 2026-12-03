//! The parts of the database that the context carries: the open transaction, the default connection, and routing between readers and the writer.

pub mod callbacks;
pub mod defaults;
pub mod routing;

#[doc(hidden)]
pub use sqlx;

/// Implement SQLx's `Type`, `Encode` and `Decode` for a newtype over a `String`, as text.
#[doc(hidden)]
#[macro_export]
macro_rules! __sqlx_text_newtype {
    ($type:ty) => {
        impl<DB: $crate::db::sqlx::Database> $crate::db::sqlx::Type<DB> for $type
        where
            String: $crate::db::sqlx::Type<DB>,
        {
            fn type_info() -> DB::TypeInfo {
                <String as $crate::db::sqlx::Type<DB>>::type_info()
            }

            fn compatible(ty: &DB::TypeInfo) -> bool {
                <String as $crate::db::sqlx::Type<DB>>::compatible(ty)
            }
        }

        impl<'q, DB: $crate::db::sqlx::Database> $crate::db::sqlx::Encode<'q, DB> for $type
        where
            String: $crate::db::sqlx::Encode<'q, DB>,
        {
            fn encode_by_ref(
                &self,
                buffer: &mut DB::ArgumentBuffer,
            ) -> Result<$crate::db::sqlx::encode::IsNull, $crate::db::sqlx::error::BoxDynError> {
                <String as $crate::db::sqlx::Encode<'q, DB>>::encode_by_ref(&self.0, buffer)
            }
        }

        impl<'r, DB: $crate::db::sqlx::Database> $crate::db::sqlx::Decode<'r, DB> for $type
        where
            String: $crate::db::sqlx::Decode<'r, DB>,
        {
            fn decode(value: DB::ValueRef<'r>) -> Result<Self, $crate::db::sqlx::error::BoxDynError> {
                <String as $crate::db::sqlx::Decode<'r, DB>>::decode(value).map(Self)
            }
        }
    };
}
