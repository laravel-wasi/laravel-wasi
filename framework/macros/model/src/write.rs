//! `create!`, `row!`, and `update!`: struct syntax for a model's create and update builders, and
//! for the rows of its `insert` and `upsert`.

use proc_macro2::{Delimiter, Span, TokenStream, TokenTree};
use quote::{quote, quote_spanned};
use syn::ext::IdentExt;
use syn::parse::{ParseStream, Parser};
use syn::spanned::Spanned;
use syn::{Expr, Ident, Member, Path, Token};

/// Which macro a literal is in.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Write {
    Create,
    /// `row!`, which builds a row with the create's setters but creates no related models.
    Row,
    Update,
}

/// `Post { title: "Hello", ..input }`, `user.posts() { .. }`, or, in `update!`, `post { .. }`.
struct Literal {
    target: Target,
    fields: Vec<Field>,
    rest: Option<Rest>,
}

/// The `..` that ends a literal's fields.
enum Rest {
    /// `..input`, which fills the columns before the fields set theirs.
    Fill(Box<Expr>),
    /// A bare `..`: other columns come from elsewhere, such as a find-or-create's condition.
    Elsewhere,
}

enum Target {
    /// A model type, whose `create` starts the builder.
    Model(Path),
    /// A relationship query, such as `user.posts()`, or the model that `update!` changes.
    Expr(Expr),
}

struct Field {
    ident: Ident,
    value: Value,
}

enum Value {
    Expr(Expr),
    /// `body`, for `body: body`.
    Shorthand,
    /// `views += 1`.
    Add(Expr),
    /// `views -= 1`.
    Subtract(Expr),
    /// `user: User { .. }`, a related model to create.
    Create(Box<Literal>),
    /// `posts: [Post { .. }, ..]`, related models to create.
    CreateMany(Vec<Literal>),
}

pub(crate) fn expand_create(input: TokenStream) -> syn::Result<TokenStream> {
    let create = |literal: &Literal| create(literal, Some(Write::Create));
    match list(&input, Write::Create, create, "list at least one create")? {
        Some(creates) => Ok(quote!(::laravel::model::__create_many([#(#creates),*]))),
        None => Ok(create(&literal(input, Write::Create)?)),
    }
}

pub(crate) fn expand_row(input: TokenStream) -> syn::Result<TokenStream> {
    match list(&input, Write::Row, row, "list at least one row")? {
        Some(rows) => Ok(quote!([#(#rows),*])),
        None => Ok(row(&literal(input, Write::Row)?)),
    }
}

/// Each literal of a `[..]` list, expanded with `expand`, or `None` when `input` isn't a list.
fn list(
    input: &TokenStream,
    write: Write,
    expand: impl Fn(&Literal) -> TokenStream,
    empty: &str,
) -> syn::Result<Option<Vec<TokenStream>>> {
    let tokens: Vec<TokenTree> = input.clone().into_iter().collect();
    let [TokenTree::Group(group)] = tokens.as_slice() else {
        return Ok(None);
    };
    if group.delimiter() != Delimiter::Bracket {
        return Ok(None);
    }
    let expanded = items(group.stream())
        .into_iter()
        .map(|item| literal(item, write).map(|literal| expand(&literal)))
        .collect::<syn::Result<Vec<_>>>()?;
    if expanded.is_empty() {
        return Err(syn::Error::new(
            group.span(),
            format!("{empty}, such as `[Post {{ title: \"One\" }}]`"),
        ));
    }

    Ok(Some(expanded))
}

/// The row of a `row!` literal: the create's setters, with the required columns checked for the
/// insert, since no hook runs to set them.
fn row(literal: &Literal) -> TokenStream {
    let Target::Model(path) = &literal.target else {
        unreachable!("`row!` parses its target as a model")
    };
    let create = create(literal, Some(Write::Row));
    quote_spanned!(path.span()=> #path::__row(#create))
}

pub(crate) fn expand_update(input: TokenStream) -> syn::Result<TokenStream> {
    let literal = literal(input, Write::Update)?;
    let Target::Expr(model) = &literal.target else {
        unreachable!("`update!` parses its target as an expression")
    };
    // The values are read before `update` borrows the model mutably, so they can read the model...
    let mut values = Vec::new();
    let mut calls = Vec::new();
    if let Some(Rest::Fill(rest)) = &literal.rest {
        let local = Ident::new("__laravel_fill", Span::mixed_site());
        values.push(quote!(let #local = #rest;));
        calls.push(quote!(.fill(#local)));
    }
    for (index, Field { ident, value }) in literal.fields.iter().enumerate() {
        let local = Ident::new(&format!("__laravel_{index}"), Span::mixed_site());
        let value = match value {
            Value::Expr(value) => column_value(value),
            Value::Shorthand => quote!(#ident),
            Value::Add(amount) => quote!(::laravel::model::Increment(#amount)),
            Value::Subtract(amount) => quote!(::laravel::model::Decrement(#amount)),
            Value::Create(_) | Value::CreateMany(_) => unreachable!("`update!` parses no creates"),
        };
        values.push(quote!(let #local = #value;));
        calls.push(quote!(.#ident(#local)));
    }

    Ok(quote!({ #(#values)* #model.update() #(#calls)* }))
}

/// The builder calls of a create literal, or of a nested one when `checked` is `None`. `checked`
/// adds the compile-time check for required columns of `create!` or `row!`, which only applies to
/// a model type without `..`.
fn create(literal: &Literal, checked: Option<Write>) -> TokenStream {
    let start = match &literal.target {
        Target::Model(path) if checked.is_some() => quote_spanned!(path.span()=> #path::create()),
        Target::Model(path) => quote_spanned!(path.span()=> <#path as ::laravel::model::__Related>::__create()),
        Target::Expr(relation) => quote!(#relation.create()),
    };
    let fill = match &literal.rest {
        Some(Rest::Fill(rest)) => Some(quote!(.fill(#rest))),
        Some(Rest::Elsewhere) | None => None,
    };
    let setters = literal.fields.iter().map(|Field { ident, value }| match value {
        Value::Expr(value) => {
            let value = column_value(value);
            quote!(.#ident(#value))
        }
        Value::Shorthand => quote!(.#ident(#ident)),
        Value::Create(related) => {
            let related = create(related, None);
            quote!(.#ident(#related))
        }
        Value::CreateMany(related) => {
            let related = related.iter().map(|related| create(related, None));
            quote!(.#ident([#(#related),*]))
        }
        Value::Add(_) | Value::Subtract(_) => unreachable!("`create!` parses no arithmetic"),
    });
    let check = match (&literal.target, checked) {
        (Target::Model(path), Some(write)) if literal.rest.is_none() && !names_self(path) => {
            let listed = literal.fields.iter().map(|field| field.ident.unraw().to_string());
            let (written, required) = match write {
                Write::Row => ("insert", quote!(::core::option::Option::Some(#path::__ROW_REQUIRED))),
                Write::Create | Write::Update => ("create", quote!(#path::__REQUIRED)),
            };
            Some(quote_spanned! {path.span()=>
                const _: () = ::laravel::model::__require_columns(
                    #written,
                    <#path as ::laravel::model::Model>::META.name,
                    #required,
                    &[#(#listed),*],
                );
            })
        }
        _ => None,
    };

    quote!({ #check #start #fill #(#setters)* })
}

/// A field's value, with a literal `None` typed by the column it clears, since an `Option` column
/// takes more than one kind of `Option`.
fn column_value(value: &Expr) -> TokenStream {
    match value {
        Expr::Path(path) if path.qself.is_none() && path.path.is_ident("None") => {
            quote_spanned!(path.span()=> ::laravel::model::Null(::core::marker::PhantomData))
        }
        value => quote!(#value),
    }
}

/// Whether `path` starts with `Self`, which a constant inside a function body can't name.
fn names_self(path: &Path) -> bool {
    path.segments.first().is_some_and(|segment| segment.ident == "Self")
}

/// The comma-separated items of a list, as token streams.
fn items(tokens: TokenStream) -> Vec<TokenStream> {
    let mut items = Vec::new();
    let mut item = Vec::new();
    for token in tokens {
        match &token {
            TokenTree::Punct(punct) if punct.as_char() == ',' => items.push(std::mem::take(&mut item)),
            _ => item.push(token),
        }
    }
    if !item.is_empty() {
        items.push(item);
    }

    items.into_iter().map(TokenStream::from_iter).collect()
}

/// A literal: a target, then the fields in braces.
fn literal(input: TokenStream, write: Write) -> syn::Result<Literal> {
    let mut tokens: Vec<TokenTree> = input.into_iter().collect();
    let span = tokens.first().map_or_else(Span::call_site, TokenTree::span);
    let expected = || {
        let message = match write {
            Write::Create => {
                "expected a model and its fields, such as `Post { title: \"Hello\" }`, or a relationship and its \
                 fields, such as `user.posts() { title: \"Hello\" }`"
            }
            Write::Row => "expected a model and its fields, such as `Post { title: \"Hello\" }`",
            Write::Update => "expected a model and the fields to change, such as `post { title: \"Hello\" }`",
        };
        syn::Error::new(span, message)
    };
    let fields = match tokens.pop() {
        Some(TokenTree::Group(group)) if group.delimiter() == Delimiter::Brace && !tokens.is_empty() => group,
        _ => return Err(expected()),
    };
    let target: TokenStream = tokens.into_iter().collect();
    let target = match write {
        Write::Create => match syn::parse2::<Path>(target.clone()) {
            Ok(path) => Target::Model(path),
            Err(_) => Target::Expr(postfix(syn::parse2(target)?)),
        },
        Write::Row => Target::Model(syn::parse2::<Path>(target).map_err(|_| expected())?),
        Write::Update => Target::Expr(postfix(syn::parse2(target)?)),
    };
    let (fields, rest) = (|input: ParseStream| parse_fields(input, write)).parse2(fields.stream())?;

    Ok(Literal { target, fields, rest })
}

/// `expr` in parentheses, unless a method call can follow it as it is.
fn postfix(expr: Expr) -> Expr {
    match expr {
        Expr::Path(_) | Expr::Field(_) | Expr::MethodCall(_) | Expr::Call(_) | Expr::Index(_) | Expr::Paren(_) => expr,
        expr => syn::parse_quote!((#expr)),
    }
}

fn parse_fields(input: ParseStream, write: Write) -> syn::Result<(Vec<Field>, Option<Rest>)> {
    let mut fields: Vec<Field> = Vec::new();
    let mut rest = None;
    while !input.is_empty() {
        if input.peek(Token![..]) {
            rest = Some(parse_rest(input, write)?);
            break;
        }

        let ident: Ident = input
            .parse()
            .map_err(|error| syn::Error::new(error.span(), "expected a field name, such as `title`"))?;
        let value = if input.peek(Token![+=]) || input.peek(Token![-=]) {
            arithmetic(input, write)?
        } else if input.peek(Token![:]) {
            input.parse::<Token![:]>()?;
            let value: Expr = input.parse()?;
            match write {
                Write::Create => related(value)?,
                Write::Row => column(value)?,
                Write::Update => Value::Expr(value),
            }
        } else {
            Value::Shorthand
        };
        if fields.iter().any(|field| field.ident == ident) {
            return Err(syn::Error::new(
                ident.span(),
                format!("`{}` is given twice", ident.unraw()),
            ));
        }
        fields.push(Field { ident, value });
        if !input.is_empty() {
            input.parse::<Token![,]>()?;
        }
    }

    Ok((fields, rest))
}

/// The `..input` or bare `..` after the fields, which must end the literal.
fn parse_rest(input: ParseStream, write: Write) -> syn::Result<Rest> {
    let dots = input.parse::<Token![..]>()?;
    let rest = if input.is_empty() || input.peek(Token![,]) {
        match write {
            Write::Create => {}
            Write::Row => {
                return Err(syn::Error::new(
                    dots.span(),
                    "a bare `..` only works in `create!`; list the row's columns, or fill them with `..input`",
                ));
            }
            Write::Update => {
                return Err(syn::Error::new(
                    dots.span(),
                    "a bare `..` only works in `create!`; list the columns to change, or fill them with `..input`",
                ));
            }
        }
        Rest::Elsewhere
    } else {
        Rest::Fill(input.parse()?)
    };
    if input.is_empty() {
        return Ok(rest);
    }
    input.parse::<Token![,]>()?;

    Err(if input.peek(Token![..]) {
        input.error(
            "use either `..` or `..input`, not both; `..input` already skips the compile-time check for required \
             columns",
        )
    } else {
        match rest {
            Rest::Fill(_) => input.error("`..input` comes after the other fields"),
            Rest::Elsewhere => input.error("`..` comes after the other fields"),
        }
    })
}

/// `+= amount` or `-= amount`, which only an update takes.
fn arithmetic(input: ParseStream, write: Write) -> syn::Result<Value> {
    let add = input.peek(Token![+=]);
    let operator = if add {
        input.parse::<Token![+=]>()?.span()
    } else {
        input.parse::<Token![-=]>()?.span()
    };
    if write != Write::Update {
        return Err(syn::Error::new(
            operator,
            "`+=` and `-=` only work in `update!`; give the column its value, such as `views: 1`",
        ));
    }
    let amount = input.parse()?;

    Ok(if add {
        Value::Add(amount)
    } else {
        Value::Subtract(amount)
    })
}

/// A create field's value: a struct literal or a list of them is a related model to create. A value
/// in parentheses is a column's value, without the parentheses, which `unused_parens` would flag.
fn related(value: Expr) -> syn::Result<Value> {
    Ok(match value {
        Expr::Paren(value) => Value::Expr(*value.expr),
        Expr::Struct(literal) => Value::Create(Box::new(struct_literal(literal)?)),
        Expr::Array(array)
            if !array.elems.is_empty() && array.elems.iter().all(|element| matches!(element, Expr::Struct(_))) =>
        {
            let literals = array.elems.into_iter().map(|element| match element {
                Expr::Struct(literal) => struct_literal(literal),
                _ => unreachable!("every element is a struct literal"),
            });
            Value::CreateMany(literals.collect::<syn::Result<_>>()?)
        }
        value => Value::Expr(value),
    })
}

/// A row field's value, which is a column's value: a related model to create is an error.
fn column(value: Expr) -> syn::Result<Value> {
    let span = value.span();
    match related(value)? {
        Value::Create(_) | Value::CreateMany(_) => Err(syn::Error::new(
            span,
            "a row can't create related models, since `insert` and `upsert` insert only their own rows; pass \
             a parent that exists, such as `user: &user`, or create the rows with `create!`",
        )),
        value => Ok(value),
    }
}

/// A nested `Post { .. }`, which syn parsed as a struct literal.
fn struct_literal(literal: syn::ExprStruct) -> syn::Result<Literal> {
    let mut fields = Vec::new();
    for field in literal.fields {
        let Member::Named(ident) = field.member else {
            return Err(syn::Error::new_spanned(
                field.member,
                "expected a field name, such as `title`",
            ));
        };
        let value = match field.colon_token {
            Some(_) => related(field.expr)?,
            None => Value::Shorthand,
        };
        fields.push(Field { ident, value });
    }

    Ok(Literal {
        target: Target::Model(literal.path),
        fields,
        rest: match (literal.dot2_token, literal.rest) {
            (_, Some(rest)) => Some(Rest::Fill(rest)),
            (Some(_), None) => Some(Rest::Elsewhere),
            (None, None) => None,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_writes_have_actionable_errors() {
        for (write, input, message) in [
            (Write::Create, quote!(), "expected a model and its fields"),
            (Write::Create, quote!(Post), "expected a model and its fields"),
            (
                Write::Create,
                quote!({ title: "Hello" }),
                "expected a model and its fields",
            ),
            (Write::Create, quote!([]), "list at least one create"),
            (
                Write::Create,
                quote!(Post { ..input, title: "Hello" }),
                "`..input` comes after the other fields",
            ),
            (
                Write::Create,
                quote!(User { .., name }),
                "`..` comes after the other fields",
            ),
            (
                Write::Create,
                quote!(User { name, .., ..input }),
                "use either `..` or `..input`, not both",
            ),
            (
                Write::Create,
                quote!(User { name, ..input, .. }),
                "use either `..` or `..input`, not both",
            ),
            (
                Write::Update,
                quote!(user { name, .. }),
                "a bare `..` only works in `create!`",
            ),
            (Write::Create, quote!(Post { views += 1 }), "only work in `update!`"),
            (
                Write::Row,
                quote!(user.posts() { title }),
                "expected a model and its fields",
            ),
            (Write::Row, quote!([]), "list at least one row"),
            (
                Write::Row,
                quote!(Post { user: User { name } }),
                "a row can't create related models",
            ),
            (
                Write::Row,
                quote!(User {
                    posts: [Post { title }]
                }),
                "a row can't create related models",
            ),
            (
                Write::Row,
                quote!(User { name, .. }),
                "a bare `..` only works in `create!`",
            ),
            (Write::Row, quote!(Post { views += 1 }), "only work in `update!`"),
            (
                Write::Create,
                quote!(Post { title: "a", title: "b" }),
                "`title` is given twice",
            ),
            (Write::Create, quote!(Post { 0: "a" }), "expected a field name"),
            (
                Write::Create,
                quote!(Post { user: User { 0: "a" } }),
                "expected a field name",
            ),
            (Write::Create, quote!(Post { title "a" }), "expected `,`"),
            (Write::Update, quote!(post), "expected a model and the fields to change"),
            (
                Write::Update,
                quote!(post { views += 1, views: 2 }),
                "`views` is given twice",
            ),
        ] {
            let error = match write {
                Write::Create => expand_create(input.clone()),
                Write::Row => expand_row(input.clone()),
                Write::Update => expand_update(input.clone()),
            }
            .err()
            .unwrap_or_else(|| panic!("{input} expands"))
            .to_string();
            assert!(error.contains(message), "{input}: {error}");
        }
    }
}
