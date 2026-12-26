//! The Rust client.
use super::{Parts, answer, arguments, ident, request};
use crate::{From, Load, Reply, Schema};
use proc_macro2::TokenStream;
use quote::{format_ident, quote};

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
    let views = schema.views.iter().map(|(name, view)| {
        let (method, about) = (ident(name), &view.about);
        let row = format_ident!("{}", view.row);
        quote! {
            #[doc = #about]
            pub fn #method(&self) -> Live<Rows<#row>> {
                Live::new(&self.0, |state| Ok(Rows {
                    rows: state.views.#method.clone().unwrap_or_default(),
                    is_complete: true,
                }))
            }
        }
    });
    let events = schema.events.iter().filter(|(_, e)| e.from == From::Client);
    let actions = events.map(|(name, event)| {
        let (method, about) = (ident(name), &event.about);
        let Parts {
            names,
            types,
            values,
        } = arguments(&event.fields);
        let request = request(name, &values);
        let asked = quote!(self.run(#request).await?);
        let (output, value) = match event.reply {
            // The storage already has what it says.
            Reply::Directory => (quote!(()), quote!(#asked; Ok(()))),
            reply => answer(reply, asked),
        };
        quote! {
            #[doc = #about]
            pub async fn #method(&self, #(#names: #types),*) -> Result<#output> { #value }
        }
    });
    quote! {
        impl Storage { #(#queries)* #(#views)* }
        impl Actor { #(#actions)* }
    }
}
