//! `#[factory(User)]`: an application's factory of a model, with the factory's methods and the
//! model's `factory()`.

use proc_macro2::TokenStream;
use quote::quote;
use syn::{Fields, ItemStruct, Path};

pub(crate) fn expand(model: Path, item: ItemStruct) -> syn::Result<TokenStream> {
    if !matches!(item.fields, Fields::Unit) {
        return Err(syn::Error::new_spanned(
            &item.fields,
            "`#[factory]` goes on a unit struct, such as `pub struct UserFactory;`; it adds the fields itself",
        ));
    }
    crate::without_generics(&item.generics, "`#[factory]` requires a struct")?;

    let ItemStruct { attrs, vis, ident, .. } = &item;
    let laravel = quote!(::laravel::model);
    let create = quote!(<#model as #laravel::Model>::Create);
    let factory_doc = format!(
        "A factory of `{}` models, from [`{ident}`]'s definition.",
        quote!(#model)
    );

    Ok(quote! {
        #(#attrs)*
        #[derive(Clone, Debug)]
        #vis struct #ident(#laravel::Factory<#model>);

        impl #model {
            #[doc = #factory_doc]
            #vis fn factory() -> #ident {
                #ident(#laravel::Factory::__new(|__laravel_fake: &mut #laravel::Faker| {
                    #laravel::IntoCreate::__into_create(
                        #ident::definition(__laravel_fake),
                        ::core::panic::Location::caller(),
                    )
                }))
            }
        }

        impl #ident {
            /// Change how each row is created, after the definition and the earlier states.
            ///
            /// The closure receives the create builder and the `Faker`.
            #vis fn state(
                self,
                state: impl ::core::ops::Fn(#create, &mut #laravel::Faker) -> #create
                    + ::core::marker::Send
                    + ::core::marker::Sync
                    + 'static,
            ) -> Self {
                Self(self.0.state(state))
            }

            /// Create `children` along with each row, through `relation`.
            ///
            /// # Panics
            /// Panics in the same cases as `Factory::has`.
            #[track_caller]
            #vis fn has<R, Q, C>(self, relation: R, children: C) -> Self
            where
                R: ::core::ops::Fn(&#model) -> Q + ::core::marker::Copy + ::core::marker::Send + ::core::marker::Sync + 'static,
                Q: #laravel::ChildrenQuery<#model>,
                C: #laravel::IntoChildren<#model, Q>,
            {
                Self(self.0.has(relation, children))
            }

            /// Give each row `parent` through `relation`.
            ///
            /// `relation` is a `#[belongs_to]` or `#[morph_to]` relation.
            ///
            /// # Panics
            /// Panics in the same cases as `Factory::for_`.
            #[track_caller]
            #vis fn for_<R, Q, P>(self, relation: R, parent: P) -> Self
            where
                R: ::core::ops::Fn(&#model) -> Q + ::core::marker::Copy + ::core::marker::Send + ::core::marker::Sync + 'static,
                Q: #laravel::ParentQuery<#model, P>,
            {
                Self(self.0.for_(relation, parent))
            }

            /// Reuse `models` instead of creating a new parent of their type for each row.
            #vis fn recycle<N: #laravel::Model>(self, models: impl #laravel::IntoModels<N>) -> Self {
                Self(self.0.recycle(models))
            }

            /// Run `callback` with each model the factory creates.
            #vis fn after_creating<F, Fut>(self, callback: F) -> Self
            where
                F: ::core::ops::Fn(#model) -> Fut + ::core::marker::Send + ::core::marker::Sync + 'static,
                Fut: ::core::future::Future<Output = ::laravel::Result<()>> + ::core::marker::Send + 'static,
            {
                Self(self.0.after_creating(callback))
            }

            /// Create `count` rows together.
            #vis fn count(self, count: usize) -> #laravel::Many<#model> {
                self.0.count(count)
            }

            /// Start creating one row.
            ///
            /// Await the returned builder to create the row, or call a setter on it first.
            #[track_caller]
            #vis fn create(self) -> #create {
                self.0.create()
            }
        }

        impl #laravel::IntoParent<#model> for #ident {
            fn __parent(self) -> #laravel::Parent<#model> {
                self.0.__parent()
            }
        }

        impl<__E> #laravel::IntoMorphParent<__E> for #ident
        where
            __E: #laravel::Morph + #laravel::Variant<#model> + ::core::convert::From<#model>,
        {
            fn __morph_parent(self) -> #laravel::MorphParent<__E> {
                #laravel::MorphParent::__of(self.0.__parent())
            }
        }

        impl<__E> #laravel::ForMorph<__E> for #ident
        where
            __E: #laravel::Morph + #laravel::Variant<#model> + ::core::convert::From<#model>,
        {
            fn __for_morph(self) -> #laravel::MorphShared<__E> {
                #laravel::__for_morph::<__E, #model>(self)
            }
        }

        impl #laravel::ForParent<#model> for #ident {
            fn __for_parent(self) -> #laravel::Shared<#model> {
                #laravel::ForParent::__for_parent(self.0)
            }
        }

        impl<P: #laravel::Model + #laravel::__Has<#model>> #laravel::IntoChildren<P, ::laravel::db::Builder<#model>>
            for #ident
        {
            fn __children(self) -> #laravel::Children<#model> {
                #laravel::IntoChildren::<P, ::laravel::db::Builder<#model>>::__children(self.0)
            }
        }

        impl<P: #laravel::Model, J: #laravel::JoinItem<#model>> #laravel::IntoChildren<P, #laravel::ManyToMany<P, #model, J>> for #ident {
            fn __children(self) -> #laravel::Children<#model> {
                #laravel::IntoChildren::<P, #laravel::ManyToMany<P, #model, J>>::__children(self.0)
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_factory_is_a_unit_struct_without_generics() {
        for (input, message) in [
            ("struct UserFactory { name: String }", "goes on a unit struct"),
            ("struct UserFactory(String);", "goes on a unit struct"),
        ] {
            let error = expand(syn::parse_str("User").unwrap(), syn::parse_str(input).unwrap())
                .unwrap_err()
                .to_string();
            assert!(error.contains(message), "{input}: {error}");
        }
    }
}
