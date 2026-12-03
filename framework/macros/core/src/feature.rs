use proc_macro2::TokenStream;
use quote::{ToTokens, format_ident, quote, quote_spanned};
use syn::ext::IdentExt;
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{Expr, FnArg, ItemFn, LitStr, Meta, Path, ReturnType, Token, Type, TypeReference};

use crate::syntax::{self, option_inner};

pub(crate) struct Args {
    name: Option<LitStr>,
    before: Option<Path>,
}

impl Parse for Args {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let mut args = Self {
            name: None,
            before: None,
        };
        for option in Punctuated::<Meta, Token![,]>::parse_terminated(input)? {
            let key = option.path().get_ident().map(ToString::to_string).unwrap_or_default();
            let span = option.path().span();
            let given = match option {
                Meta::NameValue(option) if key == "name" => {
                    args.name.replace(syntax::string(&option.value, "name")?).is_some()
                }
                Meta::NameValue(option) if key == "before" => match option.value {
                    Expr::Path(path) if path.qself.is_none() => args.before.replace(path.path).is_some(),
                    value => {
                        return Err(syn::Error::new_spanned(
                            value,
                            "`before` names a function, such as `before = checkout_paused`",
                        ));
                    }
                },
                option => {
                    return Err(syn::Error::new_spanned(
                        option,
                        "unknown `#[flag]` option: expected `name = \"..\"` or `before = function`",
                    ));
                }
            };
            if given {
                return Err(syn::Error::new(span, format!("`{key}` is given twice")));
            }
        }

        Ok(args)
    }
}

/// The feature's scope, which decides its scope type and what happens for guests.
enum ScopeParam {
    /// `fn maintenance_banner()`: one value for the whole application.
    None,
    /// `fn new_api(user: &User)`: inactive for guests, without running.
    Required(TokenStream),
    /// `fn holiday_banner(user: Option<&User>)`: runs for guests with `None`.
    Guests(TokenStream),
}

/// The feature function's parameters: an optional scope first, then the `Inject<T>` services and
/// `Section<T>` config sections it receives when it runs.
struct Parameters<'a> {
    scope: ScopeParam,
    injected: Vec<&'a Type>,
}

impl<'a> Parameters<'a> {
    fn parse(function: &'a ItemFn) -> syn::Result<Self> {
        let usage = "a feature takes its scope as `&User`, or as `Option<&User>` to run for guests";
        let types = function
            .sig
            .inputs
            .iter()
            .map(|input| match input {
                FnArg::Receiver(receiver) => Err(syn::Error::new_spanned(receiver, usage)),
                FnArg::Typed(parameter) => Ok(&*parameter.ty),
            })
            .collect::<syn::Result<Vec<_>>>()?;

        if let Some(scope) = types.first().and_then(|ty| owned_scope(ty)) {
            let scope = scope.to_token_stream().to_string().replace(' ', "");
            return Err(syn::Error::new_spanned(
                types[0],
                format!(
                    "a feature borrows its scope: take it as `&{scope}`, or as `Option<&{scope}>` to run for guests"
                ),
            ));
        }

        let (scope, injected) = match types.first().and_then(|ty| scope_reference(ty)) {
            None => (ScopeParam::None, &types[..]),
            Some((reference, _)) if reference.mutability.is_some() => {
                return Err(syn::Error::new_spanned(types[0], usage));
            }
            Some((reference, guests)) => {
                let scope = reference.elem.to_token_stream();
                let scope = if guests {
                    ScopeParam::Guests(scope)
                } else {
                    ScopeParam::Required(scope)
                };
                (scope, &types[1..])
            }
        };
        if let Some(reference) = injected.iter().find(|ty| scope_reference(ty).is_some()) {
            return Err(syn::Error::new_spanned(
                reference,
                "only a feature's first parameter is its scope: \
                 the others are `Inject<T>` services and `Section<T>` config sections",
            ));
        }

        Ok(Self {
            scope,
            injected: injected.to_vec(),
        })
    }
}

/// The reference in a `&T` or `Option<&T>` parameter, and whether it's an `Option`.
fn scope_reference(ty: &Type) -> Option<(&TypeReference, bool)> {
    let (reference, guests) = match option_inner(ty) {
        Some(inner) => (inner, true),
        None => (ty, false),
    };

    match reference {
        Type::Reference(reference) => Some((reference, guests)),
        _ => None,
    }
}

/// The scope type of a by-value `User` or `Option<User>` parameter, which isn't an `Inject<T>`
/// service or a `Section<T>` config section.
fn owned_scope(ty: &Type) -> Option<&Type> {
    let Type::Path(path) = ty else {
        return None;
    };
    let last = path.path.segments.last()?;
    if last.ident == "Inject" || last.ident == "Section" {
        return None;
    }

    match option_inner(ty) {
        Some(Type::Reference(_)) => None,
        Some(inner) => Some(inner),
        None => Some(ty),
    }
}

pub(crate) fn expand(args: Args, mut function: ItemFn) -> syn::Result<TokenStream> {
    let signature = &function.sig;
    if !syntax::is_plain(signature) {
        return Err(syn::Error::new_spanned(
            signature,
            "a feature must be a plain function without generic parameters",
        ));
    }
    let ReturnType::Type(_, output) = &signature.output else {
        return Err(syn::Error::new_spanned(
            signature,
            "a feature returns `bool`, `Option<T>` for a rich value, or a `laravel::Result` of either",
        ));
    };
    let output_span = output.span();
    let output = output.to_token_stream();
    let Parameters { scope, injected } = Parameters::parse(&function)?;

    let ident = signature.ident.clone();
    let name = args
        .name
        .unwrap_or_else(|| LitStr::new(&ident.unraw().to_string(), ident.span()));
    let (scope_type, argument) = match &scope {
        ScopeParam::None => (quote!(::laravel::feature::Global), quote!(let _ = __laravel_scope;)),
        ScopeParam::Required(scope) => (quote!(#scope), quote!(let __laravel_argument = __laravel_scope?;)),
        ScopeParam::Guests(scope) => (quote!(#scope), quote!(let __laravel_argument = __laravel_scope;)),
    };
    let (input_type, input) = match &scope {
        ScopeParam::None => (
            quote!(()),
            quote! {
                let _ = __laravel_scope;
                ::core::option::Option::Some(())
            },
        ),
        ScopeParam::Required(scope) => (quote!(&'__laravel_scope #scope), quote!(__laravel_scope)),
        ScopeParam::Guests(scope) => (
            quote!(::core::option::Option<&'__laravel_scope #scope>),
            quote!(::core::option::Option::Some(__laravel_scope)),
        ),
    };
    let bindings: Vec<_> = (0..injected.len())
        .map(|index| format_ident!("__laravel_dependency_{index}"))
        .collect();
    let resolve = injected
        .iter()
        .zip(&bindings)
        .map(|(ty, binding)| {
            quote_spanned! {ty.span()=>
                let #binding: #ty =
                    <#ty as ::laravel::container::__Injectable>::resolve(<Self as ::laravel::feature::Feature>::NAME)
                        .await?;
            }
        })
        .collect::<Vec<_>>();
    let scope_argument = (!matches!(scope, ScopeParam::None)).then(|| quote!(__laravel_argument));
    let arguments = scope_argument
        .into_iter()
        .chain(bindings.iter().map(|binding| quote!(#binding)));
    let call = quote!(#ident(#(#arguments),*));
    let call = match signature.asyncness {
        Some(_) => quote!(#call.await),
        None => call,
    };
    // The call's tokens have several spans, so a binding carries its result to the check at the return type...
    let call = quote_spanned! {output_span=>
        let __laravel_outcome = #call;
        ::laravel::feature::__Outcome::into_result(__laravel_outcome)
    };
    let before = match &args.before {
        None => quote!(::core::option::Option::None),
        Some(before) => {
            let call = match &scope {
                ScopeParam::None => quote!(#before()),
                ScopeParam::Required(_) => quote!(__laravel_scope.and_then(#before)),
                ScopeParam::Guests(_) => quote!(#before(__laravel_scope)),
            };
            quote_spanned! {before.span()=> #call }
        }
    };
    let unused_scope =
        (args.before.is_none() || matches!(scope, ScopeParam::None)).then(|| quote!(let _ = __laravel_scope;));

    let (visibility, documentation) = syntax::take_visibility_and_docs(&mut function);
    // Injected parameters arrive by value, whether or not the function consumes them...
    function
        .attrs
        .push(syn::parse_quote!(#[allow(clippy::needless_pass_by_value)]));
    let future = quote_spanned! {ident.span()=>
        ::core::option::Option::Some(async move {
            #(#resolve)*
            #call
        })
    };

    // The scope keeps the attribute's span, which is where the code that reads it resolves names...
    let scope_binding = quote!(__laravel_scope);
    // rustc reports an unsupported return type at each item that names the value, and once per span...
    let value_items = quote_spanned! {output_span=>
        type Value = <#output as ::laravel::feature::__Outcome>::Value;

        fn __before(
            #scope_binding: ::core::option::Option<&Self::Scope>,
        ) -> ::core::option::Option<Self::Value> {
            #unused_scope
            #before
        }

        fn __resolve(
            #scope_binding: ::core::option::Option<&Self::Scope>,
        ) -> ::core::option::Option<
            impl ::core::future::Future<Output = ::laravel::Result<Self::Value>> + ::core::marker::Send,
        > {
            #function

            #argument
            #future
        }
    };

    Ok(quote! {
        #(#documentation)*
        #[allow(non_camel_case_types)]
        #[derive(Debug, Clone, Copy, Default)]
        #visibility struct #ident;

        impl ::laravel::feature::Feature for #ident {
            const NAME: &'static str = #name;
            type Scope = #scope_type;
            type __Input<'__laravel_scope> = #input_type;

            fn __input(
                __laravel_scope: ::core::option::Option<&Self::Scope>,
            ) -> ::core::option::Option<Self::__Input<'_>> {
                #input
            }

            #value_items
        }

        ::laravel::__inventory::submit! {
            ::laravel::feature::__Registration::new::<#ident>()
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn error(args: &str, input: &str) -> String {
        let args = match syn::parse_str::<Args>(args) {
            Ok(args) => args,
            Err(error) => return error.to_string(),
        };
        expand(args, syn::parse_str(input).unwrap()).unwrap_err().to_string()
    }

    #[test]
    fn invalid_features_have_actionable_errors() {
        for (args, input, message) in [
            ("", "fn new_api(user: &User) {}", "returns `bool`, `Option<T>`"),
            (
                "",
                "fn new_api<T>(user: &T) -> bool { true }",
                "without generic parameters",
            ),
            ("", "unsafe fn new_api(user: &User) -> bool { true }", "plain function"),
            (
                "",
                "fn new_api(user: &mut User) -> bool { true }",
                "as `&User`, or as `Option<&User>`",
            ),
            (
                "",
                "fn new_api(user: Option<&mut User>) -> bool { true }",
                "as `&User`, or as `Option<&User>`",
            ),
            (
                "",
                "fn new_api(user: User) -> bool { true }",
                "a feature borrows its scope: take it as `&User`, or as `Option<&User>` to run for guests",
            ),
            (
                "",
                "fn new_api(user: Option<models::User>) -> bool { true }",
                "take it as `&models::User`, or as `Option<&models::User>`",
            ),
            (
                "",
                "fn new_api(user: &User, team: &Team) -> bool { true }",
                "only a feature's first parameter is its scope",
            ),
            (
                "",
                "fn new_api(plans: Inject<Plans>, user: Option<&User>) -> bool { true }",
                "only a feature's first parameter is its scope",
            ),
            ("name = \"\"", "fn new_api() -> bool { true }", "`name` is a string"),
            ("name = new_api", "fn new_api() -> bool { true }", "`name` is a string"),
            (
                "name = \"a\", name = \"b\"",
                "fn new_api() -> bool { true }",
                "given twice",
            ),
            (
                "before = \"paused\"",
                "fn new_api() -> bool { true }",
                "`before` names a function",
            ),
            (
                "after = paused",
                "fn new_api() -> bool { true }",
                "unknown `#[flag]` option",
            ),
        ] {
            let error = error(args, input);
            assert!(error.contains(message), "{args} {input}: {error}");
        }
    }

    #[test]
    fn an_unsupported_return_type_is_reported_once_at_the_return_type() {
        let input = "fn maintenance_banner() -> String { String::new() }";
        let output = expand(syn::parse_str("").unwrap(), syn::parse_str(input).unwrap()).unwrap();

        for ident in ["Value", "__before", "__resolve", "__laravel_outcome"] {
            let mut columns = syntax::columns(output.clone(), ident);
            columns.dedup();
            assert_eq!(columns, [input.find("String").unwrap()], "`{ident}`");
        }
    }

    #[test]
    fn a_feature_reads_its_scope_where_the_attribute_is() {
        let input = "fn new_api(user: &User) -> bool { true }";
        let output = expand(syn::parse_str("").unwrap(), syn::parse_str(input).unwrap()).unwrap();

        let mut columns = syntax::columns(output, "__laravel_scope");
        columns.dedup();
        assert_eq!(columns, [0]);
    }
}
