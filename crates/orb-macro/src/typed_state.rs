//! Independent, scoped state schemas and structural codecs. Author serialization is unrelated.
use crate::{Candidate, Payload, ShapeKind, State, foreign, wit};
use heck::ToUpperCamelCase;
use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use std::collections::{BTreeMap, BTreeSet};
use syn::{Ident, Type, spanned::Spanned};

#[derive(Clone)]
pub(crate) enum Ty {
    Primitive(String),
    String,
    List(Box<Ty>),
    Option(Box<Ty>),
    Tuple(Vec<Ty>),
    Result(Option<Box<Ty>>, Option<Box<Ty>>),
    Named(usize),
}
#[derive(Clone)]
pub(crate) struct Field {
    pub(crate) ident: Ident,
    pub(crate) ty: Ty,
}
pub(crate) struct Node {
    pub(crate) ident: Ident,
    pub(crate) scope: usize,
    pub(crate) kind: NodeKind,
}
pub(crate) enum NodeKind {
    Record(Vec<Field>),
    Enum(Vec<(Ident, Case)>),
}
pub(crate) enum Case {
    None,
    Value(Ty),
    Fields(Vec<Field>),
}
pub(crate) struct Schema {
    pub(crate) fields: Vec<Field>,
    pub(crate) nodes: Vec<Node>,
    service: Ident,
}

impl Schema {
    pub(crate) fn binding_name(&self) -> String {
        format!("state-{}", wit::kebab(&self.service))
    }
    pub(crate) fn init_name(&self) -> String {
        format!("{}-init", self.binding_name())
    }
    pub(crate) fn binding_identity(&self, package: &str) -> String {
        identity(package, &self.binding_name())
    }
    pub(crate) fn init_identity(&self, package: &str) -> String {
        identity(package, &self.init_name())
    }
    pub(crate) fn patch_borrowed(&self) -> bool {
        self.fields.iter().any(|f| self.borrowed(&f.ty))
    }
    fn borrowed(&self, ty: &Ty) -> bool {
        match ty {
            Ty::Primitive(_) => false,
            Ty::String | Ty::List(_) => true,
            Ty::Option(t) => self.borrowed(t),
            Ty::Tuple(ts) => ts.iter().any(|t| self.borrowed(t)),
            Ty::Result(ok, err) => ok.iter().chain(err.iter()).any(|t| self.borrowed(t)),
            Ty::Named(i) => match &self.nodes[*i].kind {
                NodeKind::Record(fs) => fs.iter().any(|f| self.borrowed(&f.ty)),
                NodeKind::Enum(cs) => cs.iter().any(|(_, c)| match c {
                    Case::None => false,
                    Case::Value(t) => self.borrowed(t),
                    Case::Fields(fs) => fs.iter().any(|f| self.borrowed(&f.ty)),
                }),
            },
        }
    }
    pub(crate) fn root_mirror(&self) -> Ident {
        format_ident!("Value")
    }
    fn name(id: usize) -> String {
        if id == 0 {
            "value".into()
        } else {
            format!("state-type-{id}")
        }
    }
    fn mirror(id: usize) -> Ident {
        if id == 0 {
            format_ident!("Value")
        } else {
            format_ident!("StateType{id}")
        }
    }
    fn spelling(ty: &Ty) -> String {
        match ty {
            Ty::Primitive(p) => match p.as_str() {
                "i8" => "s8",
                "i16" => "s16",
                "i32" => "s32",
                "i64" => "s64",
                "f32" => "f32",
                "f64" => "f64",
                p => p,
            }
            .into(),
            Ty::String => "string".into(),
            Ty::List(t) => format!("list<{}>", Self::spelling(t)),
            Ty::Option(t) => format!("option<{}>", Self::spelling(t)),
            Ty::Tuple(ts) => format!(
                "tuple<{}>",
                ts.iter().map(Self::spelling).collect::<Vec<_>>().join(", ")
            ),
            Ty::Result(ok, err) => match (ok, err) {
                (None, None) => "result".into(),
                (Some(ok), None) => format!("result<{}>", Self::spelling(ok)),
                (None, Some(err)) => format!("result<_, {}>", Self::spelling(err)),
                (Some(ok), Some(err)) => {
                    format!("result<{}, {}>", Self::spelling(ok), Self::spelling(err))
                }
            },
            Ty::Named(id) => Self::name(*id),
        }
    }
    pub(crate) fn wit(&self) -> String {
        let mut text = format!("\ninterface {} {{\n", self.binding_name());
        for (id, node) in self.nodes.iter().enumerate() {
            let name = Self::name(id);
            match &node.kind {
                NodeKind::Record(fields) => text.push_str(&record(&name, fields)),
                NodeKind::Enum(cases) if cases.iter().all(|(_, c)| matches!(c, Case::None)) => text
                    .push_str(&format!(
                        "  enum {name} {{ {} }}\n",
                        cases
                            .iter()
                            .map(|(i, _)| wit::escaped(&wit::kebab(i)))
                            .collect::<Vec<_>>()
                            .join(", ")
                    )),
                NodeKind::Enum(cases) => {
                    for (case, payload) in cases {
                        if let Case::Fields(fields) = payload {
                            text.push_str(&record(&format!("{name}-{}", wit::kebab(case)), fields));
                        }
                    }
                    text.push_str(&format!("  variant {name} {{\n"));
                    for (case, payload) in cases {
                        let c = wit::escaped(&wit::kebab(case));
                        let payload = match payload {
                            Case::None => String::new(),
                            Case::Value(ty) => format!("({})", Self::spelling(ty)),
                            Case::Fields(_) => format!("({name}-{})", wit::kebab(case)),
                        };
                        text.push_str(&format!("    {c}{payload},\n"));
                    }
                    text.push_str("  }\n");
                }
            }
        }
        text.push_str("  record cursor { owner: u64, revision: u64 }\n  record snapshot { cursor: cursor, value: value }\n");
        for field in &self.fields {
            let name = wit::kebab(&field.ident);
            let ty = Self::spelling(&field.ty);
            match &field.ty {
                Ty::List(inner) => {
                    text.push_str(&format!("  record {name}-entry {{ index: u32, value: {} }}\n  variant {name}-change {{ keep, replace({ty}), update(list<{name}-entry>) }}\n",Self::spelling(inner)));
                }
                _ => text.push_str(&format!("  variant {name}-change {{ keep, set({ty}) }}\n")),
            }
        }
        text.push_str("  record patch {\n");
        for f in &self.fields {
            let n = wit::kebab(&f.ident);
            text.push_str(&format!("    {}: {n}-change,\n", wit::escaped(&n)));
        }
        text.push_str("  }\n  variant commit { stored(cursor), retained(snapshot) }\n  current: func() -> cursor;\n  read: func() -> snapshot;\n  apply: func(expected: cursor, change: patch) -> commit;\n}\n");
        text.push_str(&format!("interface {} {{\n  use {}.{{value}};\n  initial: func() -> value;\n  validate: func(value: value) -> result<_, string>;\n}}\n",self.init_name(),self.binding_name()));
        text
    }
    pub(crate) fn attributes(&self, package: &str) -> Vec<String> {
        self.nodes
            .iter()
            .enumerate()
            .flat_map(|(id, node)| {
                if matches!(&node.kind,NodeKind::Enum(cases) if cases.iter().all(|(_,case)|matches!(case,Case::None))){return Vec::new();}
                let mut out = vec![format!(
                    "{}/{}",
                    self.binding_identity(package),
                    Self::name(id)
                )];
                if let NodeKind::Enum(cases) = &node.kind {
                    for (case, payload) in cases {
                        if matches!(payload, Case::Fields(_)) {
                            out.push(format!(
                                "{}/{}-{}",
                                self.binding_identity(package),
                                Self::name(id),
                                wit::kebab(case)
                            ));
                        }
                    }
                }
                out
            })
            .collect()
    }
}
fn record(name: &str, fields: &[Field]) -> String {
    let mut text = format!("  record {name} {{\n");
    for f in fields {
        text.push_str(&format!(
            "    {}: {},\n",
            wit::escaped(&wit::kebab(&f.ident)),
            Schema::spelling(&f.ty)
        ));
    }
    text.push_str("  }\n");
    text
}
fn identity(package: &str, name: &str) -> String {
    let (p, v) = package.split_once('@').expect("versioned package");
    format!("{p}/{name}@{v}")
}

pub(crate) fn analyze(
    states: &[State],
    candidates: &[Candidate],
    modules: &foreign::Modules,
) -> syn::Result<Vec<Schema>> {
    states
        .iter()
        .map(|state| {
            let mut builder = Builder {
                candidates,
                modules,
                nodes: Vec::new(),
                ids: BTreeMap::new(),
                active: BTreeSet::new(),
            };
            builder.node(&state.ident, state.scope)?;
            let fields = match &builder.nodes[0].kind {
                NodeKind::Record(f) => f.clone(),
                _ => unreachable!(),
            };
            Ok(Schema {
                fields,
                nodes: builder.nodes,
                service: state.service.clone().expect("resolved state owner"),
            })
        })
        .collect()
}
struct Builder<'a> {
    candidates: &'a [Candidate],
    modules: &'a foreign::Modules,
    nodes: Vec<Node>,
    ids: BTreeMap<(usize, String), usize>,
    active: BTreeSet<(usize, String)>,
}
impl Builder<'_> {
    fn node(&mut self, ident: &Ident, scope: usize) -> syn::Result<usize> {
        let key = (scope, ident.to_string());
        if self.active.contains(&key) {
            return Err(syn::Error::new(
                ident.span(),
                "typed state cannot contain recursive types",
            ));
        }
        if let Some(id) = self.ids.get(&key) {
            return Ok(*id);
        }
        let candidate=self.candidates.iter().find(|c|c.ident==*ident&&c.scope==scope).ok_or_else(||syn::Error::new(ident.span(),"typed state requires locally declared records and enums; resources, maps, external types and free JSON are unsupported"))?;
        crate::unconditional(&candidate.item)?;
        let shape = candidate.translate(self.modules)?;
        let id = self.nodes.len();
        self.ids.insert(key.clone(), id);
        self.active.insert(key.clone());
        self.nodes.push(Node {
            ident: ident.clone(),
            scope,
            kind: NodeKind::Record(Vec::new()),
        });
        let kind = match shape.kind {
            ShapeKind::Record(fields) => NodeKind::Record(self.fields(fields, scope)?),
            ShapeKind::Enum(cases) => {
                NodeKind::Enum(cases.into_iter().map(|c| (c, Case::None)).collect())
            }
            ShapeKind::Variant(cases) => NodeKind::Enum(
                cases
                    .into_iter()
                    .map(|(ident, p)| {
                        Ok((
                            ident,
                            match p {
                                Payload::None => Case::None,
                                Payload::Unnamed(t) => Case::Value(self.ty(&t, scope)?),
                                Payload::Named(f) => Case::Fields(self.fields(f, scope)?),
                            },
                        ))
                    })
                    .collect::<syn::Result<_>>()?,
            ),
        };
        self.nodes[id].kind = kind;
        self.active.remove(&key);
        Ok(id)
    }
    fn fields(&mut self, fields: Vec<(Ident, Type)>, scope: usize) -> syn::Result<Vec<Field>> {
        fields
            .into_iter()
            .map(|(ident, ty)| {
                Ok(Field {
                    ident,
                    ty: self.ty(&ty, scope)?,
                })
            })
            .collect()
    }
    fn ty(&mut self, ty: &Type, scope: usize) -> syn::Result<Ty> {
        self.modules.resolved(ty, scope)?;
        if let Type::Tuple(tuple) = ty {
            if tuple.elems.is_empty() {
                return Err(syn::Error::new(
                    ty.span(),
                    "typed state fields cannot be unit",
                ));
            }
            return Ok(Ty::Tuple(
                tuple
                    .elems
                    .iter()
                    .map(|t| self.ty(t, scope))
                    .collect::<syn::Result<_>>()?,
            ));
        }
        let Type::Path(path) = ty else {
            return Err(syn::Error::new(
                ty.span(),
                "typed state fields require owned portable WIT values",
            ));
        };
        let last = path.path.segments.last().expect("path segment");
        let name = self
            .modules
            .module_type(ty, scope)
            .map(|(ident, _)| ident.to_string())
            .unwrap_or_else(|| last.ident.to_string());
        if matches!(last.arguments, syn::PathArguments::None)
            && let Some((ident, declared_scope)) = self.modules.module_type(ty, scope)
            && self
                .candidates
                .iter()
                .any(|candidate| candidate.ident == ident && candidate.scope == declared_scope)
        {
            return self.node(&ident, declared_scope).map(Ty::Named);
        }
        if matches!(last.arguments, syn::PathArguments::None) {
            if matches!(
                name.as_str(),
                "bool"
                    | "u8"
                    | "u16"
                    | "u32"
                    | "u64"
                    | "i8"
                    | "i16"
                    | "i32"
                    | "i64"
                    | "f32"
                    | "f64"
                    | "char"
            ) {
                return Ok(Ty::Primitive(name));
            }
            if name == "String" {
                return Ok(Ty::String);
            }
        }
        if matches!(name.as_str(), "Vec" | "Option")
            && let syn::PathArguments::AngleBracketed(args) = &last.arguments
            && let [syn::GenericArgument::Type(inner)] = args.args.iter().collect::<Vec<_>>()[..]
        {
            let inner = self.ty(inner, scope)?;
            if name == "Option" && matches!(inner, Ty::Option(_)) {
                return Err(syn::Error::new(
                    ty.span(),
                    "typed state cannot contain nested options; use an explicit enum",
                ));
            }
            return Ok(if name == "Vec" {
                Ty::List(Box::new(inner))
            } else {
                Ty::Option(Box::new(inner))
            });
        }
        if name == "Result"
            && let syn::PathArguments::AngleBracketed(args) = &last.arguments
            && let [
                syn::GenericArgument::Type(ok),
                syn::GenericArgument::Type(err),
            ] = args.args.iter().collect::<Vec<_>>()[..]
        {
            let mut side = |ty: &Type| {
                if matches!(ty,Type::Tuple(tuple) if tuple.elems.is_empty()) {
                    Ok(None)
                } else {
                    self.ty(ty, scope).map(|t| Some(Box::new(t)))
                }
            };
            return Ok(Ty::Result(side(ok)?, side(err)?));
        }
        if let Some((ident, scope)) = self.modules.module_type(ty, scope) {
            return self.node(&ident, scope).map(Ty::Named);
        }
        Err(syn::Error::new_spanned(
            ty,
            "typed state requires locally declared records and enums; resources, maps, external types and free JSON are unsupported",
        ))
    }
}

/// Implement conversions in each declaring scope so private fields remain accessible.
pub(crate) fn mirrors(
    schema: &Schema,
    _state: &State,
    package: &str,
    modules: &[Vec<Ident>],
    facade: &Ident,
) -> Vec<(usize, TokenStream)> {
    let binding = schema.binding_identity(package);
    let imported = crate::hook_path(&binding);
    let method = format_ident!(
        "__tembra_{}_mirror",
        schema.binding_name().replace('-', "_")
    );
    let decode = format_ident!(
        "__tembra_{}_author",
        schema.binding_name().replace('-', "_")
    );
    schema.nodes.iter().enumerate().map(|(id,node)|{
        let ident=&node.ident;let depth=modules[node.scope].len();let root=crate::supers(depth);let bindings=crate::import_module(depth,&imported);let mirror=Schema::mirror(id);
        let encode=match &node.kind {
            NodeKind::Record(fields)=> {let fields=fields.iter().map(|field| {let f=&field.ident;let key=crate::rust_ident(&wit::kebab(f));let value=mirror_value(schema,&field.ty,quote!{ &self.#f },true,node.scope,modules,&method,&decode);quote!{#key:#value?}});quote!{::core::result::Result::Ok(#bindings::#mirror {#(#fields,)*})}},
            NodeKind::Enum(cases)=>{let arms=cases.iter().map(|(case,payload)|{let mcase=format_ident!("{}",wit::kebab(case).to_upper_camel_case());match payload {
                Case::None=>quote!{Self::#case=>::core::result::Result::Ok(#bindings::#mirror::#mcase)},
                Case::Value(ty)=>{let v=mirror_value(schema,ty,quote!{item},true,node.scope,modules,&method,&decode);quote!{Self::#case(item)=>::core::result::Result::Ok(#bindings::#mirror::#mcase(#v?))}},
                Case::Fields(fields)=>{let names=fields.iter().map(|f|&f.ident);let named=format_ident!("{}{}",mirror,wit::kebab(case).to_upper_camel_case());let values=fields.iter().map(|f|{let ident=&f.ident;let key=crate::rust_ident(&wit::kebab(ident));let v=mirror_value(schema,&f.ty,quote!{#ident},true,node.scope,modules,&method,&decode);quote!{#key:#v?}});quote!{Self::#case {#(#names,)*}=>::core::result::Result::Ok(#bindings::#mirror::#mcase(#bindings::#named {#(#values,)*}))}}
            }});quote!{match self {#(#arms,)*}}}
        };
        let decoded=match &node.kind {
            NodeKind::Record(fields)=>{let fields=fields.iter().map(|f|{let ident=&f.ident;let key=crate::rust_ident(&wit::kebab(ident));let value=mirror_value(schema,&f.ty,quote!{value.#key},false,node.scope,modules,&method,&decode);quote!{#ident:#value}});quote!{Self {#(#fields,)*}}},
            NodeKind::Enum(cases)=>{let arms=cases.iter().map(|(case,payload)|{let mcase=format_ident!("{}",wit::kebab(case).to_upper_camel_case());match payload {
                Case::None=>quote!{#bindings::#mirror::#mcase=>Self::#case},
                Case::Value(ty)=>{let v=mirror_value(schema,ty,quote!{item},false,node.scope,modules,&method,&decode);quote!{#bindings::#mirror::#mcase(item)=>Self::#case(#v)}},
                Case::Fields(fields)=>{let values=fields.iter().map(|f|{let ident=&f.ident;let key=crate::rust_ident(&wit::kebab(ident));let v=mirror_value(schema,&f.ty,quote!{item.#key},false,node.scope,modules,&method,&decode);quote!{#ident:#v}});quote!{#bindings::#mirror::#mcase(item)=>Self::#case {#(#values,)*}}}
            }});quote!{match value {#(#arms,)*}}}
        };
        let root_wrappers=(id==0).then(||quote!{
            pub(crate) fn __tembra_state_to_mirror(&self)->::core::result::Result<#bindings::#mirror,#root __tembra_state::String>{self.#method()}
            pub(crate) fn __tembra_state_from_mirror(value:#bindings::#mirror)->Self{Self::#decode(value)}
        });
        (node.scope,quote!{::#facade::__guest! {impl #ident {
            pub(crate) fn #method(&self)->::core::result::Result<#bindings::#mirror,#root __tembra_state::String>{extern crate alloc;#encode}
            pub(crate) fn #decode(value:#bindings::#mirror)->Self{extern crate alloc;#decoded}
            #root_wrappers
        }}})
    }).collect()
}
#[allow(clippy::too_many_arguments)]
fn mirror_value(
    schema: &Schema,
    ty: &Ty,
    value: TokenStream,
    encode: bool,
    scope: usize,
    modules: &[Vec<Ident>],
    method: &Ident,
    decode: &Ident,
) -> TokenStream {
    match ty {
        Ty::Named(id) => {
            let node = &schema.nodes[*id];
            let root = crate::supers(modules[scope].len());
            let author = crate::from_root(&modules[node.scope], &node.ident);
            if encode {
                quote! {(#value).#method()}
            } else {
                quote! {#root #author::#decode(#value)}
            }
        }
        Ty::Primitive(p) if encode && matches!(p.as_str(), "f32" | "f64") => {
            quote! {{let value=*(#value);if !value.is_finite(){::core::result::Result::Err(alloc::string::String::from("typed state cannot store NaN or infinite floats"))}else{::core::result::Result::Ok(if value==0.0 {0.0}else{value})}}}
        }
        Ty::Primitive(_) => {
            if encode {
                quote! {::core::result::Result::Ok::<_,alloc::string::String>(*(#value))}
            } else {
                value
            }
        }
        Ty::String => {
            if encode {
                quote! {::core::result::Result::Ok::<_,alloc::string::String>((#value).clone())}
            } else {
                value
            }
        }
        Ty::List(inner) => {
            let v = mirror_value(
                schema,
                inner,
                quote! {item},
                encode,
                scope,
                modules,
                method,
                decode,
            );
            if encode {
                quote! {(#value).iter().map(|item|#v).collect::<::core::result::Result<alloc::vec::Vec<_>,alloc::string::String>>()}
            } else {
                quote! {(#value).into_iter().map(|item|#v).collect()}
            }
        }
        Ty::Option(inner) => {
            let v = mirror_value(
                schema,
                inner,
                quote! {item},
                encode,
                scope,
                modules,
                method,
                decode,
            );
            if encode {
                quote! {(#value).as_ref().map(|item|#v).transpose()}
            } else {
                quote! {(#value).map(|item|#v)}
            }
        }
        Ty::Result(ok, err) => {
            let arms=[(ok,"Ok"),(err,"Err")].into_iter().map(|(side,tag)|{
                let case=format_ident!("{tag}");
                let wrap=quote!{::core::result::Result::#case};
                match side {
                    Some(ty)=>{let item=mirror_value(schema,ty,quote!{item},encode,scope,modules,method,decode);if encode{quote!{#wrap(item)=>::core::result::Result::Ok(#wrap(#item?))}}else{quote!{#wrap(item)=>#wrap(#item)}}},
                    None=>if encode{quote!{#wrap(())=>::core::result::Result::Ok::<_,alloc::string::String>(#wrap(()))}}else{quote!{#wrap(())=>#wrap(())}},
                }
            });
            quote! {match #value {#(#arms,)*}}
        }
        Ty::Tuple(types) => {
            let fields = types.iter().enumerate().map(|(i, ty)| {
                let i = syn::Index::from(i);
                let value = if encode {
                    quote! { &(#value).#i }
                } else {
                    quote! { (#value).#i }
                };
                let v = mirror_value(schema, ty, value, encode, scope, modules, method, decode);
                if encode {
                    quote! {#v?}
                } else {
                    v
                }
            });
            if encode {
                quote! {::core::result::Result::Ok::<_,alloc::string::String>((#(#fields,)*))}
            } else {
                quote! {(#(#fields,)*)}
            }
        }
    }
}
