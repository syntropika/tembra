//! Record fields share the structural state codec and exact member checks.
use super::Codec;
use crate::typed_state::Field;
use crate::wit;
use proc_macro2::TokenStream;
use quote::quote;
use syn::Ident;
use tembra_contracts::javascript_name;

impl Codec<'_> {
    /// Encode a record from borrowed author fields.
    pub(super) fn record_encode(
        &self,
        fields: &[Field],
        value: impl Fn(&Ident) -> TokenStream,
        scope: usize,
    ) -> TokenStream {
        let facade = self.facade;
        let members = fields.iter().map(|field| {
            let key = javascript_name(&wit::kebab(&field.ident));
            let written = self.encode(&field.ty, value(&field.ident), scope);
            quote! {
                object.insert(::std::string::String::from(#key), #written?);
            }
        });
        quote! {
            {
                let mut object = ::#facade::serde_json::Map::new();
                #(#members)*
                ::core::result::Result::<_, ::std::string::String>::Ok(
                    ::#facade::serde_json::Value::Object(object)
                )
            }
        }
    }

    /// Decode exactly the fields of a record or a named variant payload.
    pub(super) fn record_decode(
        &self,
        fields: &[Field],
        built: TokenStream,
        value: TokenStream,
        scope: usize,
    ) -> TokenStream {
        let facade = self.facade;
        let members = fields.iter().map(|field| {
            let ident = &field.ident;
            let key = javascript_name(&wit::kebab(ident));
            let read = self.decode(&field.ty, quote! { item }, scope);
            quote! {
                #ident: {
                    let item = object.remove(#key)
                        .ok_or_else(|| ::std::format!("missing state field `{}`", #key))?;
                    #read?
                },
            }
        });
        quote! {
            match #value {
                ::#facade::serde_json::Value::Object(mut object) => {
                    let value = #built { #(#members)* };
                    if object.is_empty() {
                        ::core::result::Result::<_, ::std::string::String>::Ok(value)
                    } else {
                        ::core::result::Result::Err(::std::string::String::from(
                            "unexpected state record field"
                        ))
                    }
                },
                _ => ::core::result::Result::Err(::std::string::String::from(
                    "expected a state record object"
                )),
            }
        }
    }
}
