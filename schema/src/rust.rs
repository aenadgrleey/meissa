//! Rust for each crate that needs a part of the schema.
mod client;
mod data;
mod events;

pub use client::client;
pub use data::{machine, rows};
pub use events::{journal, requests};

use crate::{Kind, Name, Reply, Table, Type};
use heck::ToUpperCamelCase;
use indexmap::IndexMap;
use proc_macro2::{Ident, TokenStream};
use quote::{ToTokens, format_ident, quote};
use serde_saphyr::Spanned;

pub(crate) fn format(code: TokenStream) -> Result<String, String> {
    let file = syn::parse2(code).map_err(|e| format!("generated code is broken: {e}"))?;
    Ok(prettyplease::unparse(&file))
}

/// The value a reply carries.
fn reply_value(reply: Reply) -> Option<TokenStream> {
    Some(match reply {
        Reply::Selected | Reply::Queued => quote!(Uuid),
        Reply::ProviderAdded | Reply::AgentAdded => quote!(String),
        Reply::Directory => quote!(Directory),
        Reply::History => quote!(Vec<DialogEvent>),
        Reply::SwitchQueued | Reply::Submitted => return None,
    })
}

/// The result of a method that asks Machine, and how to take it from the reply.
fn answer(reply: Reply, asked: TokenStream) -> (TokenStream, TokenStream) {
    let name = debug(&reply);
    let (output, pattern, value) = match reply_value(reply) {
        Some(output) => (output, quote!((value)), quote!(value)),
        None => (quote!(()), quote!(), quote!(())),
    };
    let value = quote! {
        match #asked {
            Reply::#name #pattern => Ok(#value),
            other => bail!("Unexpected reply {other:?}"),
        }
    };
    (output, value)
}

/// `Interaction::Send(dialog, text)`
fn request(name: &Name, values: &[TokenStream]) -> TokenStream {
    let variant = word(name);
    match values.is_empty() {
        true => quote!(Interaction::#variant),
        false => quote!(Interaction::#variant(#(#values),*)),
    }
}

/// The arguments of a method.
struct Parts {
    names: Vec<Ident>,
    types: Vec<TokenStream>,
    values: Vec<TokenStream>,
}

fn arguments(fields: &IndexMap<Name, Spanned<Type>>) -> Parts {
    let names: Vec<_> = fields.keys().map(ident).collect();
    let (types, values) = fields
        .values()
        .zip(&names)
        .map(|(ty, name)| {
            let (ty, base) = (&ty.value, rust(&ty.value));
            match ty.kind {
                Kind::Text | Kind::Path if !ty.optional && !ty.many => {
                    (quote!(impl Into<#base>), quote!(#name.into()))
                }
                _ => (base, quote!(#name)),
            }
        })
        .unzip();
    Parts {
        names,
        types,
        values,
    }
}

/// The name of a variant.
fn debug(value: &impl std::fmt::Debug) -> Ident {
    format_ident!("{}", format!("{value:?}"))
}

fn ident(name: &Name) -> Ident {
    format_ident!("{}", name.0)
}

fn word(name: &Name) -> Ident {
    format_ident!("{}", name.0.to_upper_camel_case())
}

/// `status` of a `Message` is a `MessageStatus`.
fn words_type(table: &Table, column: &Name) -> Ident {
    format_ident!("{}{}", table.row, column.0.to_upper_camel_case())
}

fn column_type(table: &Table, column: &Name, ty: &Type) -> TokenStream {
    match &ty.kind {
        Kind::OneOf(_) => words_type(table, column).into_token_stream(),
        _ => rust(ty),
    }
}

fn rust(ty: &Type) -> TokenStream {
    let base = match &ty.kind {
        Kind::Id | Kind::Row(_) => quote!(Uuid),
        Kind::Text => quote!(String),
        Kind::Bool => quote!(bool),
        Kind::Event | Kind::Number => quote!(i64),
        Kind::Count => quote!(u32),
        Kind::Path => quote!(PathBuf),
        Kind::Rust(name) => format_ident!("{name}").into_token_stream(),
        Kind::OneOf(_) => unreachable!("only tables have this type"),
    };
    match (ty.optional, ty.many) {
        (true, _) => quote!(Option<#base>),
        (_, true) => quote!(Vec<#base>),
        _ => base,
    }
}
