//! Requests to Machine and records of its journal.
use super::{Parts, answer, arguments, debug, ident, request, rust, word};
use crate::{Access, Event, Reply, Schema};
use indexmap::IndexMap;
use proc_macro2::TokenStream;
use quote::{format_ident, quote};

/// Requests, their JSON names, the methods of a raw connection and the trait
/// Machine has to implement. Without a function for every event it does not compile.
pub fn requests(schema: &Schema) -> TokenStream {
    let mut variants = TokenStream::new();
    let mut structs = TokenStream::new();
    let mut calls = TokenStream::new();
    let mut access = TokenStream::new();
    let mut handlers = TokenStream::new();
    let mut arms = TokenStream::new();
    let mut operations = TokenStream::new();
    let mut groups: IndexMap<&str, TokenStream> = IndexMap::new();
    for (name, event) in &schema.events {
        let Event { about, fields, .. } = event;
        let (variant, handler) = (word(name), ident(name));
        let (group, method) = (&event.call.value.group.0, &event.call.value.method);
        let call = format!("{group}.{}", method.0);
        let names: Vec<_> = fields.keys().map(ident).collect();
        let types: Vec<_> = fields.values().map(|ty| rust(&ty.value)).collect();
        let plain: Vec<_> = names.iter().map(|name| quote!(#name)).collect();
        let pattern = request(name, &plain);
        variants.extend(match names.is_empty() {
            true => quote!(#variant,),
            false => quote!(#variant(#(#types),*),),
        });
        structs.extend(quote! {
            #[derive(Deserialize, JsonSchema)]
            #[serde(deny_unknown_fields)]
            pub(super) struct #variant { #(pub(super) #names: #types,)* }
        });
        calls.extend(quote! {
            #call => {
                let args::#variant { #(#names),* } = serde_json::from_value(args)?;
                #pattern
            }
        });
        let kind = debug(&event.access);
        if !matches!(event.access, Access::Control) {
            let rest = (!names.is_empty()).then(|| quote!((..)));
            access.extend(quote!(Self::#variant #rest => Access::#kind,));
        }
        let (output, reply) = (value(event.reply), debug(&event.reply));
        handlers.extend(quote! {
            #[doc = #about]
            fn #handler(&mut self, #(#names: #types),*) -> Result<#output>;
        });
        let result = quote!(self.#handler(#(#names),*)?);
        arms.extend(match output.is_empty() || output.to_string() == "()" {
            true => quote!(#pattern => { #result; Reply::#reply }),
            false => quote!(#pattern => Reply::#reply(#result),),
        });
        let (title, reply) = (variant.to_string(), reply.to_string());
        operations.extend(quote! {
            (#group, json!({
                "event": #title,
                "description": #about,
                "method": #call,
                "args": schema_for!(args::#variant),
                "access": Access::#kind,
                "reply": #reply,
            })),
        });
        let Parts {
            names,
            types,
            values,
        } = arguments(fields);
        let method = ident(method);
        let request = request(name, &values);
        let (output, value) = answer(event.reply, quote!(self.0.dispatch(#request).await?));
        groups.entry(group).or_default().extend(quote! {
            #[doc = #about]
            pub async fn #method(&mut self, #(#names: #types),*) -> Result<#output> { #value }
        });
    }
    let groups = groups.iter().map(|(name, methods)| {
        let (title, group) = (
            word(&crate::Name(name.to_string())),
            format_ident!("{name}"),
        );
        let title = format_ident!("{title}Calls");
        quote! {
            pub struct #title<'a>(pub(crate) &'a mut MachineClient);
            impl #title<'_> {
                /// Describe this group's methods locally, without sending a request.
                pub fn describe(&self) -> Value { group_description(#name) }
                #methods
            }
            impl MachineClient {
                pub fn #group(&mut self) -> #title<'_> { #title(self) }
            }
        }
    });
    quote! {
        /// A request to Machine, as it travels.
        #[derive(Debug, Serialize, Deserialize, JsonSchema)]
        #[schemars(rename = "Request")]
        pub enum Interaction { #variants }

        mod args {
            use super::*;
            #structs
        }

        impl Interaction {
            /// Read a request by its public name, before it is authorized.
            pub fn from_call(method: &str, args: Map<String, Value>) -> Result<Self> {
                let args = Value::Object(args);
                Ok(match method {
                    #calls
                    _ => bail!("Unknown SDK method {method}"),
                })
            }

            pub fn access(&self) -> Access {
                match self { #access _ => Access::Control }
            }
        }

        /// What Machine does for every event of the schema.
        pub trait Handler {
            #handlers

            fn handle(&mut self, request: Interaction) -> Result<Reply> {
                Ok(match request { #arms })
            }
        }

        /// The group of every operation and its description.
        fn operations() -> Vec<(&'static str, Value)> { vec![#operations] }

        #(#groups)*
    }
}

fn value(reply: Reply) -> TokenStream {
    super::reply_value(reply).unwrap_or(quote!(()))
}

/// The records and who gets them.
pub fn journal(schema: &Schema) -> TokenStream {
    let mut variants = TokenStream::new();
    let mut about = TokenStream::new();
    for (name, record) in &schema.journal {
        let variant = word(name);
        let (body, any) = if let Some(values) = &record.value {
            let types = values.types().iter().map(rust);
            (quote!((#(#types),*)), quote!((..)))
        } else if record.fields.is_empty() {
            (quote!(), quote!())
        } else {
            let names = record.fields.keys().map(ident);
            let types = record.fields.values().map(|ty| rust(&ty.value));
            (quote!({ #(#names: #types),* }), quote!({ .. }))
        };
        variants.extend(quote!(#variant #body,));
        let kind = debug(&record.kind);
        let to = record.to.iter().map(debug);
        let kept = format_ident!("{}", if record.saved { "Durable" } else { "Ephemeral" });
        about.extend(quote! {
            Self::#variant #any => (Kind::#kind, &[#(Scope::#to),*], Retention::#kept),
        });
    }
    quote! {
        #[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
        pub enum DialogEvent { #variants }

        impl DialogEvent {
            const fn about(&self) -> (Kind, &'static [Scope], Retention) {
                match self { #about }
            }
            pub const fn kind(&self) -> Kind { self.about().0 }
            pub const fn scope(&self) -> &'static [Scope] { self.about().1 }
            pub const fn retention(&self) -> Retention { self.about().2 }
        }
    }
}
