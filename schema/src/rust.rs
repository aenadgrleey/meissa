//! Rust for each crate that needs a part of the schema.
use crate::{Kind, Load, Name, Reply, Schema, Table, Type};
use heck::{ToSnakeCase, ToUpperCamelCase};
use proc_macro2::{Ident, TokenStream};
use quote::{ToTokens, format_ident, quote};

pub(crate) fn format(code: TokenStream) -> Result<String, String> {
    let file = syn::parse2(code).map_err(|e| format!("generated code is broken: {e}"))?;
    Ok(prettyplease::unparse(&file))
}

/// The rows as clients see them.
pub fn rows(schema: &Schema) -> TokenStream {
    let rows = schema.tables.values().map(|table| {
        let (row, about) = (format_ident!("{}", table.row), &table.about);
        let key = matches!(table.load, Load::PartsBy(_)).then(|| {
            quote! {
                #[serde(flatten)]
                pub key: Key,
            }
        });
        let columns = table.columns.iter().map(|(name, ty)| {
            let skip = ty
                .value
                .optional
                .then(|| quote!(#[serde(default, skip_serializing_if = "Option::is_none")]));
            let (ty, name) = (column_type(table, name, &ty.value), ident(name));
            quote!(#skip pub #name: #ty,)
        });
        let words = table.columns.iter().filter_map(|(name, ty)| {
            let Kind::OneOf(words) = &ty.value.kind else {
                return None;
            };
            let (name, words) = (words_type(table, name), words.iter().map(word));
            Some(quote! {
                #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
                #[serde(rename_all = "snake_case")]
                pub enum #name { #(#words,)* }
            })
        });
        quote! {
            #(#words)*
            #[doc = #about]
            #[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
            pub struct #row { #key #(#columns)* }
        }
    });
    quote!(#(#rows)*)
}

/// The tables of Machine and how to read them.
pub fn machine(schema: &Schema) -> TokenStream {
    let tables = schema.tables.iter().map(|(name, table)| {
        let create = format_ident!("{}", name.0.to_uppercase());
        let row = format_ident!("{}", table.row);
        let read = format_ident!("read_{}", table.row.to_snake_case());
        let sql = create_table(name, table);
        let keyed = matches!(table.load, Load::PartsBy(_));
        let own = keyed.then_some(["place", "seq"]).into_iter().flatten();
        let names: Vec<_> = own
            .chain(table.columns.keys().map(|c| c.0.as_str()))
            .collect();
        let names = names.join(",");
        let key = keyed.then(|| quote!(key: Key { place: row.get(0)?, seq: row.get(1)? },));
        let first = if keyed { 2 } else { 0 };
        let fields = table.columns.iter().enumerate().map(|(at, (column, ty))| {
            let value = read_column(table, column, &ty.value, first + at);
            let column = ident(column);
            quote!(#column: #value)
        });
        let more = match &table.order {
            Some(order) => {
                let changed = ident(name);
                let select = format!(
                    "SELECT {names} FROM {} WHERE version>? ORDER BY {}",
                    name.0, order.value.0
                );
                quote! {
                    pub(super) fn #changed(db: &Connection, since: i64) -> Result<Vec<#row>> {
                        let mut query = db.prepare_cached(#select)?;
                        let mut rows = query.query([since])?;
                        let mut out = Vec::new();
                        while let Some(row) = rows.next()? {
                            out.push(#read(row)?);
                        }
                        Ok(out)
                    }
                }
            }
            None => {
                let columns = format_ident!("{}_COLUMNS", table.row.to_uppercase());
                quote!(pub(super) const #columns: &str = #names;)
            }
        };
        quote! {
            pub(super) const #create: &str = #sql;
            #more
            pub(super) fn #read(row: &Row<'_>) -> Result<#row> {
                Ok(#row { #key #(#fields,)* })
            }
        }
    });
    quote!(#(#tables)*)
}

fn read_column(table: &Table, column: &Name, ty: &Type, at: usize) -> TokenStream {
    let at = proc_macro2::Literal::usize_unsuffixed(at);
    let parse = match &ty.kind {
        Kind::Text | Kind::Bool | Kind::Event => return quote!(row.get(#at)?),
        Kind::Id | Kind::Row(_) => quote!(text.parse()?),
        Kind::Rust(_) => quote!(serde_json::from_str(text)?),
        Kind::OneOf(words) => {
            let (name, unknown) = (words_type(table, column), format!("Unknown {} ", column.0));
            let (texts, words) = (words.iter().map(|w| &w.0), words.iter().map(word));
            quote! {
                match text {
                    #(#texts => #name::#words,)*
                    other => bail!(concat!(#unknown, "{}"), other),
                }
            }
        }
    };
    match ty.optional {
        true => quote! {
            match row.get_ref(#at)?.as_str_or_null()? {
                Some(text) => Some(#parse),
                None => None,
            }
        },
        false => quote!({ let text = row.get_ref(#at)?.as_str()?; #parse }),
    }
}

fn create_table(name: &Name, table: &Table) -> String {
    let mut lines = Vec::new();
    let mut indexes = vec![("version", "version".to_owned())];
    let mut id = "TEXT PRIMARY KEY";
    if let Load::PartsBy(by) = &table.load {
        let by = &by.value.0;
        // Several rows may tell about one event, so the ID is not a key here.
        id = "TEXT";
        lines.push("    seq INTEGER PRIMARY KEY REFERENCES events(seq)".into());
        lines.push("    place INTEGER NOT NULL".into());
        indexes = vec![
            ("place", format!("{by},place,seq")),
            ("version", format!("{by},version")),
        ];
    }
    for (column, ty) in table.columns.iter().chain(&table.private) {
        let (base, rule) = match &ty.value.kind {
            Kind::Id if column.0 == "id" => (id, String::new()),
            Kind::Id | Kind::Text | Kind::Rust(_) => ("TEXT", String::new()),
            Kind::Bool => ("INTEGER", " DEFAULT 0".into()),
            Kind::Event => ("INTEGER", " REFERENCES events(seq)".into()),
            Kind::Row(table) => ("TEXT", format!(" REFERENCES {table}(id)")),
            Kind::OneOf(words) => {
                let words: Vec<_> = words.iter().map(|w| format!("'{}'", w.0)).collect();
                let words = words.join(",");
                ("TEXT", format!(" CHECK({} IN ({words}))", column.0))
            }
        };
        let empty = if ty.value.optional { "" } else { " NOT NULL" };
        lines.push(format!("    {} {base}{empty}{rule}", column.0));
    }
    // The last event that changed the row. A client asks for newer ones.
    lines.push("    version INTEGER NOT NULL".into());
    let (name, lines) = (&name.0, lines.join(",\n"));
    let mut sql = format!("CREATE TABLE {name} (\n{lines});\n");
    for (index, columns) in indexes {
        sql += &format!("CREATE INDEX {name}_{index} ON {name}({columns});\n");
    }
    sql
}

/// Continues the list of calls in `api.rs`. Machine handles an event in the
/// function of `actions` with the same name, so a missing one does not compile.
pub fn calls(schema: &Schema) -> TokenStream {
    let mut variants = TokenStream::new();
    let mut calls = TokenStream::new();
    for (name, event) in &schema.events {
        let (handler, about) = (ident(name), &event.about);
        let variant = format_ident!("{}", name.0.to_upper_camel_case());
        let service = format_ident!("{}", event.call.value.group.0.to_upper_camel_case());
        let (method, reply) = (ident(&event.call.value.method), reply(event.reply).0);
        let names: Vec<_> = event.fields.keys().map(ident).collect();
        let types: Vec<_> = event.fields.values().map(|ty| rust(&ty.value)).collect();
        let wire = match names.is_empty() {
            true => quote!(#variant),
            false => quote!(#variant(#(#names),*)),
        };
        variants.extend(match names.is_empty() {
            true => quote!(#variant,),
            false => quote!(#variant(#(#types),*),),
        });
        calls.extend(quote! {
            #variant durable #about Control #service.#method(#(#names: #types),*) => #reply
                [#wire] [actions::#handler(#(#names),*)];
        });
    }
    quote! {
        macro_rules! schema_interactions {
            ($next:ident $($rest:tt)*) => { $next! { $($rest)* [#variants] [#calls] } };
        }
    }
}

/// `Storage` and `Actor` of the Rust client.
pub fn client(schema: &Schema) -> TokenStream {
    let queries = schema.tables.iter().map(|(name, table)| {
        let (method, about) = (ident(name), &table.about);
        let row = format_ident!("{}", table.row);
        match &table.load {
            Load::Whole => quote! {
                #[doc = #about]
                pub fn #method(&self) -> Live<Rows<#row>> {
                    Live::new(&self.0, |state| Ok(Rows {
                        rows: state.store.#method()?,
                        is_complete: true,
                    }))
                }
            },
            Load::PartsBy(by) => {
                let by = ident(&by.value);
                quote! {
                    #[doc = #about]
                    pub fn #method(&self, #by: Uuid, last: u32) -> Live<Rows<#row>> {
                        Live::new(&self.0, move |state| storage::#method(state, #by, last))
                            .window(#by, last)
                    }
                }
            }
        }
    });
    let actions = schema.events.iter().map(|(name, event)| {
        let (method, about) = (ident(name), &event.about);
        let variant = format_ident!("{}", name.0.to_upper_camel_case());
        let names: Vec<_> = event.fields.keys().map(ident).collect();
        let (types, values): (Vec<_>, Vec<_>) = names
            .iter()
            .zip(event.fields.values())
            .map(|(name, ty)| match (&ty.value.kind, ty.value.optional) {
                (Kind::Text, false) => (quote!(impl Into<String>), quote!(#name.into())),
                _ => (rust(&ty.value), quote!(#name)),
            })
            .unzip();
        let call = match names.is_empty() {
            true => quote!(Interaction::#variant),
            false => quote!(Interaction::#variant(#(#values),*)),
        };
        let (reply, value) = reply(event.reply);
        let (output, body) = match value {
            None => (quote!(()), quote!(self.0.run(#call).await)),
            Some(value) => (
                value,
                quote! {
                    match self.0.call(#call).await? {
                        Reply::#reply(value) => Ok(value),
                        other => bail!("Unexpected reply {other:?}"),
                    }
                },
            ),
        };
        quote! {
            #[doc = #about]
            pub async fn #method(&self, #(#names: #types),*) -> Result<#output> { #body }
        }
    });
    quote! {
        impl Storage { #(#queries)* }
        impl Actor { #(#actions)* }
    }
}

/// Its name and the value it carries.
fn reply(reply: Reply) -> (Ident, Option<TokenStream>) {
    let value = match reply {
        Reply::Selected | Reply::Queued => Some(quote!(Uuid)),
        Reply::SwitchQueued | Reply::Submitted => None,
    };
    (format_ident!("{reply:?}"), value)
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
    let base = match &ty.kind {
        Kind::OneOf(_) => words_type(table, column).into_token_stream(),
        Kind::Rust(name) => format_ident!("{name}").into_token_stream(),
        _ => return rust(ty),
    };
    optional(base, ty)
}

fn rust(ty: &Type) -> TokenStream {
    let base = match ty.kind {
        Kind::Id | Kind::Row(_) => quote!(Uuid),
        Kind::Text => quote!(String),
        Kind::Bool => quote!(bool),
        Kind::Event => quote!(i64),
        Kind::OneOf(_) | Kind::Rust(_) => unreachable!("only columns have these types"),
    };
    optional(base, ty)
}

fn optional(base: TokenStream, ty: &Type) -> TokenStream {
    match ty.optional {
        true => quote!(Option<#base>),
        false => base,
    }
}
