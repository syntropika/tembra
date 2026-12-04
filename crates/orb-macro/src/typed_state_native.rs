//! Native structural state codecs preserve WIT values without author serialization.
use crate::State;
use crate::typed_state::Schema;
use heck::ToSnakeCase;
use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::Ident;

#[path = "typed_state/native/decode.rs"]
mod decode;
#[path = "typed_state/native/encode.rs"]
mod encode;
#[path = "typed_state/native/node.rs"]
mod node;
#[path = "typed_state/native/record.rs"]
mod record;

/// Generate each codec beside the author's fields, where their visibility permits access.
pub(crate) fn code(
    schema: &Schema,
    state: &State,
    modules: &[Vec<Ident>],
    facade: &Ident,
) -> Vec<(usize, TokenStream)> {
    let codec = Codec {
        schema,
        modules,
        facade,
        encode: format_ident!("__tembra_{}_encode", schema.binding_name().to_snake_case()),
        decode: format_ident!("__tembra_{}_decode", schema.binding_name().to_snake_case()),
    };
    let mut output = Vec::new();
    for node in &schema.nodes {
        output.push((
            node.scope,
            node::code(&codec, &node.ident, &node.kind, node.scope),
        ));
    }
    let ident = &state.ident;
    let root = crate::supers(modules[state.scope].len());
    let encode = &codec.encode;
    let decode = &codec.decode;
    let validate = state.validator.as_ref().map_or_else(
        || quote! { ::core::result::Result::Ok(()) },
        |validator| quote! { self.#validator() },
    );
    let validate_value = if state.validator.is_some() {
        quote! {
            Self::#decode(value.clone()).and_then(|state|
                <Self as #root __tembra_state::NativeState>::validate(&state)
            )
        }
    } else {
        quote! {
            let _ = value;
            ::core::result::Result::Ok(())
        }
    };
    output.push((state.scope, quote! {
        ::#facade::__host! {
            impl #root __tembra_state::NativeState for #ident {
                /// Encode this state with its structural WIT codec.
                fn encode(&self)
                    -> ::core::result::Result<::#facade::serde_json::Value, ::std::string::String>
                {
                    self.#encode()
                }

                /// Decode the canonical value into the author's state type.
                fn decode(value: ::#facade::serde_json::Value)
                    -> ::core::result::Result<Self, ::std::string::String>
                {
                    Self::#decode(value)
                }

                /// Apply the author's validation rule to this state.
                fn validate(&self) -> ::core::result::Result<(), ::std::string::String> {
                    #validate
                }

                /// Validate a canonical value when the state declares an author rule.
                fn validate_value(value: &::#facade::serde_json::Value)
                    -> ::core::result::Result<(), ::std::string::String>
                {
                    #validate_value
                }
            }
        }
    }));
    output
}

/// State-specific helper names avoid collisions when multiple states share an author type.
struct Codec<'a> {
    schema: &'a Schema,
    modules: &'a [Vec<Ident>],
    facade: &'a Ident,
    encode: Ident,
    decode: Ident,
}
