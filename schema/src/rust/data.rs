//! Tables and views.
use super::{column_type, ident, rust, word, words_type};
use crate::{Kind, Load, Name, Schema, Table, Type};
use heck::ToSnakeCase;
use proc_macro2::TokenStream;
use quote::{format_ident, quote};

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
    let views = views(schema);
    quote!(#(#rows)* #views)
}

/// The lists Machine puts together, and what a connection sends of them.
fn views(schema: &Schema) -> TokenStream {
    let rows = schema.views.values().map(|view| {
        let (row, about) = (format_ident!("{}", view.row), &view.about);
        let names = view.columns.keys().map(ident);
        let types = view.columns.values().map(|ty| rust(&ty.value));
        quote! {
            #[doc = #about]
            #[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
            pub struct #row { #(pub #names: #types,)* }
        }
    });
    let names: Vec<_> = schema.views.keys().map(ident).collect();
    let types = schema
        .views
        .values()
        .map(|view| format_ident!("{}", view.row));
    quote! {
        #(#rows)*
        /// Lists that are sent as a whole. None means that nothing has changed.
        #[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
        #[serde(default)]
        pub struct Views {
            #(#[serde(skip_serializing_if = "Option::is_none")] pub #names: Option<Vec<#types>>,)*
        }
        impl Views {
            /// Take over what is new and return only that.
            pub fn update(&mut self, new: Self) -> Self {
                let mut changed = Self::default();
                #(if new.#names.is_some() && new.#names != self.#names {
                    self.#names = new.#names.clone();
                    changed.#names = new.#names;
                })*
                changed
            }
        }
    }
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
        Kind::Text | Kind::Bool | Kind::Event | Kind::Number => return quote!(row.get(#at)?),
        Kind::Count | Kind::Path => unreachable!("tables do not store these types"),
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
            Kind::Number => ("INTEGER", String::new()),
            Kind::Count | Kind::Path => unreachable!("tables do not store these types"),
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
