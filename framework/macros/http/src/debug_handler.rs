use proc_macro2::TokenStream;
use quote::{quote, quote_spanned};
use syn::spanned::Spanned;
use syn::{FnArg, ItemFn, ReturnType};

use crate::syntax;

/// Check each part of a handler on its own, so a mistake points at its argument or return type.
pub(crate) fn expand(function: ItemFn) -> syn::Result<TokenStream> {
    let signature = &function.sig;
    syntax::require_async(
        signature,
        "`debug_handler` requires a safe async function without generic parameters",
    )?;

    let mut types = Vec::new();
    for input in &signature.inputs {
        let FnArg::Typed(argument) = input else {
            return Err(syn::Error::new_spanned(
                input,
                "`debug_handler` requires a function without `self`",
            ));
        };
        types.push(&*argument.ty);
    }

    let debug = quote!(::laravel::routing::__debug);
    let last = types.len().checked_sub(1);
    let arguments = types.iter().enumerate().map(|(index, ty)| {
        if Some(index) == last {
            quote_spanned!(ty.span()=> #debug::last_argument::<#ty, _>();)
        } else {
            quote_spanned!(ty.span()=> #debug::argument::<#ty>();)
        }
    });
    let output = match &signature.output {
        ReturnType::Default => quote!(()),
        ReturnType::Type(_, ty) => quote!(#ty),
    };
    let output_span = signature.output.span();
    let output = quote_spanned!(output_span=> #debug::output::<#output>(););
    let name = &signature.ident;
    let values = types.iter().map(|_| quote!(#debug::value()));
    let send = quote_spanned!(name.span()=> #debug::send(#name(#(#values),*)););

    Ok(quote! {
        #function

        const _: fn() = || {
            #(#arguments)*
            #output
            #send
        };
    })
}
