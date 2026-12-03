use std::path::{Path, PathBuf};

use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote};
use syn::{FnArg, Ident, Item, ItemFn, LitStr};

use crate::syntax::{is_mut_reference_to, is_reference_to};

/// Include each `.rs` file in the directory as a module, and wrap its `migrate` in a step whose
/// kind follows the function's parameter.
pub(crate) fn expand(literal: LitStr) -> syn::Result<TokenStream> {
    let error = |message: String| syn::Error::new(literal.span(), message);
    let manifest = std::env::var("CARGO_MANIFEST_DIR").map_err(|_| error("`CARGO_MANIFEST_DIR` isn't set".into()))?;
    let files = files(&Path::new(&manifest).join(literal.value())).map_err(error)?;

    let mut modules = Vec::new();
    let mut migrations = Vec::new();
    let mut unparsed = false;
    for (index, (name, path)) in files.iter().enumerate() {
        let module = format_ident!("__migration_{index}");
        let path = path
            .to_str()
            .ok_or_else(|| error(format!("`{}` isn't valid UTF-8", path.display())))?;

        // Once included, the compiler reports a file that doesn't parse at its real location.
        let text = std::fs::read_to_string(path).ok();
        let Some(source) = text.as_deref().and_then(|text| syn::parse_file(text).ok()) else {
            unparsed = true;
            modules.push(quote! { #[path = #path] mod #module; });
            continue;
        };

        let (step, wrapper) = match migrate(name, &source.items).map_err(error)? {
            Migrate::Function(function) => step(name, function, &module)?,
            Migrate::Macro => transaction_step(&module, &format_ident!("migrate")),
        };

        modules.push(quote! {
            mod #module {
                #[path = #path]
                mod source;
                #wrapper
            }
        });
        migrations.push(quote! { ::laravel::db::__Migration::__new(#name, #step) });
    }

    if unparsed {
        return Ok(quote! {{
            #(#modules)*
            ::laravel::db::Migrations::default()
        }});
    }

    let build = build();
    Ok(quote! {{
        #(#modules)*
        ::laravel::db::Migrations::__new(#build, ::core::cfg!(test), ::std::vec![#(#migrations),*])
    }})
}

/// A number that's new each time the crate compiles, because rustc expands the macro on every
/// compile. Test databases record it, and rebuild when the code that built them has changed.
fn build() -> u64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    now.as_secs().rotate_left(32) ^ u64::from(now.subsec_nanos()) ^ u64::from(std::process::id())
}

/// The directory's `.rs` files, by name, in name order. Subdirectories and dotfiles are left out.
fn files(directory: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let unreadable = |error: std::io::Error| format!("`{}` can't be read: {error}", directory.display());
    if !directory.is_dir() {
        return Err(format!("there's no migrations directory `{}`", directory.display()));
    }

    let mut files = Vec::new();
    for entry in std::fs::read_dir(directory).map_err(unreadable)? {
        let path = entry.map_err(unreadable)?.path();
        if !path.is_file() || path.extension().is_none_or(|extension| extension != "rs") {
            continue;
        }
        let name = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .ok_or_else(|| format!("migration `{}` isn't named in valid UTF-8", path.display()))?;
        if !name.starts_with('.') {
            files.push((name.to_owned(), path.clone()));
        }
    }
    files.sort();

    Ok(files)
}

/// Where a migration's `migrate` function comes from.
enum Migrate<'a> {
    Function(&'a ItemFn),
    /// A macro invoked at the top of the file, such as `laravel::cache::tables!()`, that expands to
    /// a `migrate` taking `&mut AnyTransaction<'_>`.
    Macro,
}

/// The migration's `migrate` function. A file written with `up` and `down` gets the fix in its error.
fn migrate<'a>(name: &str, items: &'a [Item]) -> Result<Migrate<'a>, String> {
    let fix = match (function(items, "up").is_some(), function(items, "down").is_some()) {
        (true, true) => Some("rename `up` to `migrate` and delete `down`"),
        (true, false) => Some("rename `up` to `migrate`"),
        (false, true) => Some("delete `down`"),
        (false, false) => None,
    };
    if let Some(fix) = fix {
        return Err(format!("migrations only run forward, so {fix} in migration `{name}`"));
    }

    if let Some(function) = function(items, "migrate") {
        return Ok(Migrate::Function(function));
    }
    // `macro_rules!` definitions have an identifier; invocations don't.
    if items
        .iter()
        .any(|item| matches!(item, Item::Macro(item) if item.ident.is_none()))
    {
        return Ok(Migrate::Macro);
    }

    Err(format!("migration `{name}` has no top-level `pub async fn migrate`"))
}

fn function<'a>(items: &'a [Item], name: &str) -> Option<&'a ItemFn> {
    items.iter().find_map(|item| match item {
        Item::Fn(function) if function.sig.ident == name => Some(function),
        _ => None,
    })
}

/// The step for `migrate`, and the wrapper function that boxes its future.
/// `&mut AnyTransaction<'_>` runs it in a transaction, and `&AnyConnection` runs it without one.
fn step(name: &str, function: &ItemFn, module: &Ident) -> syn::Result<(TokenStream, TokenStream)> {
    let ident = &function.sig.ident;
    let parameter = match (function.sig.inputs.len(), function.sig.inputs.first()) {
        (1, Some(FnArg::Typed(parameter))) => Some(&*parameter.ty),
        _ => None,
    };
    let transaction = match parameter {
        Some(ty) if is_mut_reference_to(ty, "AnyTransaction") => true,
        Some(ty) if is_reference_to(ty, "AnyConnection") => false,
        _ => {
            return Err(syn::Error::new(
                Span::call_site(),
                format!("`{ident}` in migration `{name}` must take `&mut AnyTransaction<'_>` or `&AnyConnection`"),
            ));
        }
    };

    Ok(if transaction {
        transaction_step(module, ident)
    } else {
        (
            quote! { ::laravel::db::__Step::Connection(#module::#ident) },
            quote! {
                pub fn #ident(db: &::laravel::db::AnyConnection) -> ::laravel::db::__StepFuture<'_> {
                    ::std::boxed::Box::pin(source::#ident(db))
                }
            },
        )
    })
}

/// The step and wrapper for a `migrate` that takes `&mut AnyTransaction<'_>`.
fn transaction_step(module: &Ident, ident: &Ident) -> (TokenStream, TokenStream) {
    (
        quote! { ::laravel::db::__Step::Transaction(#module::#ident) },
        quote! {
            pub fn #ident<'a>(tx: &'a mut ::laravel::db::AnyTransaction<'_>) -> ::laravel::db::__StepFuture<'a> {
                ::std::boxed::Box::pin(source::#ident(tx))
            }
        },
    )
}
