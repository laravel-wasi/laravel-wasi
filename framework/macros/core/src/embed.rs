use std::path::{Path, PathBuf};

use proc_macro2::TokenStream;
use quote::quote;
use syn::LitStr;

pub(crate) fn expand(literal: LitStr) -> syn::Result<TokenStream> {
    embed_directory(&literal.value()).map_err(|message| syn::Error::new(literal.span(), message))
}

fn embed_directory(relative: &str) -> Result<TokenStream, String> {
    let manifest = std::env::var("CARGO_MANIFEST_DIR").map_err(|_| "`CARGO_MANIFEST_DIR` isn't set".to_owned())?;
    let directory = Path::new(&manifest).join(relative);
    if !directory.is_dir() {
        return Err(format!("there's no directory `{}` to embed", directory.display()));
    }

    let mut files = Vec::new();
    collect(&directory, "", &mut files).map_err(|error| format!("`{}` can't be read: {error}", directory.display()))?;
    files.sort();

    let directory = path_string(&directory)?;
    let entries = files
        .iter()
        .map(|(name, path)| path_string(path).map(|path| quote! { (#name, ::core::include_bytes!(#path) as &[u8]) }))
        .collect::<Result<Vec<_>, _>>()?;

    Ok(quote! {
        {
            static FILES: &[(&str, &[u8])] = &[#(#entries),*];
            ::laravel::embed::Embedded::__new(#directory, FILES)
        }
    })
}

fn collect(directory: &Path, prefix: &str, files: &mut Vec<(String, PathBuf)>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }

        let relative = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let path = entry.path();
        if path.is_dir() {
            collect(&path, &relative, files)?;
        } else {
            files.push((relative, path));
        }
    }
    Ok(())
}

fn path_string(path: &Path) -> Result<String, String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("`{}` isn't valid UTF-8", path.display()))
}
