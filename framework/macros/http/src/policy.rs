use proc_macro2::{Span, TokenStream};
use quote::{ToTokens, format_ident, quote, quote_spanned};
use syn::ext::IdentExt;
use syn::{FnArg, Ident, ImplItem, ImplItemFn, ItemImpl, LitStr, Pat, PatType, Type};

use crate::syntax::{self, option_inner};

/// The most arguments a policy method takes after the user, matching `laravel::auth::Ability`'s
/// implementations.
const MAX_ARGUMENTS: usize = 3;

pub(crate) fn expand(mut input: ItemImpl) -> syn::Result<TokenStream> {
    if let Some((_, path, _)) = &input.trait_ {
        return Err(syn::Error::new_spanned(
            path,
            "`policy` goes on an inherent `impl` block, not a trait's",
        ));
    }
    if !input.generics.params.is_empty() || input.generics.where_clause.is_some() {
        return Err(syn::Error::new_spanned(&input.generics, "a policy can't be generic"));
    }

    let before = syntax::method(&input, "before").map(Before::parse).transpose()?;
    let mut actor = before.as_ref().map(|before| before.actor.to_string());

    let mut send_checks = Vec::new();
    for item in &mut input.items {
        let ImplItem::Fn(method) = item else {
            continue;
        };
        if method.sig.ident == "before" {
            continue;
        }

        let ability = Ability::parse(method)?;
        match &actor {
            Some(expected) if *expected != ability.actor.to_string() => {
                return Err(syn::Error::new_spanned(
                    &ability.actor,
                    format!(
                        "every ability in a policy checks the same type, here `{expected}`; put abilities of other types in a policy of their own"
                    ),
                ));
            }
            Some(_) => {}
            None => actor = Some(ability.actor.to_string()),
        }

        if method.sig.asyncness.is_some() {
            send_checks.push(send_check(method));
        }
        if let Some(before) = &before {
            run_before(method, &ability, before);
        }
    }

    let checks = (!send_checks.is_empty()).then(|| {
        quote! {
            #[doc(hidden)]
            #[allow(dead_code, reason = "the function only checks that the policy's futures are `Send`")]
            fn __laravel_policy_futures_are_send() {
                fn __laravel_send<T: ::core::marker::Send>(_: T) {}
                #(#send_checks)*
            }
        }
    });
    if let Some(checks) = checks {
        input.items.push(ImplItem::Verbatim(checks));
    }

    Ok(input.into_token_stream())
}

/// The policy's `before` method, which runs at the start of every ability with a user.
struct Before {
    /// The user's type, without the reference.
    actor: TokenStream,
    /// Whether it takes the ability's name as its second argument.
    takes_ability: bool,
}

impl Before {
    fn parse(method: &ImplItemFn) -> syn::Result<Self> {
        let signature = &method.sig;
        let usage = "`before` takes the user as `&User`, and optionally the ability's name as `&str`";
        if signature.asyncness.is_some() || !syntax::is_plain(signature) {
            return Err(syn::Error::new_spanned(
                signature,
                "`before` must be a plain function that isn't async or generic",
            ));
        }
        let mut inputs = signature.inputs.iter();
        let Some(FnArg::Typed(user)) = inputs.next() else {
            return Err(syn::Error::new_spanned(signature, usage));
        };
        let Type::Reference(reference) = &*user.ty else {
            return Err(syn::Error::new_spanned(&user.ty, usage));
        };
        let takes_ability = inputs.next().is_some();
        if inputs.next().is_some() {
            return Err(syn::Error::new_spanned(&signature.inputs, usage));
        }

        Ok(Self {
            actor: reference.elem.to_token_stream(),
            takes_ability,
        })
    }
}

/// One of the policy's abilities.
struct Ability {
    /// The type the ability checks, without the reference or `Option`.
    actor: TokenStream,
    /// Whether the method takes `Option<&User>`, so it runs for guests.
    guest: bool,
}

impl Ability {
    fn parse(method: &ImplItemFn) -> syn::Result<Self> {
        let signature = &method.sig;
        if !syntax::is_plain(signature) {
            return Err(syn::Error::new_spanned(
                signature,
                "a policy's abilities must be plain functions without generic parameters",
            ));
        }
        let usage = "an ability takes the user first, as `&User` or `Option<&User>`";
        let user = match signature.inputs.first() {
            Some(FnArg::Typed(user)) => user,
            Some(FnArg::Receiver(receiver)) => {
                return Err(syn::Error::new_spanned(
                    receiver,
                    "an ability can't take `self`; take the user first, as `&User` or `Option<&User>`",
                ));
            }
            None => return Err(syn::Error::new_spanned(signature, usage)),
        };
        let others = signature.inputs.len() - 1;
        if others > MAX_ARGUMENTS {
            return Err(syn::Error::new_spanned(
                &signature.inputs,
                format!("an ability takes at most {MAX_ARGUMENTS} arguments after the user"),
            ));
        }

        let (reference, guest) = match option_inner(&user.ty) {
            Some(inner) => (inner, true),
            None => (&*user.ty, false),
        };
        match reference {
            Type::Reference(reference) if reference.mutability.is_none() => Ok(Self {
                actor: reference.elem.to_token_stream(),
                guest,
            }),
            _ => Err(syn::Error::new_spanned(&user.ty, usage)),
        }
    }
}

/// Run `before` at the start of the method's body, when there's a user.
fn run_before(method: &mut ImplItemFn, ability: &Ability, before: &Before) {
    let user = user_binding(method);
    let name = LitStr::new(&method.sig.ident.unraw().to_string(), method.sig.ident.span());
    let name = before.takes_ability.then(|| quote!(, #name));
    let decide = |user: &Ident| {
        quote! {
            if let ::core::option::Option::Some(__laravel_allowed) = Self::before(#user #name) {
                return ::laravel::auth::Decision::__before(__laravel_allowed);
            }
        }
    };

    let check = if ability.guest {
        let some = Ident::new("__laravel_user", Span::mixed_site());
        let decide = decide(&some);
        quote! {
            if let ::core::option::Option::Some(#some) = #user {
                #decide
            }
        }
    } else {
        decide(&user)
    };
    let statements = &method.block.stmts;
    method.block = syn::parse_quote!({
        #check
        #(#statements)*
    });
}

/// The name of the method's user parameter. A pattern other than a plain name, such as `_`,
/// becomes a name the body binds the pattern from.
fn user_binding(method: &mut ImplItemFn) -> Ident {
    let Some(FnArg::Typed(PatType { pat, .. })) = method.sig.inputs.first_mut() else {
        unreachable!("`Ability::parse` checked that the method takes the user first");
    };
    if let Pat::Ident(binding) = &**pat
        && binding.by_ref.is_none()
        && binding.subpat.is_none()
    {
        return binding.ident.clone();
    }

    let user = Ident::new("__laravel_user", Span::mixed_site());
    let original = std::mem::replace(&mut **pat, syn::parse_quote!(#user));
    let statements = &method.block.stmts;
    method.block = syn::parse_quote!({
        let #original = #user;
        #(#statements)*
    });

    user
}

/// A closure that only compiles when the async method's future is `Send`, with errors pointing
/// at the method.
fn send_check(method: &ImplItemFn) -> TokenStream {
    let name = &method.sig.ident;
    let arguments: Vec<_> = (0..method.sig.inputs.len())
        .map(|index| format_ident!("__laravel_argument_{index}"))
        .collect();
    let types = method.sig.inputs.iter().map(|input| match input {
        FnArg::Typed(argument) => argument.ty.to_token_stream(),
        FnArg::Receiver(receiver) => receiver.to_token_stream(),
    });

    quote_spanned! {name.span()=>
        let _ = |#(#arguments: #types),*| __laravel_send(Self::#name(#(#arguments),*));
    }
}
