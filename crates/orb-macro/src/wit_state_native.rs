//! Native structural state codecs preserve WIT values without author serialization.
use crate::State;
use crate::wit_state::Schema;
use heck::ToSnakeCase;
use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::Ident;

#[path = "wit_state/native/copy.rs"]
mod copy;
#[path = "wit_state/native/decode.rs"]
mod decode;
#[path = "wit_state/native/encode.rs"]
mod encode;
#[path = "wit_state/native/node.rs"]
mod node;
#[path = "wit_state/native/record.rs"]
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
        duplicate: format_ident!(
            "__tembra_{}_duplicate",
            schema.binding_name().to_snake_case()
        ),
        normalize: format_ident!(
            "__tembra_{}_normalize",
            schema.binding_name().to_snake_case()
        ),
    };
    let mut output = Vec::new();
    for node in &schema.nodes {
        output.push((
            node.scope,
            node::code(&codec, &node.ident, &node.kind, node.scope),
        ));
    }
    let ident = &state.ident;
    let encode = &codec.encode;
    let decode = &codec.decode;
    let duplicate = &codec.duplicate;
    let normalize = if schema.fields.iter().any(|field| codec.floats(&field.ty)) {
        let normalize = &codec.normalize;
        quote! {
            self.#normalize()
                .map_err(|refusal| ::#facade::Error::invalid(::#facade::core::Reason::State, refusal))
        }
    } else {
        quote! { ::core::result::Result::Ok(()) }
    };
    let validate = state.validator.as_ref().map_or_else(
        || quote! { ::core::result::Result::Ok(()) },
        |validator| {
            quote! {
                self.#validator().map_err(|refusal| {
                    ::#facade::Error::invalid(::#facade::core::Reason::StateValidation, refusal)
                })
            }
        },
    );
    output.push((state.scope, quote! {
        ::#facade::__host! {
            impl ::#facade::WitState for #ident {
                const CHECKED_SHAPE: bool = true;

                /// Encode this state with its structural WIT codec.
                fn encode(&self) -> ::#facade::Result<::#facade::serde_json::Value> {
                    self.#encode()
                        .map_err(|refusal| ::#facade::Error::invalid(::#facade::core::Reason::State, refusal))
                }

                /// Decode the canonical value into the author's state type.
                fn decode(value: ::#facade::serde_json::Value) -> ::#facade::Result<Self> {
                    Self::#decode(value)
                        .map_err(|refusal| ::#facade::Error::invalid(::#facade::core::Reason::State, refusal))
                }

                /// Copy this state field by field.
                fn duplicate(&self) -> Self {
                    self.#duplicate()
                }

                /// Refuse a non-finite float and store negative zero as zero.
                fn normalize(&mut self, _: &::#facade::StateContract) -> ::#facade::Result<()> {
                    #normalize
                }

                /// Apply the author's validation rule to this state.
                fn validate(&self, _: &::#facade::StateContract) -> ::#facade::Result<()> {
                    #validate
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
    duplicate: Ident,
    normalize: Ident,
}
