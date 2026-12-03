use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote, quote_spanned};
use syn::ext::IdentExt;
use syn::{Ident, UseTree};

const ACTIONS: [&str; 7] = ["index", "create", "store", "show", "edit", "update", "destroy"];

pub(crate) fn expand(tree: UseTree) -> syn::Result<TokenStream> {
    let mut path = Vec::new();
    let mut tree = &tree;
    let listed: Option<Vec<&Ident>> = loop {
        match tree {
            UseTree::Path(segment) => {
                path.push(&segment.ident);
                tree = &segment.tree;
            }
            UseTree::Name(name) => {
                path.push(&name.ident);
                break None;
            }
            UseTree::Group(group) => {
                break Some(
                    group
                        .items
                        .iter()
                        .map(|item| match item {
                            UseTree::Name(name) => Ok(&name.ident),
                            other => Err(syn::Error::new_spanned(
                                other,
                                "list the module's handlers by their action names, such as `photos::{index, show}`",
                            )),
                        })
                        .collect::<syn::Result<_>>()?,
                );
            }
            other => {
                return Err(syn::Error::new_spanned(
                    other,
                    "name the handlers' module, such as `resource!(photos)`, or list its actions, such as `resource!(photos::{index, show})`",
                ));
            }
        }
    };
    let name = name(&path).ok_or_else(|| {
        syn::Error::new_spanned(
            path.last().expect("a use tree names at least one segment"),
            "name the handlers' module, such as `resource!(photos)`",
        )
    })?;
    let resource = match listed {
        Some(handlers) => listed_actions(&path, handlers)?,
        None => found_actions(&path),
    };
    let route = Ident::new("route", Span::call_site());
    Ok(quote! {
        #route.resource(#name, #resource)
    })
}

fn name(path: &[&Ident]) -> Option<String> {
    let segments: Vec<String> = path.iter().map(|segment| segment.unraw().to_string()).collect();
    let start = segments
        .iter()
        .rposition(|segment| segment == "handlers")
        .map_or(0, |handlers| handlers + 1);
    let segments: Vec<String> = segments[start..]
        .iter()
        .skip_while(|segment| ["crate", "self", "super"].contains(&segment.as_str()))
        .map(|segment| segment.replace('_', "-"))
        .collect();
    if segments.is_empty()
        || segments
            .iter()
            .any(|segment| ["crate", "self", "super"].contains(&segment.as_str()))
    {
        return None;
    }

    Some(segments.join("."))
}

fn listed_actions(module: &[&Ident], handlers: Vec<&Ident>) -> syn::Result<TokenStream> {
    let mut seen = Vec::new();
    let mut actions = Vec::new();
    for handler in handlers {
        let name = handler.to_string();
        if !ACTIONS.contains(&name.as_str()) {
            return Err(syn::Error::new_spanned(
                handler,
                format!(
                    "`{name}` isn't a resource action: they're `index`, `create`, `store`, `show`, `edit`, `update` and `destroy`; register other handlers with `route.get(..)` and the like"
                ),
            ));
        }
        if seen.contains(&name) {
            return Err(syn::Error::new_spanned(handler, format!("`{name}` is listed twice")));
        }
        seen.push(name);
        actions.push(quote_spanned!(handler.span()=> .#handler(#(#module::)*#handler)));
    }

    Ok(quote! {
        ::laravel::routing::Resource::new() #(#actions)*
    })
}

fn found_actions(module: &[&Ident]) -> TokenStream {
    let names: Vec<Ident> = ACTIONS.iter().map(|action| format_ident!("{action}")).collect();
    let variants: Vec<Ident> = ACTIONS
        .iter()
        .map(|action| format_ident!("{}{}", action[..1].to_uppercase(), &action[1..]))
        .collect();

    quote! {
        {
            #(
                #[allow(non_upper_case_globals, dead_code)]
                const #names: ::laravel::routing::__Missing = ::laravel::routing::__Missing;
            )*
            {
                #[allow(unused_imports)]
                use #(#module)::*::*;
                #[allow(unused_imports)]
                use ::laravel::routing::{__AddAction as _, __SkipAction as _};

                let __laravel_resource = ::laravel::routing::Resource::new();
                #(
                    let __laravel_resource = (&::laravel::routing::__Probe(#names))
                        .__action(__laravel_resource, ::laravel::routing::Action::#variants);
                )*
                __laravel_resource
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_nest_the_modules_after_the_handlers_module() {
        for (input, expected) in [
            ("photos", "photos"),
            ("photos::comments", "photos.comments"),
            ("crate::http::handlers::photos::comments", "photos.comments"),
            ("laravel_rust_package::handlers::photos", "photos"),
            ("self::admin::users::{index}", "admin.users"),
            ("super::blog_posts", "blog-posts"),
        ] {
            let expanded = expand(syn::parse_str(input).unwrap()).unwrap().to_string();
            assert!(
                expanded.starts_with(&format!("route . resource (\"{expected}\" ,")),
                "{input}: {expanded}"
            );
        }
    }

    #[test]
    fn invalid_input_has_actionable_errors() {
        for (input, message) in [
            ("photos::{index, publish}", "`publish` isn't a resource action"),
            ("photos::{index, index}", "listed twice"),
            ("photos::{index as list}", "by their action names"),
            ("photos::*", "name the handlers' module"),
            ("photos::{admin::index}", "by their action names"),
            ("super", "name the handlers' module"),
            ("crate::http::handlers", "name the handlers' module"),
            ("photos::super::comments", "name the handlers' module"),
        ] {
            let error = expand(syn::parse_str(input).unwrap()).unwrap_err();
            assert!(error.to_string().contains(message), "{input}: {error}");
        }
    }
}
