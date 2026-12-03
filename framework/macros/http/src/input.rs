//! `#[laravel::input]`: a request input struct, with the derives it needs.

use proc_macro2::TokenStream;
use quote::quote;
use syn::parse::{Parse, ParseStream};
use syn::{Expr, Fields, ItemStruct, Meta, MetaNameValue, Path};

use crate::syntax::{serde_default, sometimes_inner};

/// The input's arguments: the model it fills, if any.
pub(crate) struct Input {
    fills: Option<Path>,
}

impl Parse for Input {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        if input.is_empty() {
            return Ok(Self { fills: None });
        }
        match input.parse::<Meta>()? {
            Meta::NameValue(MetaNameValue {
                path,
                value: Expr::Path(model),
                ..
            }) if path.is_ident("fills") && input.is_empty() => Ok(Self {
                fills: Some(model.path),
            }),
            option => Err(syn::Error::new_spanned(
                option,
                "`input` takes `fills = Model`, such as `#[laravel::input(fills = User)]`",
            )),
        }
    }
}

pub(crate) fn expand(input: Input, mut item: ItemStruct) -> syn::Result<TokenStream> {
    let Fields::Named(fields) = &mut item.fields else {
        return Err(syn::Error::new_spanned(
            &item.ident,
            "`input` requires a struct with named fields",
        ));
    };
    // Request extractors decode a missing field as `Missing`, but `serde_json` and others need a serde default...
    if !serde_default(&item.attrs) {
        for field in fields.named.iter_mut() {
            if sometimes_inner(&field.ty).is_some() && !serde_default(&field.attrs) {
                field.attrs.push(syn::parse_quote!(#[serde(default)]));
            }
        }
    }
    let fill = input
        .fills
        .map(|model| quote!(#[derive(::laravel::model::Fill)] #[fills(#model)]));

    Ok(quote! {
        #[derive(::laravel::validation::__private::serde::Deserialize, ::laravel::validation::Validate)]
        #[serde(crate = "::laravel::validation::__private::serde")]
        #fill
        #item
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expand_str(args: &str, item: &str) -> syn::Result<String> {
        expand(syn::parse_str(args)?, syn::parse_str(item)?).map(|tokens| tokens.to_string())
    }

    #[test]
    fn an_input_derives_its_traits_and_defaults_its_sometimes_fields() {
        let expanded = expand_str(
            "fills = User",
            "#[validate(authenticated)] pub struct EditProfile { pub name: String, pub bio: Sometimes<Option<String>>, \
             #[serde(default = \"none\")] pub nickname: Sometimes<String> }",
        )
        .unwrap();

        assert!(
            expanded.contains("# [derive (:: laravel :: model :: Fill)] # [fills (User)]"),
            "{expanded}"
        );
        assert!(expanded.contains("# [validate (authenticated)]"), "{expanded}");
        assert_eq!(expanded.matches("# [serde (default)]").count(), 1, "{expanded}");
        assert!(expanded.contains("# [serde (default)] pub bio"), "{expanded}");
    }

    #[test]
    fn invalid_inputs_have_actionable_errors() {
        for (args, item, message) in [
            (
                "model = User",
                "struct Edit { name: String }",
                "`input` takes `fills = Model`",
            ),
            (
                "fills = User, x",
                "struct Edit { name: String }",
                "`input` takes `fills = Model`",
            ),
            ("", "struct Edit(String);", "requires a struct with named fields"),
        ] {
            let error = expand_str(args, item).unwrap_err().to_string();
            assert!(error.contains(message), "{args} {item}: {error}");
        }
    }
}
