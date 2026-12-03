use std::path::Path;

use proc_macro2::TokenStream;
use quote::quote;
use syn::LitStr;

/// Embed each `<connection>-schema.sql` and `<connection>-schema.dump` file in the directory. A
/// missing directory embeds none, so an application compiles before its first dump.
pub(crate) fn expand(literal: LitStr) -> syn::Result<TokenStream> {
    let error = |message: String| syn::Error::new(literal.span(), message);
    let manifest = std::env::var("CARGO_MANIFEST_DIR").map_err(|_| error("`CARGO_MANIFEST_DIR` isn't set".into()))?;
    let directory = Path::new(&manifest).join(literal.value());
    let unreadable = |error: std::io::Error| format!("`{}` can't be read: {error}", directory.display());

    let mut files = Vec::new();
    if directory.is_dir() {
        for entry in std::fs::read_dir(&directory).map_err(|e| error(unreadable(e)))? {
            let path = entry.map_err(|e| error(unreadable(e)))?.path();
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if path.is_file() && (name.ends_with("-schema.sql") || name.ends_with("-schema.dump")) {
                let name = name.to_owned();
                let path = path
                    .to_str()
                    .ok_or_else(|| error(format!("`{}` isn't valid UTF-8", path.display())))?
                    .to_owned();
                files.push((name, path));
            }
        }
    }
    files.sort();

    let files = files
        .iter()
        .map(|(name, path)| quote! { (#name, ::core::include_bytes!(#path).as_slice()) });
    Ok(quote! {
        ::laravel::db::SchemaDumps::__new(&[#(#files),*])
    })
}
