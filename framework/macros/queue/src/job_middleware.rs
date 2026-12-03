use proc_macro2::TokenStream;
use quote::{format_ident, quote, quote_spanned};
use syn::spanned::Spanned;
use syn::{FnArg, ItemFn, ReturnType};

use crate::queue::{self, Provided};
use crate::syntax::{self, is_named};

pub(crate) fn expand(mut function: ItemFn) -> syn::Result<TokenStream> {
    let (visibility, documentation) = syntax::take_visibility_and_docs(&mut function);
    let signature = &function.sig;
    syntax::require_async(
        signature,
        "job middleware must be a safe async function without generic parameters",
    )?;

    let mut types = Vec::new();
    for input in &signature.inputs {
        match input {
            FnArg::Receiver(receiver) => {
                return Err(syn::Error::new_spanned(
                    receiver,
                    "a job middleware function can't take `self`",
                ));
            }
            FnArg::Typed(argument) => types.push(&*argument.ty),
        }
    }
    let Some(position) = types.iter().position(|ty| is_named(ty, "Next")) else {
        return Err(syn::Error::new_spanned(
            &signature.inputs,
            "a job middleware function takes `next: Next`, with services and an `&Attempt` before it and parameters after",
        ));
    };
    let (resolved, parameters) = (&types[..position], &types[position + 1..]);
    if let Some(borrowed) = parameters.iter().find(|ty| is_borrowed(ty)) {
        return Err(syn::Error::new_spanned(
            borrowed,
            "job middleware parameters are stored in the middleware, so they're owned: take an owned type, such as \
             `String` instead of `&str`",
        ));
    }

    let ReturnType::Type(_, output) = &signature.output else {
        return Err(syn::Error::new_spanned(
            signature,
            "a job middleware function returns `laravel::Result<()>`, usually from `next.run().await`",
        ));
    };

    let queue::Arguments {
        resolve,
        values: arguments,
        ..
    } = queue::arguments(
        &signature.ident,
        resolved.iter().copied(),
        &[Provided::Attempt],
        &quote!(__laravel_attempt.name()),
        "before `next`, job middleware take `Inject<T>` services, `Section<T>` config sections and an `&Attempt`: \
         put parameters after `next`",
    )?;

    let name = signature.ident.clone();

    let fields: Vec<_> = (0..parameters.len())
        .map(|index| format_ident!("__laravel_parameter_{index}"))
        .collect();
    let (definition, destructure) = if parameters.is_empty() {
        (
            quote! {
                #[derive(Debug, Clone, Copy, Default)]
                #visibility struct #name;
            },
            quote!(),
        )
    } else {
        (
            quote! {
                #visibility struct #name(#(#visibility #parameters),*);
            },
            quote!(let Self(#(#fields),*) = self;),
        )
    };
    let call = quote_spanned! {output.span()=>
        let __laravel_output: ::laravel::Result<()> = #name(#(#arguments,)* __laravel_next, #(#fields),*).await;
    };

    Ok(quote! {
        #(#documentation)*
        #[allow(non_camel_case_types)]
        #definition

        impl ::laravel::queue::Middleware for #name {
            async fn handle(
                self,
                __laravel_attempt: &::laravel::queue::Attempt,
                __laravel_next: ::laravel::queue::Next,
            ) -> ::laravel::Result<()> {
                #function

                #destructure
                #(#resolve)*
                #call
                __laravel_output
            }
        }
    })
}

/// Whether a parameter borrows for less than `'static`, so the middleware struct can't hold it.
fn is_borrowed(ty: &syn::Type) -> bool {
    matches!(ty, syn::Type::Reference(reference) if reference.lifetime.as_ref().is_none_or(|lifetime| lifetime.ident != "static"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_functions_have_actionable_errors() {
        for (input, message) in [
            ("fn check(next: Next) -> Result<()> {}", "safe async function"),
            ("async fn check<T>(next: Next) -> Result<()> {}", "without generic"),
            (
                "async fn check(attempt: &Attempt) -> Result<()> {}",
                "takes `next: Next`",
            ),
            ("async fn check(next: Next) {}", "returns `laravel::Result<()>`"),
            (
                "async fn check(account_id: i64, next: Next) -> Result<()> {}",
                "put parameters after `next`",
            ),
            (
                "async fn check(a: &Attempt, b: &Attempt, next: Next) -> Result<()> {}",
                "at most one `&Attempt`",
            ),
            (
                "async fn check(next: Next, key: &str) -> Result<()> {}",
                "take an owned type, such as `String` instead of `&str`",
            ),
        ] {
            let error = expand(syn::parse_str(input).unwrap()).unwrap_err();
            assert!(error.to_string().contains(message), "{input}: {error}");
        }
    }
}
