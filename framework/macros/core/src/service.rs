use proc_macro2::{Span, TokenStream};
use quote::{quote, quote_spanned};
use syn::parse::{Parse, ParseStream, Parser};
use syn::spanned::Spanned;
use syn::{Fields, FnArg, Item, ItemFn, ItemStruct, ReturnType, Type};

use crate::syntax;

/// Whether a service is built once and shared, or anew on every resolution.
#[derive(Clone, Copy)]
pub(crate) enum Lifetime {
    Singleton,
    Transient,
}

impl Lifetime {
    fn attribute(self) -> &'static str {
        match self {
            Self::Singleton => "singleton",
            Self::Transient => "bind",
        }
    }
}

/// The function or struct that `#[singleton]` or `#[bind]` registers.
pub(crate) enum ServiceItem {
    Function(ItemFn),
    Struct(ItemStruct),
}

impl Parse for ServiceItem {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        match input.parse()? {
            Item::Fn(function) => Ok(Self::Function(function)),
            Item::Struct(item) => Ok(Self::Struct(item)),
            item => Err(syn::Error::new_spanned(item, "expected a function or a struct")),
        }
    }
}

pub(crate) fn expand(args: TokenStream, item: ServiceItem, lifetime: Lifetime) -> syn::Result<TokenStream> {
    let contracts = contracts(args)?;

    match item {
        ServiceItem::Function(function) => expand_function(function, &contracts, lifetime),
        ServiceItem::Struct(item) => expand_struct(item, &contracts, lifetime),
    }
}

fn contracts(args: TokenStream) -> syn::Result<Vec<Type>> {
    let mut contracts = Vec::new();
    syn::meta::parser(|meta| {
        if meta.path.is_ident("as") {
            contracts.push(meta.value()?.parse()?);
            Ok(())
        } else {
            Err(meta.error("expected `as = dyn Trait`"))
        }
    })
    .parse2(args)?;

    Ok(contracts)
}

fn expand_function(function: ItemFn, contracts: &[Type], lifetime: Lifetime) -> syn::Result<TokenStream> {
    let signature = &function.sig;
    syntax::require_async(
        signature,
        format!(
            "`{}` requires a safe async function without generic parameters",
            lifetime.attribute()
        ),
    )?;
    if matches!(signature.output, ReturnType::Default) {
        return Err(syn::Error::new_spanned(
            signature,
            "a service function returns `laravel::Result<T>`, where `T` is the service",
        ));
    }

    let mut dependencies = Vec::new();
    for input in &signature.inputs {
        let FnArg::Typed(argument) = input else {
            return Err(syn::Error::new_spanned(input, "a service function can't take `self`"));
        };
        dependencies.push(dependency(&argument.ty));
    }

    let name = &signature.ident;
    // The attribute's hygiene at the return type, where rustc reports the mismatch without suggesting an edit...
    let output = Span::call_site().located_at(syntax::output_span(signature));
    let build = quote_spanned! {output=>
        let __laravel_service = #name(#(#dependencies),*).await;
        let __laravel_service: ::laravel::Result<_> = __laravel_service;
        __laravel_service
    };
    let register = register(build, contracts, lifetime);

    Ok(quote! {
        #function
        ::laravel::__inventory::submit! {
            ::laravel::container::__Registration {
                crate_name: ::core::env!("CARGO_CRATE_NAME"),
                name: || ::std::any::type_name_of_val(&#name),
                register: |__laravel_app| { #register },
            }
        }
    })
}

fn expand_struct(mut item: ItemStruct, contracts: &[Type], lifetime: Lifetime) -> syn::Result<TokenStream> {
    if !item.generics.params.is_empty() || item.generics.where_clause.is_some() {
        return Err(syn::Error::new_spanned(
            &item.generics,
            format!(
                "`{}` requires a struct without generic parameters",
                lifetime.attribute()
            ),
        ));
    }

    let fields = match &mut item.fields {
        Fields::Unit => quote!(),
        Fields::Named(fields) => {
            let fields = fields
                .named
                .iter_mut()
                .map(|field| {
                    let value = field_value(field)?;
                    let ident = &field.ident;
                    Ok(quote!(#ident: #value))
                })
                .collect::<syn::Result<Vec<_>>>()?;
            quote!({ #(#fields),* })
        }
        Fields::Unnamed(fields) => {
            let fields = fields
                .unnamed
                .iter_mut()
                .map(field_value)
                .collect::<syn::Result<Vec<_>>>()?;
            quote!((#(#fields),*))
        }
    };

    let name = &item.ident;
    let register = register(quote!(::laravel::Result::Ok(#name #fields)), contracts, lifetime);

    Ok(quote! {
        #item
        ::laravel::__inventory::submit! {
            ::laravel::container::__Registration {
                crate_name: ::core::env!("CARGO_CRATE_NAME"),
                name: || ::std::any::type_name::<#name>(),
                register: |__laravel_app| { #register },
            }
        }
    })
}

/// A field marked `#[inject]` is resolved from the container, and any other field starts from its
/// `Default`. Removes the `#[inject]` markers, which aren't attributes Rust knows.
fn field_value(field: &mut syn::Field) -> syn::Result<TokenStream> {
    let mut inject = false;
    let mut error = None;
    field.attrs.retain(|attribute| {
        if !attribute.path().is_ident("inject") {
            return true;
        }
        if !matches!(attribute.meta, syn::Meta::Path(_)) {
            error = Some(syn::Error::new_spanned(attribute, "`#[inject]` takes no arguments"));
        }
        inject = true;
        false
    });
    if let Some(error) = error {
        return Err(error);
    }

    Ok(if inject {
        dependency(&field.ty)
    } else {
        quote_spanned!(field.ty.span()=> ::std::default::Default::default())
    })
}

fn dependency(ty: &Type) -> TokenStream {
    quote_spanned!(ty.span()=> <#ty as ::laravel::container::__Dependency>::resolve(&__laravel_container).await?)
}

fn register(build: TokenStream, contracts: &[Type], lifetime: Lifetime) -> TokenStream {
    let transient = matches!(lifetime, Lifetime::Transient);
    let contracts = contracts.iter().map(
        |contract| quote_spanned!(contract.span()=> .__contract::<#contract>(|__laravel_service| __laravel_service)),
    );

    quote! {
        __laravel_app.__service(
            |__laravel_container: ::laravel::container::Container| async move { #build },
            #transient,
        )
            #(#contracts)*;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn singleton(args: TokenStream, input: &str) -> syn::Result<TokenStream> {
        expand(args, syn::parse_str(input).unwrap(), Lifetime::Singleton)
    }

    #[test]
    fn invalid_functions_have_actionable_errors() {
        for (input, message) in [
            ("fn stripe() -> Result<Stripe> {}", "safe async function"),
            ("async unsafe fn stripe() -> Result<Stripe> {}", "safe async function"),
            ("async fn stripe<T>() -> Result<T> {}", "without generic parameters"),
            ("async fn stripe() {}", "returns `laravel::Result<T>`"),
        ] {
            let error = singleton(TokenStream::new(), input).unwrap_err();
            assert!(error.to_string().contains(message), "{error}");
        }
    }

    #[test]
    fn errors_name_the_attribute_used() {
        let function: ServiceItem = syn::parse_str("fn reports() -> Result<Reports> {}").unwrap();
        let error = expand(TokenStream::new(), function, Lifetime::Transient).unwrap_err();

        assert!(error.to_string().contains("`bind` requires"), "{error}");
    }

    #[test]
    fn a_function_that_doesnt_return_a_result_is_reported_at_its_return_type() {
        let input = "async fn stripe(mailer: Inject<Mailer>) -> Stripe { todo!() }";
        let output = singleton(TokenStream::new(), input).unwrap();

        let mut columns = syntax::columns(output, "__laravel_service");
        columns.dedup();
        assert_eq!(columns, [input.find("Stripe").unwrap()]);
    }

    #[test]
    fn malformed_contracts_are_rejected() {
        for args in [quote!(dyn Billing), quote!(as dyn Billing), quote!(transient)] {
            assert!(
                singleton(args.clone(), "async fn stripe() -> Result<Stripe> { todo!() }").is_err(),
                "{args}"
            );
        }
    }

    #[test]
    fn invalid_structs_have_actionable_errors() {
        for (input, message) in [
            ("struct Checkout<T>(T);", "without generic parameters"),
            (
                "struct Checkout { #[inject(default)] mailer: Arc<Mailer> }",
                "`#[inject]` takes no arguments",
            ),
        ] {
            let error = singleton(TokenStream::new(), input).unwrap_err();
            assert!(error.to_string().contains(message), "{error}");
        }

        assert!(syn::parse_str::<ServiceItem>("enum Checkout { A }").is_err());
    }
}
