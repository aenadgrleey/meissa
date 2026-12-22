mod interaction;
use proc_macro::TokenStream;
use quote::quote;
use syn::{
    Attribute, Data, DeriveInput, Error, Fields, Ident, Result, Token, Variant, parse_macro_input,
    punctuated::Punctuated,
};

#[proc_macro_derive(
    Event,
    attributes(
        kind,
        scope,
        retention,
        interaction,
        service,
        method,
        reply,
        default_reply,
        access,
        input,
        wire,
        export_interactions
    )
)]
pub fn event(tokens: TokenStream) -> TokenStream {
    let input = parse_macro_input!(tokens as DeriveInput);
    expand(input).unwrap_or_else(|e| e.into_compile_error().into())
}

fn attribute<'a>(variant: &'a Variant, key: &str) -> Result<&'a Attribute> {
    let mut attrs = variant.attrs.iter().filter(|a| a.path().is_ident(key));
    let attr = attrs
        .next()
        .ok_or_else(|| Error::new_spanned(&variant.ident, format!("missing #[{key}(...)]")))?;
    if let Some(extra) = attrs.next() {
        return Err(Error::new_spanned(
            extra,
            format!("duplicate #[{key}(...)]"),
        ));
    }
    Ok(attr)
}

fn expand(input: DeriveInput) -> Result<TokenStream> {
    let Data::Enum(data) = input.data else {
        return Err(Error::new_spanned(input.ident, "Event requires an enum"));
    };
    let name = input.ident;
    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();
    let mut exports = interaction::Exports::new(&input.attrs)?;
    let mut arms = Vec::new();
    for variant in data.variants {
        let kind: Ident = attribute(&variant, "kind")?.parse_args()?;
        let retention: Ident = attribute(&variant, "retention")?.parse_args()?;
        exports.add(&name, &variant, &kind, &retention)?;
        let kind = match kind.to_string().as_str() {
            "command" => quote!(Command),
            "fact" => quote!(Fact),
            "feedback" => quote!(Feedback),
            _ => {
                return Err(Error::new_spanned(
                    kind,
                    "expected command, fact or feedback",
                ));
            }
        };
        let retention = match retention.to_string().as_str() {
            "durable" => quote!(Durable),
            "ephemeral" => quote!(Ephemeral),
            _ => {
                return Err(Error::new_spanned(
                    retention,
                    "expected durable or ephemeral",
                ));
            }
        };
        let scopes = attribute(&variant, "scope")?
            .parse_args_with(Punctuated::<Ident, Token![,]>::parse_separated_nonempty)?;
        let mut seen = std::collections::HashSet::new();
        let mut groups = Vec::new();
        for scope in scopes {
            if !seen.insert(scope.to_string()) {
                return Err(Error::new_spanned(scope, "duplicate scope"));
            }
            groups.push(match scope.to_string().as_str() {
                "owner_machine" => quote!(OwnerMachine),
                "other_machines" => quote!(OtherMachines),
                "remotes" => quote!(Remotes),
                _ => {
                    return Err(Error::new_spanned(
                        scope,
                        "expected owner_machine, other_machines or remotes",
                    ));
                }
            });
        }
        let ident = variant.ident;
        let fields = match variant.fields {
            Fields::Unit => quote!(),
            Fields::Unnamed(_) => quote!((..)),
            Fields::Named(_) => quote!({ .. }),
        };
        arms.push(quote! {
            Self::#ident #fields => (
                ::dialog_events::Kind::#kind,
                &[#(::dialog_events::Scope::#groups),*],
                ::dialog_events::Retention::#retention,
            )
        });
    }
    let exports = exports.finish();
    Ok(quote! {
        #exports
        impl #impl_generics #name #ty_generics #where_clause {
            const fn event_attributes(&self) -> (::dialog_events::Kind, &'static [::dialog_events::Scope], ::dialog_events::Retention) {
                match self { #(#arms,)* }
            }
            pub const fn kind(&self) -> ::dialog_events::Kind { self.event_attributes().0 }
            pub const fn scope(&self) -> &'static [::dialog_events::Scope] { self.event_attributes().1 }
            pub const fn retention(&self) -> ::dialog_events::Retention { self.event_attributes().2 }
        }
    }.into())
}
