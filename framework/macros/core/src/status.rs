use proc_macro2::TokenStream;
use quote::quote;
use syn::{Attribute, Data, DeriveInput, Expr, Fields, Lit};

pub(crate) fn expand(error: DeriveInput) -> syn::Result<TokenStream> {
    if !error.generics.params.is_empty() || error.generics.where_clause.is_some() {
        return Err(syn::Error::new_spanned(
            &error.generics,
            "`Status` requires an error type without generic parameters",
        ));
    }
    let name = &error.ident;
    let default = status(&error.attrs)?;

    let body = match &error.data {
        Data::Struct(_) => {
            let Some(status) = default else {
                return Err(syn::Error::new_spanned(
                    name,
                    "give the error its status with `#[status(..)]`, such as `#[status(409)]`",
                ));
            };
            quote!(::std::option::Option::Some(#status))
        }
        Data::Enum(data) => {
            let mut arms = Vec::new();
            let mut any = default.is_some();
            for variant in &data.variants {
                let ident = &variant.ident;
                let pattern = match variant.fields {
                    Fields::Named(_) => quote!(#name::#ident { .. }),
                    Fields::Unnamed(_) => quote!(#name::#ident(..)),
                    Fields::Unit => quote!(#name::#ident),
                };
                let status = match status(&variant.attrs)?.or_else(|| default.clone()) {
                    Some(status) => {
                        any = true;
                        quote!(::std::option::Option::Some(#status))
                    }
                    None => quote!(::std::option::Option::None),
                };
                arms.push(quote!(#pattern => #status,));
            }
            if !any {
                return Err(syn::Error::new_spanned(
                    name,
                    "give the error or some of its variants a status with `#[status(..)]`, such as `#[status(402)]`",
                ));
            }
            quote! {
                match __laravel_error {
                    #(#arms)*
                }
            }
        }
        Data::Union(_) => {
            return Err(syn::Error::new_spanned(
                name,
                "`Status` goes on an error struct or enum",
            ));
        }
    };

    Ok(quote! {
        const _: () = {
            #[allow(unused_variables)]
            fn status(__laravel_error: &#name) -> ::std::option::Option<::laravel::http::StatusCode> {
                #body
            }

            ::laravel::__inventory::submit! {
                ::laravel::errors::__Status {
                    of: |__laravel_error| {
                        let __laravel_error = __laravel_error.downcast_ref::<#name>()?;
                        ::std::option::Option::Some((
                            status(__laravel_error)?,
                            __laravel_error as &(dyn ::std::error::Error + 'static),
                        ))
                    },
                }
            }
        };
    })
}

fn status(attributes: &[Attribute]) -> syn::Result<Option<TokenStream>> {
    let mut found = None;
    for attribute in attributes
        .iter()
        .filter(|attribute| attribute.path().is_ident("status"))
    {
        if found.is_some() {
            return Err(syn::Error::new_spanned(attribute, "give one `#[status(..)]`"));
        }
        let value: Expr = attribute.parse_args()?;
        found = Some(match &value {
            Expr::Lit(literal) => match &literal.lit {
                Lit::Int(number) => {
                    let code: u16 = number.base10_parse()?;
                    if !(100..=999).contains(&code) {
                        return Err(syn::Error::new_spanned(number, format!("`{code}` isn't a status code")));
                    }
                    quote! {
                        match ::laravel::http::StatusCode::from_u16(#code) {
                            ::std::result::Result::Ok(__laravel_status) => __laravel_status,
                            ::std::result::Result::Err(_) => ::core::unreachable!(),
                        }
                    }
                }
                _ => {
                    return Err(syn::Error::new_spanned(
                        literal,
                        "give the status as a number or a `StatusCode`, such as `#[status(409)]`",
                    ));
                }
            },
            _ => quote!(#value),
        });
    }

    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_statuses_have_actionable_errors() {
        for (input, message) in [
            ("#[status(42)] struct Example;", "`42` isn't a status code"),
            ("#[status(\"402\")] struct Example;", "as a number or a `StatusCode`"),
            ("struct Example;", "give the error its status"),
            (
                "enum Example { A, B }",
                "give the error or some of its variants a status",
            ),
            ("#[status(402)] #[status(409)] struct Example;", "give one"),
            ("#[status(402)] struct Example<T>(T);", "without generic parameters"),
        ] {
            let error = expand(syn::parse_str(input).unwrap()).unwrap_err();
            assert!(error.to_string().contains(message), "{input}: {error}");
        }
    }
}
