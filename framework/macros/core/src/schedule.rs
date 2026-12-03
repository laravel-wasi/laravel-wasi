use proc_macro2::TokenStream;
use quote::quote;
use syn::{ItemFn, ReturnType};

/// Register the function that defines a crate's scheduled tasks, for discovery.
pub(crate) fn expand(function: ItemFn) -> syn::Result<TokenStream> {
    let signature = &function.sig;
    if signature.asyncness.is_some()
        || signature.unsafety.is_some()
        || !signature.generics.params.is_empty()
        || !matches!(signature.output, ReturnType::Default)
    {
        return Err(syn::Error::new_spanned(
            signature,
            "a schedule function is a function such as `fn schedule(schedule: &mut Schedule)`",
        ));
    }

    let name = &signature.ident;
    let call = match signature.inputs.len() {
        1 => quote!(#name(__laravel_schedule)),
        2 => quote!(#name(__laravel_schedule, __laravel_config)),
        _ => {
            return Err(syn::Error::new_spanned(
                &signature.inputs,
                "a schedule function takes the `&mut Schedule`, and optionally the `&Config`",
            ));
        }
    };

    Ok(quote! {
        #function

        ::laravel::__inventory::submit! {
            ::laravel::schedule::__Registration {
                crate_name: ::core::env!("CARGO_CRATE_NAME"),
                name: || ::std::any::type_name_of_val(&#name),
                define: |__laravel_schedule, __laravel_config| #call,
            }
        }
    })
}
