//! Rust for each crate that needs a part of the schema.
use crate::{Kind, Load, Name, Reply, Schema, Table, Type};
use heck::ToUpperCamelCase;
use proc_macro2::{Ident, TokenStream};
use quote::{format_ident, quote};

pub(crate) fn format(code: TokenStream) -> Result<String, String> {
    let file = syn::parse2(code).map_err(|e| format!("generated code is broken: {e}"))?;
    Ok(prettyplease::unparse(&file))
}

/// The rows as clients see them.
pub fn rows(schema: &Schema) -> TokenStream {
    let rows = schema.tables.values().map(|table| {
        let (row, about) = (format_ident!("{}", table.row), &table.about);
        let names = table.columns.keys().map(ident);
        let types = table.columns.values().map(|ty| rust(&ty.value));
        quote! {
            #[doc = #about]
            #[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
            pub struct #row { #(pub #names: #types,)* }
        }
    });
    quote!(#(#rows)*)
}

/// The tables of Machine and what has changed in them.
pub fn machine(schema: &Schema) -> TokenStream {
    let tables = schema.tables.iter().map(|(name, table)| {
        let (create, read) = (format_ident!("{}", name.0.to_uppercase()), ident(name));
        let row = format_ident!("{}", table.row);
        let sql = create_table(name, table);
        let names: Vec<_> = table.columns.keys().map(|c| c.0.as_str()).collect();
        let select = format!(
            "SELECT {} FROM {} WHERE version>? ORDER BY {}",
            names.join(","),
            name.0,
            table.order.value.0
        );
        let fields = table.columns.iter().enumerate().map(|(at, (column, ty))| {
            let (column, at) = (ident(column), proc_macro2::Literal::usize_unsuffixed(at));
            match (&ty.value.kind, ty.value.optional) {
                (Kind::Id | Kind::Row(_), false) => {
                    quote!(#column: row.get_ref(#at)?.as_str()?.parse()?)
                }
                (Kind::Id | Kind::Row(_), true) => quote! {
                    #column: row.get_ref(#at)?.as_str_or_null()?.map(str::parse).transpose()?
                },
                _ => quote!(#column: row.get(#at)?),
            }
        });
        quote! {
            pub(super) const #create: &str = #sql;

            pub(super) fn #read(db: &Connection, since: i64) -> Result<Vec<#row>> {
                let mut query = db.prepare_cached(#select)?;
                let mut rows = query.query([since])?;
                let mut out = Vec::new();
                while let Some(row) = rows.next()? {
                    out.push(#row { #(#fields,)* });
                }
                Ok(out)
            }
        }
    });
    quote!(#(#tables)*)
}

fn create_table(name: &Name, table: &Table) -> String {
    let columns = table.columns.iter().chain(&table.private);
    let mut lines: Vec<_> = columns
        .map(|(column, ty)| {
            let (base, link) = match &ty.value.kind {
                Kind::Id if column.0 == "id" => ("TEXT PRIMARY KEY", String::new()),
                Kind::Id | Kind::Text => ("TEXT", String::new()),
                Kind::Bool => ("INTEGER", String::new()),
                Kind::Event => ("INTEGER", " REFERENCES events(seq)".into()),
                Kind::Row(table) => ("TEXT", format!(" REFERENCES {table}(id)")),
            };
            let rule = match (&ty.value.kind, ty.value.optional) {
                (_, true) => "",
                (Kind::Bool, _) => " NOT NULL DEFAULT 0",
                _ => " NOT NULL",
            };
            format!("    {} {base}{rule}{link}", column.0)
        })
        .collect();
    // The last event that changed the row. A client asks for newer ones.
    lines.push("    version INTEGER NOT NULL".into());
    let name = &name.0;
    format!(
        "CREATE TABLE {name} (\n{});\nCREATE INDEX {name}_version ON {name}(version);\n",
        lines.join(",\n")
    )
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
        let Load::Whole = table.load;
        quote! {
            #[doc = #about]
            pub fn #method(&self) -> Live<Rows<#row>> {
                Live::new(&self.0, |state| Ok(Rows {
                    rows: state.store.#method()?,
                    is_complete: true,
                }))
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

fn rust(ty: &Type) -> TokenStream {
    let base = match ty.kind {
        Kind::Id | Kind::Row(_) => quote!(Uuid),
        Kind::Text => quote!(String),
        Kind::Bool => quote!(bool),
        Kind::Event => quote!(i64),
    };
    match ty.optional {
        true => quote!(Option<#base>),
        false => base,
    }
}
