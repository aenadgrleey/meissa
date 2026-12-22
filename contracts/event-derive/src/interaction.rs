//! Export only explicitly callable commands. The SDK consumes the emitted tokens
//! in its own crate, so domain events never link the client or provider crates.
use heck::ToSnakeCase;
use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::{
    Attribute, Error, Fields, Ident, Result, Token, Type, Variant, parenthesized,
    parse::{Parse, ParseStream},
    punctuated::Punctuated,
};

// An ordinary DialogEvent::Cancel becomes Dialogs.cancel. SessionEvent
// contains several services, so its declaration supplies a service per group.
fn default_service(domain: &Ident) -> Ident {
    let name = domain.to_string();
    let singular = name.strip_suffix("Event").unwrap_or(&name);
    format_ident!("{}s", singular)
}

// A journal event can require Machine-owned IDs absent from the public call.
struct Input {
    wire: Ident,
    args: Vec<(Ident, Type)>,
    target: syn::Expr,
    fields: TokenStream,
}

impl Parse for Input {
    fn parse(input: ParseStream) -> Result<Self> {
        let wire = input.parse()?;
        let args;
        parenthesized!(args in input);
        let args = Punctuated::<_, Token![,]>::parse_terminated_with(&args, |arg| {
            let name = arg.parse()?;
            arg.parse::<Token![:]>()?;
            Ok((name, arg.parse()?))
        })?;
        input.parse::<Token![=>]>()?;
        let target = input.parse()?;
        let fields = if input.is_empty() {
            quote!()
        } else {
            input.parse::<Token![,]>()?;
            input.parse()?
        };
        Ok(Self {
            wire,
            args: args.into_iter().collect(),
            target,
            fields,
        })
    }
}

// Rust lowers each line of a /// comment to a separate doc attribute.
// Remove the conventional space after the slashes, preserving Markdown layout.
fn description(attrs: &[Attribute]) -> String {
    let mut lines = Vec::new();
    for attr in attrs {
        if let syn::Meta::NameValue(doc) = &attr.meta
            && doc.path.is_ident("doc")
            && let syn::Expr::Lit(value) = &doc.value
            && let syn::Lit::Str(text) = &value.lit
        {
            let line = text.value();
            lines.push(line.strip_prefix(' ').unwrap_or(&line).to_owned());
        }
    }
    lines.join("\n")
}

fn optional<'a>(attrs: &'a [Attribute], key: &str) -> Result<Option<&'a Attribute>> {
    let mut matching = attrs.iter().filter(|a| a.path().is_ident(key));
    let first = matching.next();
    if let Some(extra) = matching.next() {
        return Err(Error::new_spanned(extra, format!("duplicate #[{key}]")));
    }
    Ok(first)
}

pub(super) struct Exports {
    name: Option<Ident>,
    variants: TokenStream,
    calls: TokenStream,
}

impl Exports {
    pub fn new(attrs: &[Attribute]) -> Result<Self> {
        Ok(Self {
            name: optional(attrs, "export_interactions")?
                .map(Attribute::parse_args)
                .transpose()?,
            variants: TokenStream::new(),
            calls: TokenStream::new(),
        })
    }

    pub fn add(
        &mut self,
        domain: &Ident,
        variant: &Variant,
        kind: &Ident,
        retention: &Ident,
    ) -> Result<()> {
        let input = optional(&variant.attrs, "input")?;
        let wire = optional(&variant.attrs, "wire")?;
        let service = optional(&variant.attrs, "service")?;
        let method = optional(&variant.attrs, "method")?;
        let reply = optional(&variant.attrs, "reply")?;
        let access = optional(&variant.attrs, "access")?;
        let Some(attr) = optional(&variant.attrs, "interaction")? else {
            if let Some(extra) = input.or(wire).or(method).or(reply).or(access) {
                return Err(Error::new_spanned(extra, "expected #[interaction]"));
            }
            return Ok(());
        };
        if !matches!(attr.meta, syn::Meta::Path(_)) {
            return Err(Error::new_spanned(
                attr,
                "use the bare #[interaction] marker",
            ));
        }
        if kind != "command" {
            return Err(Error::new_spanned(
                attr,
                "only commands can be interactions",
            ));
        }
        if self.name.is_none() {
            return Err(Error::new_spanned(
                attr,
                "missing #[export_interactions(...)]",
            ));
        }
        let event = &variant.ident;
        let service: Ident = service
            .map(Attribute::parse_args)
            .transpose()?
            .unwrap_or_else(|| default_service(domain));
        let name: Ident = method
            .map(Attribute::parse_args)
            .transpose()?
            .unwrap_or_else(|| format_ident!("{}", event.to_string().to_snake_case()));
        let reply: Ident = reply
            .or(optional(&variant.attrs, "default_reply")?)
            .map(Attribute::parse_args)
            .transpose()?
            .unwrap_or_else(|| syn::parse_quote!(Submitted));
        let access: Ident = access
            .map(Attribute::parse_args)
            .transpose()?
            .unwrap_or_else(|| syn::parse_quote!(Control));
        let (tag, args, build) = if let Some(input) = input {
            if retention != "durable" {
                return Err(Error::new_spanned(
                    input,
                    "journal input requires durable retention",
                ));
            }
            if wire.is_some() {
                return Err(Error::new_spanned(
                    input,
                    "input already specifies a wire name",
                ));
            }
            let Input {
                wire,
                args,
                target,
                fields,
            } = input.parse_args()?;
            (
                wire,
                args,
                quote!(MachineInput::Dialog(#target, #domain::#event #fields)),
            )
        } else {
            let mut args = Vec::new();
            if matches!(variant.fields, Fields::Unnamed(_)) {
                return Err(Error::new_spanned(
                    variant,
                    "use named fields or #[input(...)]",
                ));
            }
            for field in &variant.fields {
                args.push((field.ident.clone().unwrap(), field.ty.clone()));
            }
            let fields = args.iter().map(|(name, _)| name);
            let payload = match variant.fields {
                Fields::Unit => quote!(),
                _ => quote!({ #(#fields),* }),
            };
            let value = quote!(#domain::#event #payload);
            let build = if retention == "durable" {
                // A regular durable command targets the envelope's dialog.
                args.insert(0, (syn::parse_quote!(dialog), syn::parse_quote!(DialogId)));
                quote!(MachineInput::Dialog(dialog, #value))
            } else {
                quote!(MachineInput::Session(#value))
            };
            (event.clone(), args, build)
        };
        let (names, types): (Vec<_>, Vec<_>) = args.into_iter().unzip();
        let pattern = if let Some(legacy) = wire {
            legacy.parse_args::<TokenStream>()?
        } else if names.is_empty() {
            self.variants.extend(quote!(#tag,));
            quote!(#tag)
        } else {
            self.variants.extend(quote!(#tag(#(#types),*),));
            quote!(#tag(#(#names),*))
        };
        let description = description(&variant.attrs);
        self.calls.extend(quote! {
            #event #retention #description
            #access #service.#name(#(#names: #types),*) => #reply
                [#pattern] [#build];
        });
        Ok(())
    }

    pub fn finish(self) -> TokenStream {
        let Some(name) = self.name else {
            return quote!();
        };
        let Self {
            variants, calls, ..
        } = self;
        quote! {
            #[doc(hidden)]
            #[macro_export]
            macro_rules! #name {
                ($next:ident $($rest:tt)*) => {
                    $next! { $($rest)* [#variants] [#calls] }
                };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn description_preserves_paragraphs_and_markdown_indentation() {
        let variant: Variant = syn::parse_quote! {
            /// Queue a message.
            ///
            ///     example()
            #[interaction]
            Send
        };
        assert_eq!(
            description(&variant.attrs),
            "Queue a message.\n\n    example()"
        );
    }
}
