//! The macro's reading of a module, checked on its output: the WIT it derives, the manifest it
//! embeds and the errors it reports. The generated bindings themselves compile in the examples.
//! The helpers that expand a module and read its output serve the other test modules too.
use super::{Options, expand, expansion, metadata::Metadata, primary_crate_dir};
use std::ffi::{OsStr, OsString};
use std::path::Path;
use syn::{Expr, Item, ItemMod, Lit, UnOp};

/// Expand a module under `#[orb(package = ...)]` and parse the generated module back.
fn orb(package: &str, module: &str) -> syn::Result<ItemMod> {
    orb_with(options(package, None), module)
}

/// A string literal, as written on the attribute.
pub(crate) fn literal(text: &str) -> syn::LitStr {
    syn::LitStr::new(text, proc_macro2::Span::call_site())
}

fn options(package: &str, wit: Option<&std::path::Path>) -> Options {
    Options {
        package: Some(literal(package)),
        wit: wit.map(|dir| dir.display().to_string()),
        ..Options::default()
    }
}

/// A directory holding one consumed WIT package, under the system's temporary directory. Another
/// test module starts `name` with a prefix of its own: the modules use the same names, and the
/// tests run at once.
pub(crate) fn consumed(name: &str, wit: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("tembra-orb-macro-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("package.wit"), wit).unwrap();
    dir
}

/// The generated module as one token string, for looking up generated items.
pub(crate) fn tokens(module: &ItemMod) -> String {
    quote::quote!(#module).to_string()
}

fn orb_with(options: Options, module: &str) -> syn::Result<ItemMod> {
    orb_as(options, Metadata::named("book"), module)
}

/// Expand a module with the given options and manifest table, and parse the generated module back.
fn orb_as(options: Options, metadata: Metadata, module: &str) -> syn::Result<ItemMod> {
    let module: ItemMod = syn::parse_str(module).expect("a module");
    syn::parse2(expand(options, module, Ok(metadata), None)?)
}

fn expanded(package: &str, module: &str) -> ItemMod {
    orb(package, module).unwrap_or_else(|error| panic!("{error}"))
}

pub(crate) fn expanded_with(options: Options, module: &str) -> ItemMod {
    orb_with(options, module).unwrap_or_else(|error| panic!("{error}"))
}

fn refused(package: &str, module: &str) -> String {
    refused_with(options(package, None), module)
}

pub(crate) fn refused_with(options: Options, module: &str) -> String {
    match orb_with(options, module) {
        Err(error) => error.to_string(),
        Ok(_) => panic!("the module was accepted"),
    }
}

/// The message of the module's refusal and the source text the error falls on, which the tests
/// read through proc-macro2's span locations.
pub(crate) fn refused_on(options: Options, module: &str) -> (String, String) {
    match orb_with(options, module) {
        Err(error) => (
            error.to_string(),
            error.span().source_text().unwrap_or_default(),
        ),
        Ok(_) => panic!("the module was accepted"),
    }
}

fn items(module: &ItemMod) -> &[Item] {
    &module.content.as_ref().expect("a body").1
}

/// The derived WIT, from the generated `WIT` constant.
pub(crate) fn wit(module: &ItemMod) -> String {
    constant(module, "WIT")
}

/// The text of a generated string constant of the module.
fn constant(module: &ItemMod, name: &str) -> String {
    items(module)
        .iter()
        .find_map(|item| match item {
            Item::Const(constant) if constant.ident == name => match &*constant.expr {
                Expr::Lit(literal) => match &literal.lit {
                    Lit::Str(text) => Some(text.value()),
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        })
        .unwrap_or_else(|| panic!("the {name} constant"))
}

/// The JSON of the `tembra:manifest` section, if the module embeds one.
pub(crate) fn manifest(module: &ItemMod) -> Option<String> {
    items(module).iter().find_map(|item| match item {
        Item::Static(section) if section.ident == "__TEMBRA_MANIFEST" => match &*section.expr {
            Expr::Unary(deref) if matches!(deref.op, UnOp::Deref(_)) => match &*deref.expr {
                Expr::Lit(literal) => match &literal.lit {
                    Lit::ByteStr(bytes) => Some(String::from_utf8(bytes.value()).unwrap()),
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        },
        _ => None,
    })
}

/// The items the module's native side wraps in `::tembra::__host!`, in the module itself, for an
/// empty `path`, or in the sub-module at `path`, as one token string, once they parse as items;
/// empty where the module has none.
fn native(module: &ItemMod, path: &[&str]) -> String {
    let mut items = items(module);
    for segment in path {
        items = items
            .iter()
            .find_map(|item| match item {
                Item::Mod(inner) if inner.ident == segment => {
                    Some(&inner.content.as_ref().expect("a body").1[..])
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("the sub-module `{segment}`"));
    }
    items
        .iter()
        .filter_map(|item| match item {
            Item::Macro(invocation) => {
                let path = &invocation.mac.path;
                (quote::quote!(#path).to_string() == ":: tembra :: __host").then(|| {
                    let tokens = &invocation.mac.tokens;
                    syn::parse2::<syn::File>(tokens.clone()).unwrap_or_else(|error| {
                        panic!("the native items do not parse: {error}\n{tokens}")
                    });
                    tokens.to_string()
                })
            }
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The native items of a module the native side does not cover yet, as `native` reads them, for a
/// module without inputs or the `context` option, named as `orb_with` names it: `orb()` and
/// `orb_named`, which answer the error naming what, `message`, where the runtime is linked.
pub(crate) fn unsupported(message: &str) -> String {
    let doc = format!(
        " The Orb for a native host, which the native side does not build yet: it answers an error with the code `unsupported`, saying that {message}. A component build of the module is unaffected."
    );
    quote::quote! {
        #[doc = #doc]
        pub fn orb() -> ::tembra::Result<::tembra::Orb> {
            orb_named("book", 1u32)
        }

        #[doc = #doc]
        pub fn orb_named(name: &str, api_version: u32) -> ::tembra::Result<::tembra::Orb> {
            let _ = (name, api_version);
            ::core::result::Result::Err(::tembra::Error::new(
                ::tembra::core::Code::Unsupported,
                "native",
                #message
            ))
        }
    }
    .to_string()
}

const PACKAGE: &str = "example:book@1.0.0";

fn ledger(attribute: &str) -> String {
    format!(
        "mod book {{
            pub mod ledger {{
                {attribute}
                pub struct Ledger;
                impl Ledger {{
                    /// How many entries the ledger holds.
                    pub fn count() -> u32 {{ 0 }}
                }}
            }}
        }}"
    )
}

#[test]
fn a_plain_service_derives_its_interface_and_embeds_no_manifest() {
    let module = expanded(PACKAGE, &ledger("#[service]"));
    assert_eq!(
        wit(&module),
        "package example:book@1.0.0;\n\ninterface ledger {\n  /// How many entries the ledger holds.\n  count: func() -> u32;\n}\n\nworld book {\n  export ledger;\n}\n"
    );
    assert_eq!(manifest(&module), None);
}

#[test]
fn the_bindings_come_from_the_wit_bindgen_the_facade_pins() {
    // The generated code follows the derive rules and the flags lowering of one wit-bindgen
    // version, so the facade picks it, not the author's crate: the expansion calls `generate!`
    // through the facade's re-export, reaches the bindings' runtime there, and names no
    // `wit_bindgen` crate of the author's.
    let generated = tokens(&expanded(PACKAGE, &ledger("#[service]")));
    for expected in [
        ":: tembra :: __wit_bindgen :: generate !",
        "runtime_path : \"::tembra::__wit_bindgen::rt\"",
        "bitflags_path : \"::tembra::__wit_bindgen::rt::bitflags\"",
    ] {
        assert!(generated.contains(expected), "{expected}\n{generated}");
    }
    assert!(!generated.contains(":: wit_bindgen"), "{generated}");
}

/// How many paths of an expansion's tokens start at the facade named `tembra`: each `::tembra` but
/// those continuing a path through a bindings' module of the kernel's `tembra:guest` package,
/// `self::tembra`, `super::tembra` or `exports::tembra`.
fn facade_paths(generated: &str) -> usize {
    let through_bindings: usize = ["self", "super", "exports"]
        .iter()
        .map(|module| generated.matches(&format!("{module} :: tembra ")).count())
        .sum();
    generated.matches(":: tembra ").count() - through_bindings
}

/// The tokens of an expansion through the facade named `sdk`, with the facade named `tembra`: in
/// its paths, in the paths of the bindings' runtime, which are strings, and in the error channel a
/// component build's refusal names.
fn through_tembra(renamed: &str) -> String {
    renamed
        .replace(":: sdk ", ":: tembra ")
        .replace("\"::sdk::", "\"::tembra::")
        .replace("`sdk::Result`", "`tembra::Result`")
}

/// A guest that depends on the facade under another name, `sdk = { package = "tembra", .. }`,
/// names it with `crate = ".."` on the attribute, as serde and tokio take theirs: every path the
/// expansion writes through the facade takes that name, in the component's side, in the native
/// side's wrapper and in the copies of a module a `#[cfg]` makes, which go through the macro again,
/// while the bindings' modules of the kernel's `tembra:guest` package keep theirs. Without the
/// option the name is `tembra`. A value that is not a name the crate's code can write is refused at
/// the literal.
#[test]
fn the_crate_option_names_the_facade_dependency() {
    use proc_macro2::TokenStream;
    use quote::quote;
    let attribute = |tail: TokenStream| quote!(package = "example:counter@1.0.0", context #tail);
    let generated = |module: &str, tail: TokenStream| {
        expansion(attribute(tail), syn::parse_str(module).unwrap()).to_string()
    };
    let plain = generated(COUNTER, quote!());
    assert_eq!(generated(COUNTER, quote!(, crate = "tembra")), plain);
    let renamed = generated(COUNTER, quote!(, crate = "sdk"));
    for expected in [
        ":: sdk :: __wit_bindgen :: generate !",
        "runtime_path : \"::sdk::__wit_bindgen::rt\"",
        "bitflags_path : \"::sdk::__wit_bindgen::rt::bitflags\"",
        ":: sdk :: __host !",
        ":: sdk :: __guest ! { # [doc = r\" The principal, address, cancellation and diagnostics of the current callback.\"] pub mod context",
        "exports :: example :: counter :: state_counter_init",
    ] {
        assert!(renamed.contains(expected), "{expected}\n{renamed}");
    }
    assert!(facade_paths(&plain) > 0, "{plain}");
    assert_eq!(facade_paths(&renamed), 0, "{renamed}");
    assert_eq!(through_tembra(&renamed), plain);
    let copies = generated(
        &COUNTER.replace("pub fn add", "#[cfg(test)] pub fn add"),
        quote!(, crate = "sdk"),
    );
    assert!(
        copies.contains(
            "# [:: sdk :: orb (package = \"example:counter@1.0.0\" , context , crate = \"sdk\")]"
        ),
        "{copies}"
    );
    assert_eq!(facade_paths(&copies), 0, "{copies}");
    for value in ["my-sdk", "::sdk", "sdk::orb", "crate", ""] {
        let error = match super::options(attribute(quote!(, crate = #value))) {
            Err(error) => error.to_string(),
            Ok(_) => panic!("`{value}` was accepted"),
        };
        assert_eq!(
            error,
            "`crate` names the facade dependency as the crate's code writes it, a Rust identifier: #[sdk::orb(crate = \"sdk\", ..)] for `sdk = { package = \"tembra\", .. }`",
            "{value}"
        );
    }
    let error = match super::options(attribute(quote!(, krate = "sdk"))) {
        Err(error) => error.to_string(),
        Ok(_) => panic!("`krate` was accepted"),
    };
    assert!(
        error.contains("context, no_std, crate = \"name\")]"),
        "{error}"
    );
}

/// The native side reaches the facade by the name `crate = ".."` gives it too: in `orb()`, the
/// registration, client and codecs of each service, the guard of its objects' address, a method's
/// error channel, which the author spells through that name, the native `context`, the state, the
/// resources of the Orb's root, a WIT resource's functions and handle, the imports, plain and by
/// key, the contributions, and the `orb()` of a module it does not cover yet, which answers an
/// error. The rest of the expansion is the same.
#[test]
fn the_native_side_reaches_the_facade_by_its_name() {
    let admission = consumed("facade-contribution", ADMISSION_WIT);
    let pace = consumed("facade-import", PACE_WIT);
    let clock = || vec![literal("example:pace/clock@1.0.0")];
    for (wit, imported, module, reached) in [
        (
            None,
            false,
            "mod book {
                #[resource]
                pub struct Beads(u32);
                impl Beads {
                    #[open]
                    fn open() -> Self { Beads(0) }
                }
                pub mod ledger {
                    #[state]
                    pub struct Count { pub total: i64 }
                    #[service(key = main)]
                    pub struct Ledger;
                    impl Ledger {
                        pub fn add(by: i64) -> i64 { by }
                        pub fn checked(by: i64) -> ::tembra::Result<i64> { Ok(by) }
                        pub fn lend() -> Pen { Pen { ink: 0 } }
                    }
                    #[wit_resource]
                    pub struct Pen { pub ink: u32 }
                    impl Pen { pub fn ink(&self) -> u32 { self.ink } }
                }
            }",
            ":: sdk :: Code :: Forbidden",
        ),
        (
            Some(&admission),
            false,
            "mod book {
                #[resource]
                pub struct Counts(u32);
                impl Counts {
                    #[open]
                    fn open() -> Self { Counts(0) }
                }
                pub mod filters {
                    use super::guard;
                    #[hook(\"example:admission/guard@1.0.0\", priority = -7)]
                    pub fn admit(input: guard::Admission) -> guard::Admission { input }
                }
            }",
            "orb : :: sdk :: Orb",
        ),
        (
            Some(&pace),
            true,
            "mod book {
                pub mod ledger {
                    use super::{clock, clock_ref};
                    #[service]
                    pub struct Ledger;
                    impl Ledger {
                        pub async fn count() -> u64 { clock::wait(1).await }
                        pub async fn at(key: String) -> u64 {
                            clock_ref::get(vec![key]).await.unwrap().wait(1).await
                        }
                        pub fn latest(tick: clock::Tick) -> clock::Tick { tick }
                    }
                }
            }",
            ":: sdk :: AcquisitionOptions",
        ),
        (
            None,
            false,
            "mod book {
                #[hook(composition = series, input = Admission)]
                pub struct Guard;
                pub struct Admission { pub value: i32 }
                pub mod ledger {
                    #[service]
                    pub struct Ledger;
                    impl Ledger { pub fn count() -> u32 { 0 } }
                }
            }",
            ":: sdk :: Hook :: series",
        ),
    ] {
        let generated = |facade: Option<&str>, module: &str| {
            let options = Options {
                context: true,
                facade: facade.map(|name| syn::Ident::new(name, proc_macro2::Span::call_site())),
                imports: if imported { clock() } else { Vec::new() },
                keyed: if imported { clock() } else { Vec::new() },
                ..options(PACKAGE, wit.map(|dir| dir.as_path()))
            };
            tokens(&expanded_with(options, module))
        };
        let plain = generated(None, module);
        assert!(plain.contains("pub fn orb_named"), "{plain}");
        let renamed = generated(Some("sdk"), &module.replace("::tembra::", "::sdk::"));
        assert!(renamed.contains(reached), "{reached}\n{renamed}");
        assert_eq!(facade_paths(&renamed), 0, "{renamed}");
        assert_eq!(through_tembra(&renamed), plain);
    }
}

#[test]
fn a_service_lifetime_goes_to_the_manifest_and_leaves_the_wit_alone() {
    let plain = wit(&expanded(PACKAGE, &ledger("#[service]")));
    let module = expanded(PACKAGE, &ledger("#[service(lifetime = host)]"));
    assert_eq!(wit(&module), plain);
    assert_eq!(
        manifest(&module).as_deref(),
        Some(
            r#"{"contributes":{},"declares":{},"services":{"example:book/ledger@1.0.0":{"lifetime":"host","linger_ms":0}}}"#
        )
    );
    let module = expanded(PACKAGE, &ledger("#[service(linger_ms = 2500)]"));
    assert_eq!(
        manifest(&module).as_deref(),
        Some(
            r#"{"contributes":{},"declares":{},"services":{"example:book/ledger@1.0.0":{"lifetime":"referenced","linger_ms":2500}}}"#
        )
    );
}

/// wit-bindgen's `export!` defines the component's exports as symbols, the kernel's `state-init`
/// and `resources-init` callbacks included, which two Orb crates linked into one native binary
/// would both define: only a component build invokes it.
#[test]
fn only_a_component_build_exports() {
    let module = expanded(
        "example:vault@1.0.0",
        "mod safe {
            #[resource]
            pub struct Banner { pub text: String }
            impl Banner { #[open] pub fn open() -> Self { Banner { text: String::new() } } }
            pub mod vault {
                #[state]
                pub struct Sealed { pub count: u32 }
                #[service]
                pub struct Vault;
                impl Vault { pub fn get() -> u32 { 0 } }
            }
        }",
    );
    let exports: Vec<&syn::ItemMacro> = items(&module)
        .iter()
        .filter_map(|item| match item {
            Item::Macro(invocation) if invocation.mac.path.is_ident("export") => Some(invocation),
            _ => None,
        })
        .collect();
    let generated = tokens(&module);
    assert_eq!(exports.len(), 1, "{generated}");
    assert_eq!(generated.matches("export !").count(), 1, "{generated}");
    let gate = &exports[0].attrs;
    assert_eq!(
        quote::quote!(#(#gate)*).to_string(),
        "# [cfg (target_arch = \"wasm32\")]"
    );
}

/// `context` on the attribute imports the kernel's context interface, alone, and re-exports its
/// generated module under its own name in a component build, through the facade's `__guest!`: a
/// native host gets the native side's `context` instead.
#[test]
fn the_context_option_imports_the_kernel_interface() {
    let module = orb_with(
        Options {
            context: true,
            ..options(PACKAGE, None)
        },
        &ledger("#[service]"),
    )
    .unwrap_or_else(|error| panic!("{error}"));
    assert!(
        wit(&module)
            .contains("world book {\n  import tembra:guest/context@1.0.0;\n  export ledger;\n}"),
        "{}",
        wit(&module)
    );
    let guest: Vec<String> = items(&module)
        .iter()
        .filter_map(|item| match item {
            Item::Macro(invocation) => {
                let path = &invocation.mac.path;
                (quote::quote!(#path).to_string() == ":: tembra :: __guest")
                    .then(|| invocation.mac.tokens.to_string())
            }
            _ => None,
        })
        .collect();
    assert_eq!(guest.len(), 1);
    assert!(guest[0].contains("pub mod context"));
    assert!(guest[0].contains("bindings :: principal () . map_err (refused)"));
    assert!(guest[0].contains(":: tembra :: ContextError :: Outside"));
    let plain = expanded(PACKAGE, &ledger("#[service]"));
    assert!(!wit(&plain).contains("context"));
    assert!(!tokens(&plain).contains("__guest"));
}

/// The Orb module re-exports the kernel's context interface as `context` for the `context` option:
/// an imported or an implemented interface named `context` beside it is an error naming both, an
/// import of the kernel's interface itself is an error asking to remove it, and each expands
/// without the option.
#[test]
fn an_interface_named_context_is_refused_beside_the_context_option() {
    let dir = consumed(
        "notes-context",
        "package example:notes@1.0.0;\ninterface context {\n  topic: func() -> string;\n}\n",
    );
    // The kernel's package, as a contract's `deps/` holds it, for the import of its interface.
    std::fs::create_dir_all(dir.join("deps")).unwrap();
    std::fs::write(
        dir.join("deps").join("tembra-guest.wit"),
        tembra_contracts::guest::SOURCE,
    )
    .unwrap();
    let kernel = "and that of the kernel's interface tembra:guest/context@1.0.0, which the `context` option imports; keep one of them";
    let importing = |identity: &str, context: bool| Options {
        imports: vec![literal(identity)],
        context,
        ..options(PACKAGE, Some(&dir))
    };
    for (identity, message) in [
        (
            "example:notes/context@1.0.0",
            format!("the Orb module would re-export two modules as `context`: that of the imported interface example:notes/context@1.0.0, {kernel}"),
        ),
        (
            "tembra:guest/context@1.0.0",
            "the `context` option imports the kernel's interface tembra:guest/context@1.0.0 already, which the Orb module re-exports as `context`; remove this import".to_owned(),
        ),
    ] {
        let error = refused_with(importing(identity, true), &ledger("#[service]"));
        assert!(error.contains(&message), "{identity}: {error}");
        expanded_with(importing(identity, false), &ledger("#[service]"));
    }
    let topics = "mod topics {
        pub mod topics {
            #[service(\"example:notes/context@1.0.0\")]
            pub struct Topics;
            impl Topics { pub fn topic() -> String { String::new() } }
        }
    }";
    let implementing = |context| Options {
        context,
        ..options("example:topics@1.0.0", Some(&dir))
    };
    let error = refused_with(implementing(true), topics);
    assert!(
        error.contains(&format!("the Orb module would re-export two modules as `context`: that of the implemented interface example:notes/context@1.0.0, {kernel}")),
        "{error}"
    );
    expanded_with(implementing(false), topics);
}

const COUNTER: &str = "mod tally {
    pub mod counter {
        #[state]
        pub struct Count { pub total: i64 }
        impl Count {
            #[validate]
            pub fn validate(&self) -> Result<(), String> {
                if self.total < 0 { Err(String::from(\"negative\")) } else { Ok(()) }
            }
        }
        #[service]
        pub struct Counter;
        impl Counter {
            pub fn add(by: i64) -> Result<Count, String> { Count::update(|count| count.total += by) }
        }
    }
}";

/// A state with a function marked `#[validate]` runs it on a reload and its `update` answers the
/// refusal; the marker decides, not the name, and the function has one shape. Every state declares
/// itself validated, so a reload checks that the inherited value reads as the state's type.
#[test]
fn a_validated_state_declares_so_and_updates_fallibly() {
    let module = expanded("example:counter@1.0.0", COUNTER);
    let generated = tokens(&module);
    assert!(generated.contains("self . validate () ? ;"), "{generated}");
    assert!(generated.contains("fn validate (value :"), "{generated}");
    assert!(!generated.contains("# [validate]"), "{generated}");
    let text = wit(&module);
    for expected in [
        "add: func(by: s64) -> result<count, string>;",
        "interface state-counter-init",
        "validate: func(value: count) -> result<_, string>;",
    ] {
        assert!(text.contains(expected), "{expected}\n{text}");
    }
    let role: serde_json::Value = serde_json::from_str(&manifest(&module).unwrap()).unwrap();
    assert_eq!(
        role["states"]["example:counter/counter@1.0.0"]["version"],
        1
    );
    let renamed = tokens(&expanded(
        "example:counter@1.0.0",
        &COUNTER.replace(
            "pub fn validate(&self) -> Result<(), String>",
            "fn non_negative(&self) -> Result<(), String>",
        ),
    ));
    assert!(renamed.contains("self . non_negative () ? ;"), "{renamed}");
    let plain = tokens(&expanded(
        "example:counter@1.0.0",
        &COUNTER.replace("#[validate]\n", ""),
    ));
    assert!(plain.contains("pub fn validate (& self)"), "{plain}");
    assert!(!plain.contains("self . validate () ? ;"), "{plain}");
    assert!(plain.contains("WitState for Count"), "{plain}");
    for wrong in [
        "pub fn validate(&mut self) -> Result<(), String>",
        "pub fn validate(&self) -> bool",
        "pub fn validate() -> Result<(), String>",
    ] {
        let error = refused(
            "example:counter@1.0.0",
            &COUNTER.replace("pub fn validate(&self) -> Result<(), String>", wrong),
        );
        assert!(error.contains("#[validate] marks"), "{wrong}: {error}");
    }
    let error = refused(
        "example:counter@1.0.0",
        &COUNTER.replace("#[validate]\n            pub fn validate", "#[validate]\n            pub fn other(&self) -> Result<(), String> { Ok(()) }\n            #[validate]\n            pub fn validate"),
    );
    assert!(
        error.contains("two functions marked #[validate]"),
        "{error}"
    );
}

/// Structural state codecs reject nonfinite floats and normalize zero before storage.
#[test]
fn a_state_json_cannot_hold_is_never_stored() {
    let module = expanded(
        "example:counter@1.0.0",
        "mod tally {
        pub mod counter {
            #[state] #[derive(Default)] pub struct Count { pub amount: f64 }
            #[service] pub struct Counter;
            impl Counter { pub fn amount() -> f64 { Count::read().amount } }
        }
    }",
    );
    let generated = tokens(&module);
    for expected in [
        "state cannot store NaN or infinite floats",
        "is_finite",
        "number == 0.0",
        "__tembra_state_counter_encode",
    ] {
        assert!(generated.contains(expected), "{expected}\n{generated}");
    }
    for obsolete in [
        "storable",
        "DeserializeOwned",
        ":: serde :: Serialize",
        "serde_json :: from_str",
    ] {
        assert!(!generated.contains(obsolete), "{obsolete}\n{generated}");
    }
    assert!(wit(&module).contains("amount: f64"));
}

/// A marker goes on a function of a struct of its kind, in an inherent impl block, and a
/// function carries one role.
#[test]
fn a_marker_goes_where_it_belongs() {
    let error = refused(
        "example:counter@1.0.0",
        &COUNTER.replace("pub fn add(by: i64)", "#[validate] pub fn add(by: i64)"),
    );
    assert!(
        error.contains("#[validate] marks a function of a #[state] struct; `Counter` is not one"),
        "{error}"
    );
    let error = refused(
        "example:counter@1.0.0",
        &COUNTER.replace("#[service]", "#[open] pub fn free() {}\n    #[service]"),
    );
    assert!(error.contains("not on a free function"), "{error}");
    let error = refused(
        "example:counter@1.0.0",
        &COUNTER.replace(
            "#[service]",
            "impl Default for Count { #[validate] fn default() -> Self { Count { total: 0 } } }\n    #[service]",
        ),
    );
    assert!(error.contains("not in a trait impl"), "{error}");
    let error = refused(
        "example:counter@1.0.0",
        &COUNTER.replace("#[validate]", "#[validate] #[open]"),
    );
    assert!(error.contains("carries two markers"), "{error}");
}

const FILTER: &str = "mod filter {
    #[resource]
    pub struct Counts { pub seen: u32 }
    impl Counts {
        #[open]
        pub fn open() -> Counts { Counts { seen: 0 } }
        #[close]
        fn close(self) {}
    }
    pub mod report {
        use super::Counts;
        #[service]
        pub struct Report;
        impl Report {
            pub fn seen() -> u32 { Counts::with(|counts| counts.seen) }
        }
    }
}";

/// A root resource is opened and closed by its marked functions, whatever their names; `#[open]`
/// is required, `#[close]` optional, and each has one shape.
#[test]
fn a_root_resource_is_opened_and_closed_by_its_marked_functions() {
    let module = expanded("example:filter@1.0.0", FILTER);
    assert!(
        wit(&module).contains(
            "world filter {\n  import tembra:guest/resources@1.0.0;\n  export tembra:guest/resources-init@1.0.0;\n  export report;\n}"
        ),
        "{}",
        wit(&module)
    );
    let generated = tokens(&module);
    assert!(
        generated.contains("__TEMBRA_RESOURCE_COUNTS . open (Counts :: open ())"),
        "{generated}"
    );
    assert!(generated.contains("{ value . close () ; }"), "{generated}");
    assert!(!generated.contains("# [open]"), "{generated}");
    let renamed = tokens(&expanded(
        "example:filter@1.0.0",
        &FILTER
            .replace("pub fn open() -> Counts", "fn start() -> Self")
            .replace("fn close(self) {}", "pub fn stop(self) {}"),
    ));
    assert!(
        renamed.contains("__TEMBRA_RESOURCE_COUNTS . open (Counts :: start ())"),
        "{renamed}"
    );
    assert!(renamed.contains("{ value . stop () ; }"), "{renamed}");
    let unclosed = tokens(&expanded(
        "example:filter@1.0.0",
        &FILTER.replace("#[close]\n", ""),
    ));
    assert!(
        unclosed.contains("{ __TEMBRA_RESOURCE_COUNTS . close () ; }"),
        "{unclosed}"
    );
    let error = refused("example:filter@1.0.0", &FILTER.replace("#[open]\n", ""));
    assert!(error.contains("needs a function marked #[open]"), "{error}");
    let error = refused(
        "example:filter@1.0.0",
        &FILTER.replace(
            "pub fn open() -> Counts",
            "pub fn open(seen: u32) -> Counts",
        ),
    );
    assert!(error.contains("#[open] marks"), "{error}");
    let error = refused(
        "example:filter@1.0.0",
        &FILTER.replace("fn close(self) {}", "fn close(&self) {}"),
    );
    assert!(error.contains("#[close] marks"), "{error}");
}

#[test]
fn a_host_lifetime_cannot_linger_and_unknown_options_are_refused() {
    let error = refused(
        PACKAGE,
        &ledger("#[service(lifetime = host, linger_ms = 5)]"),
    );
    assert!(
        error.contains(": host-lifetime objects cannot linger"),
        "{error}"
    );
    // A service a native host alone serves, built by its `#[create]` with `#[local]` methods only,
    // installs with its policy too.
    let pinned = |attribute: &str| {
        format!(
            "mod book {{
                #[inputs]
                pub struct Inputs {{ pub n: u32 }}
                pub mod pinned {{
                    use super::Inputs;
                    use tembra::Declaration;
                    {attribute}
                    pub struct Pinned {{ n: u32 }}
                    impl Pinned {{
                        #[create]
                        fn create(inputs: &Inputs, declaration: &Declaration) -> tembra::Result<Self> {{
                            Ok(Self {{ n: inputs.n }})
                        }}
                        #[local]
                        pub fn peek(&self) -> u32 {{ self.n }}
                    }}
                }}
            }}"
        )
    };
    expanded(PACKAGE, &pinned("#[service(lifetime = host)]"));
    let error = refused(
        PACKAGE,
        &pinned("#[service(lifetime = host, linger_ms = 5)]"),
    );
    assert!(
        error.contains("example:book/pinned@1.0.0: host-lifetime objects cannot linger"),
        "{error}"
    );
    let error = refused(PACKAGE, &ledger("#[service(lifetime = forever)]"));
    assert!(
        error.contains("referenced (the default) or host"),
        "{error}"
    );
    let error = refused(PACKAGE, &ledger("#[service(linger = 5)]"));
    assert!(error.contains("unknown option"), "{error}");
}

/// The kernel's bundled package nests the same from a checkout whose line breaks are `\r\n`: the
/// declaration opens the block, the rest of the file goes inside, and a world resolves it.
#[test]
fn the_kernel_package_nests_from_either_line_break() {
    const GUEST: &str = tembra_contracts::guest::SOURCE;
    let lf = GUEST.replace("\r\n", "\n");
    let crlf = lf.replace('\n', "\r\n");
    let nested = super::wit::nested(&lf).expect("a declaration");
    assert_eq!(super::wit::nested(&crlf).as_deref(), Some(nested.as_str()));
    let (declaration, body) = lf.split_once(";\n").expect("a declaration");
    assert_eq!(
        nested,
        format!("{declaration} {{\n{}}}\n", body.trim_start_matches('\n'))
    );
    let mut resolve = wit_parser::Resolve::default();
    resolve
        .push_str(
            "orb.wit",
            &format!(
                "package example:orb@1.0.0;\nworld orb {{\n  import tembra:guest/state@1.0.0;\n}}\n{nested}"
            ),
        )
        .unwrap_or_else(|error| panic!("{error:#}"));
    assert_eq!(super::wit::nested("interface lonely {}\n"), None);
}

/// A side of a `Result` that carries nothing is left out, as WIT spells it: `result<t>` for
/// `Result<T, ()>`, `result<_, e>` for `Result<(), E>` and `result` for `Result<(), ()>`, the
/// spellings the bindings read back as the author's types. `Option<()>` and `()` as a value have
/// no WIT equivalent.
#[test]
fn a_side_of_a_result_that_carries_nothing_is_left_out() {
    let method = |result: &str| {
        ledger("#[service]").replace(
            "pub fn count() -> u32 { 0 }",
            &format!("pub fn parse(text: String) -> {result} {{ todo!() }}"),
        )
    };
    for (rust, spelled) in [
        ("Result<u32, ()>", "result<u32>"),
        ("Result<(), String>", "result<_, string>"),
        ("Result<(), ()>", "result"),
        ("Result<u32, String>", "result<u32, string>"),
        ("Option<Result<(), ()>>", "option<result>"),
    ] {
        let text = wit(&expanded(PACKAGE, &method(rust)));
        assert!(
            text.contains(&format!("  parse: func(text: string) -> {spelled};\n")),
            "{rust}: {text}"
        );
        let mut resolve = wit_parser::Resolve::default();
        resolve
            .push_str("book.wit", &text)
            .unwrap_or_else(|error| panic!("{rust}: {error:#}\n{text}"));
    }
    for (rust, message) in [
        (
            "Option<()>",
            "`Option<()>` has no WIT equivalent, WIT has no empty value for an option to hold: use `bool`",
        ),
        ("Vec<()>", "`()` has no WIT equivalent as a value"),
        ("(u32, ())", "`()` has no WIT equivalent as a value"),
        (
            "Result<u32>",
            "the macro reads `Result` by its name as `Result<T, E>`",
        ),
    ] {
        let error = refused(PACKAGE, &method(rust));
        assert!(error.contains(message), "{rust}: {error}");
    }
}

/// WIT spells an option of an option, but the runtime refuses it in a signature, as
/// tembra-contracts' resource profile says: a function whose signature holds `Option<Option<T>>`,
/// itself or in a field of a type that enters the WIT, is refused on the parameter or the result
/// that holds it, with the remedy, while an option of another type expands.
#[test]
fn an_option_of_an_option_is_refused() {
    let module = |result: &str, field: &str| {
        format!(
            "mod book {{
                pub struct Found {{ pub at: {field} }}
                pub mod ledger {{
                    use super::Found;
                    #[service]
                    pub struct Ledger;
                    impl Ledger {{
                        pub fn find(key: String) -> {result} {{ todo!() }}
                        pub fn last() -> Found {{ todo!() }}
                    }}
                }}
            }}"
        )
    };
    let text = wit(&expanded(PACKAGE, &module("Option<u32>", "Option<u32>")));
    for expected in [
        "  record found {\n    at: option<u32>,\n  }\n",
        "  find: func(key: string) -> option<u32>;\n",
    ] {
        assert!(text.contains(expected), "{expected}\n{text}");
    }
    for (result, field, function, on) in [
        (
            "Option<Option<u32>>",
            "Option<u32>",
            "find",
            "Option<Option<u32>>",
        ),
        ("Option<u32>", "Option<Option<u32>>", "last", "Found"),
    ] {
        let (error, at) = refused_on(options(PACKAGE, None), &module(result, field));
        assert_eq!(at, on, "{error}");
        assert!(
            error.contains(&format!(
                "`Ledger::{function}` returns `{on}`, which the runtime refuses in a signature: nested options require a tagged option codec; use an enum of the module with a case for each in place of the option of an option"
            )),
            "{result}, {field}: {error}"
        );
    }
}

/// The package, and every identity an attribute names, of an implemented interface, a hook or an
/// import, is a WIT identity: names of kebab-case words of lowercase letters and digits, each word
/// starting with a letter and no name a WIT keyword, and a semantic version when there is one.
/// Anything else is an error on the literal, never a panic or a line of foreign WIT.
#[test]
fn the_identities_on_attributes_are_wit_identities() {
    for (package, problem) in [
        ("example:", "the package name `` is empty"),
        ("example:@1.0.0", "the package name `` is empty"),
        (":greeter@1.0.0", "the namespace `` is empty"),
        (
            "acme:2fa@1.0.0",
            "the package name `2fa` has a word that does not start with a lowercase letter",
        ),
        (
            "acme:two--factor@1.0.0",
            "the package name `two--factor` has an empty word around a `-`",
        ),
        (
            "Acme:greeter@1.0.0",
            "the namespace `Acme` has a word that does not start with a lowercase letter",
        ),
        (
            "acme:greeter_two@1.0.0",
            "the package name `greeter_two` is not kebab-case words of lowercase letters and digits",
        ),
        (
            "acme:list@1.0.0",
            "the package name `list` is a WIT keyword",
        ),
        (
            "acme:greeter@1.0",
            "the version `1.0` is not a semantic version",
        ),
        (
            "acme:greeter@01.0.0",
            "the version `01.0.0` is not a semantic version",
        ),
        (
            "acme:greeter@1.0.0; interface injected {}",
            "the version `1.0.0; interface injected {}` is not a semantic version",
        ),
        (
            "greeter",
            "it has no `:` between the namespace and the package name",
        ),
    ] {
        let error = refused(package, &ledger("#[service]"));
        assert!(
            error.contains(&format!(
                "the package is named namespace:name@version, such as `example:name@1.0.0`; `{package}` is not: {problem}"
            )),
            "{package}: {error}"
        );
    }
    for package in [
        "example:book@1.0.0-rc.1+build.5",
        "example:book",
        "example:book2-v3@0.1.0",
    ] {
        let module = expanded(package, &ledger("#[service]"));
        assert!(
            wit(&module).starts_with(&format!("package {package};\n")),
            "{}",
            wit(&module)
        );
    }
    // The bindings escape a namespace that is a Rust keyword, `self_`, but not a package name.
    let module = expanded("self:book@1.0.0", &ledger("#[service]"));
    assert!(
        tokens(&module).contains("impl super :: exports :: self_ :: book :: ledger :: Guest for"),
        "{}",
        tokens(&module)
    );
    let error = refused("example:self@1.0.0", &ledger("#[service]"));
    assert!(
        error.contains(
            "the package name `self` is a Rust keyword, which the bindings cannot name a module after"
        ),
        "{error}"
    );
    let error = refused(
        PACKAGE,
        &ledger("#[service(\"example:ledger/book@1.0.0;\\nworld injected {}\")]"),
    );
    assert!(
        error.contains("an implemented interface is named namespace:name/interface@version, such as `example:name/interface@1.0.0`"),
        "{error}"
    );
    let error = refused(PACKAGE, &ledger("#[service(\"example:ledger@1.0.0\")]"));
    assert!(
        error.contains("it names no interface after a `/`"),
        "{error}"
    );
    let error = refused(
        PACKAGE,
        &ledger("#[service]").replace(
            "pub mod ledger {",
            "#[hook(\"example:admission/Guard@1.0.0\", priority = 1)]\npub fn block(input: u32) -> u32 { input }\npub mod ledger {",
        ),
    );
    assert!(
        error.contains("a hook is named namespace:name/interface@version")
            && error.contains("the interface name `Guard` has a word that does not start"),
        "{error}"
    );
    let error = refused(
        PACKAGE,
        &ledger("#[service]").replace(
            "pub mod ledger {",
            "#[hook(\"admission/guard@1.0.0\", composition = series)]\npub struct Guard;\npub mod ledger {",
        ),
    );
    assert!(
        error.contains("a hook is named namespace:name/interface@version")
            && error.contains("it has no `:`"),
        "{error}"
    );
    let error = refused_with(
        Options {
            imports: vec![literal("example:ledger/book@1.0.0;\n  export injected;")],
            ..options(PACKAGE, None)
        },
        &ledger("#[service]"),
    );
    assert!(
        error.contains("an imported interface is named namespace:name/interface@version"),
        "{error}"
    );
}

const LEDGER_WIT: &str = "package example:ledger@1.0.0;
interface book {
  record entry { label: string, amount: s64 }
  add: func(entry: entry) -> u32;
  total: func() -> s64;
}
world keeper { export book; }
";

const KEEPER: &str = "mod keeper {
    pub mod keeper {
        use super::book;
        #[service(\"example:ledger/book@1.0.0\")]
        pub struct Keeper;
        impl Keeper {
            pub fn add(entry: book::Entry) -> u32 { 0 }
            pub fn total() -> i64 { 0 }
        }
    }
}";

/// An implemented interface is exported by its identity, never derived, and its generated module
/// is re-exported under its name; the `impl` has the interface's functions the service has, and
/// a function of the service the interface lacks is refused.
#[test]
fn a_service_may_implement_a_consumed_interface() {
    let dir = consumed("keeper", LEDGER_WIT);
    let module = orb_with(options("example:keeper@1.0.0", Some(&dir)), KEEPER)
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(
        wit(&module),
        "package example:keeper@1.0.0;\n\nworld keeper {\n  export example:ledger/book@1.0.0;\n}\n"
    );
    let generated = tokens(&module);
    assert!(
        generated.contains("pub use exports :: example :: ledger :: book ;"),
        "{generated}"
    );
    assert!(
        generated
            .contains("impl super :: exports :: example :: ledger :: book :: Guest for super :: __TembraExports"),
        "{generated}"
    );
    assert!(
        generated.contains("fn add (entry : super :: exports :: example :: ledger :: book :: Entry) -> u32 { Keeper :: add (entry) }"),
        "{generated}"
    );
    // A function the service lacks is left out of the `impl`, for rustc to report on the service.
    let lacking = orb_with(
        options("example:keeper@1.0.0", Some(&dir)),
        &KEEPER.replace("pub fn total() -> i64 { 0 }", ""),
    )
    .unwrap_or_else(|error| panic!("{error}"));
    assert!(
        !tokens(&lacking).contains("fn total"),
        "{}",
        tokens(&lacking)
    );
    let error = refused_with(
        options("example:keeper@1.0.0", Some(&dir)),
        &KEEPER.replace(
            "pub fn total() -> i64 { 0 }",
            "pub fn total() -> i64 { 0 } pub fn extra() {}",
        ),
    );
    assert!(error.contains("is not a function of"), "{error}");
    let error = refused("example:keeper@1.0.0", KEEPER);
    assert!(error.contains("needs wit ="), "{error}");
}

/// Each service gets the signature of its interface as a hidden constant: the digest the kernel
/// computes when it installs a provider, which `plan` gives the service for the derived WIT, so a
/// native Orb of the module declares it and installs. The implemented interface of a consumed
/// package keeps the signature its own contract gives it, with the consumed types shaping it.
#[test]
fn a_service_signature_is_the_one_the_kernel_computes() {
    let module = expanded(
        PACKAGE,
        "mod book {
            pub struct Entry { pub label: String, pub amount: i64 }
            pub enum Refusal { Closed, Over(u32) }
            pub mod ledger {
                use super::{Entry, Refusal};
                #[service]
                pub struct Ledger;
                impl Ledger {
                    pub fn add(entry: Entry) -> Result<u32, Refusal> { Ok(0) }
                }
            }
        }",
    );
    let plan = tembra_contracts::Contract::from_source("book.wit", &wit(&module), Some("book"))
        .unwrap()
        .plan("book", 1, &Default::default())
        .unwrap();
    assert_eq!(plan.orb.services[0].name, "book::example:book/ledger@1.0.0");
    assert_eq!(
        constant(&module, "__TEMBRA_SIGNATURE_LEDGER"),
        plan.orb.services[0].signature.clone().unwrap()
    );
    let generated = tokens(&module);
    assert!(
        generated.contains("# [doc (hidden)] pub const __TEMBRA_SIGNATURE_LEDGER : & str ="),
        "{generated}"
    );

    let dir = consumed("signature", LEDGER_WIT);
    let module = orb_with(options("example:keeper@1.0.0", Some(&dir)), KEEPER)
        .unwrap_or_else(|error| panic!("{error}"));
    let provider = tembra_contracts::Contract::from_dir(&dir, Some("keeper"))
        .unwrap()
        .plan("ledger", 1, &Default::default())
        .unwrap();
    assert_eq!(
        constant(&module, "__TEMBRA_SIGNATURE_KEEPER"),
        provider.orb.services[0].signature.clone().unwrap()
    );
}

/// Every reference to a service object has the members `then`, `release`, `state`, `ready`,
/// `status` and `opaque`, so the kernel refuses a method of one of those names: the macro refuses
/// it first, by the name the kernel compares, for a derived and for an implemented interface.
#[test]
fn a_service_method_may_not_take_a_reserved_member_name() {
    for name in ["then", "release", "state", "ready", "status", "opaque"] {
        let error = refused(
            PACKAGE,
            &ledger("#[service]").replace("pub fn count()", &format!("pub fn {name}()")),
        );
        assert!(
            error.contains(&format!(
                "`Ledger::{name}` is a method named `{name}`, a member every reference to a service object has"
            )),
            "{name}: {error}"
        );
    }
    // The kernel compares the lowerCamelCase spelling, which `then_` shares.
    let error = refused(
        PACKAGE,
        &ledger("#[service]").replace("pub fn count()", "pub fn then_()"),
    );
    assert!(error.contains("is a method named `then`"), "{error}");
    // A name that only contains one is a method like any other.
    let module = expanded(
        PACKAGE,
        &ledger("#[service]").replace("pub fn count()", "pub fn ready_count()"),
    );
    assert!(
        wit(&module).contains("ready-count: func() -> u32;"),
        "{}",
        wit(&module)
    );
    let dir = consumed(
        "reserved",
        &LEDGER_WIT.replace("total: func() -> s64;", "status: func() -> s64;"),
    );
    let error = refused_with(
        options("example:keeper@1.0.0", Some(&dir)),
        &KEEPER.replace("pub fn total()", "pub fn status()"),
    );
    assert!(
        error.contains("example:ledger/book@1.0.0 has a function `status`, a member every reference to a service object has as `status`"),
        "{error}"
    );
}

const ENTRIES_WIT: &str = "package example:ledger@1.0.0;
interface book {
  resource entry {
    constructor(label: string);
    label: func() -> string;
    blank: static func() -> entry;
  }
  open: func(label: string) -> entry;
}
";

/// The resource of an implemented interface is bridged in its struct's own module, as a derived
/// one is: there the author's constructor, methods and static functions are visible whatever
/// their visibility, so the bridge calls them, never the trait's function of the same name. Its
/// native side is there too, which the service's registration calls by its path.
#[test]
fn an_implemented_resource_is_bridged_in_its_own_module() {
    let dir = consumed("entries", ENTRIES_WIT);
    let module = orb_with(
        options("example:keeper@1.0.0", Some(&dir)),
        "mod keeper {
            pub mod keeping {
                pub mod model {
                    pub mod entries {
                        #[wit_resource]
                        pub struct Entry { label: String }
                        impl Entry {
                            #[constructor]
                            fn new(label: String) -> Self { Entry { label } }
                            pub fn label(&self) -> String { self.label.clone() }
                            pub fn blank() -> Entry { Entry::new(String::new()) }
                        }
                    }
                }
                #[service(\"example:ledger/book@1.0.0\")]
                pub struct Keeper;
                impl Keeper {
                    pub fn open(label: String) -> model::entries::Entry { todo!() }
                }
            }
        }",
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let generated = tokens(&module);
    for expected in [
        "impl super :: exports :: example :: ledger :: book :: Guest for super :: __TembraExports { type Entry = super :: keeping :: model :: entries :: Entry ;",
        "pub mod entries { pub struct Entry",
        "} impl super :: super :: super :: exports :: example :: ledger :: book :: GuestEntry for Entry {",
        "extern crate alloc as __tembra_alloc ; :: tembra :: __host ! { impl :: tembra :: portable :: Issuable for Entry {",
        "} } # [cfg_attr (not (target_arch = \"wasm32\") , allow (dead_code))] struct __TembraExports ;",
        "model :: entries :: __tembra_resource_entry (:: tembra :: Service :: new (",
        "fn new (label : __tembra_alloc :: string :: String) -> Self { Entry :: new (label) }",
        "fn label (& self ,) -> __tembra_alloc :: string :: String { Entry :: label (self ,) }",
        "fn blank () -> super :: super :: super :: exports :: example :: ledger :: book :: Entry { super :: super :: super :: exports :: example :: ledger :: book :: Entry :: new (Entry :: blank ()) }",
    ] {
        assert!(generated.contains(expected), "{expected}\n{generated}");
    }
}

const CURSOR_WIT: &str = "package example:ledger@1.0.0;
interface book {
  record entry { label: string, amount: s64 }
  resource cursor {
    constructor();
    current: func() -> entry;
    all: func() -> list<entry>;
    merge: func(other: cursor) -> u32;
  }
  open: func() -> cursor;
}
";

/// The resource of an implemented interface speaks the consumed package's types: its functions
/// reach none of the module's, so a struct of the module named like a consumed record stays the
/// author's, out of the WIT, and the resource takes what its WIT says, an owned handle included.
#[test]
fn an_implemented_resource_reaches_none_of_the_module_types() {
    let dir = consumed("cursor", CURSOR_WIT);
    let module = |extra: &str| {
        format!(
            "mod keeper {{
                {extra}
                pub mod keeper {{
                    use super::book;
                    #[service(\"example:ledger/book@1.0.0\")]
                    pub struct Keeper;
                    impl Keeper {{ pub fn open() -> Cursor {{ Cursor::start() }} }}
                    #[wit_resource]
                    pub struct Cursor {{ at: u32 }}
                    impl Cursor {{
                        #[constructor]
                        pub fn start() -> Self {{ Cursor {{ at: 0 }} }}
                        pub fn current(&self) -> book::Entry {{ todo!() }}
                        pub fn all(&self) -> Vec<book::Entry> {{ todo!() }}
                        pub fn merge(&self, other: book::Cursor) -> u32 {{ self.at }}
                    }}
                }}
            }}"
        )
    };
    let alone = orb_with(options("example:keeper@1.0.0", Some(&dir)), &module(""))
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(
        wit(&alone),
        "package example:keeper@1.0.0;\n\nworld keeper {\n  export example:ledger/book@1.0.0;\n}\n"
    );
    for (extra, kept) in [
        (
            "pub struct Entry { pub note: core::cell::Cell<u32> }",
            "pub struct Entry { pub note : core :: cell :: Cell < u32 > }",
        ),
        (
            "pub struct Entry { pub note: String }
            pub mod notes {
                #[service]
                pub struct Notes;
                impl Notes { pub fn count() -> u32 { 0 } }
            }",
            "pub struct Entry { pub note : String }",
        ),
    ] {
        let module = orb_with(options("example:keeper@1.0.0", Some(&dir)), &module(extra))
            .unwrap_or_else(|error| panic!("{extra}: {error}"));
        let text = wit(&module);
        assert!(!text.contains("record"), "{extra}: {text}");
        let generated = tokens(&module);
        assert!(generated.contains(kept), "{kept}\n{generated}");
        assert!(!generated.contains(":: { Entry }"), "{generated}");
    }
}

/// `import = "..."` on the attribute imports the interface in the world and re-exports its module.
#[test]
fn an_import_enters_the_world_and_is_reexported() {
    let dir = consumed("reader", LEDGER_WIT);
    let module = orb_with(
        Options {
            imports: vec![literal("example:ledger/book@1.0.0")],
            ..options("example:reader@1.0.0", Some(&dir))
        },
        &ledger("#[service]"),
    )
    .unwrap_or_else(|error| panic!("{error}"));
    assert!(
        wit(&module)
            .contains("world book {\n  import tembra:guest/context@1.0.0;\n  import example:ledger/book@1.0.0;\n  export ledger;\n}"),
        "{}",
        wit(&module)
    );
    assert!(tokens(&module).contains("pub mod book {"));
}

/// A Rust name whose WIT name is a keyword of WIT, `list`, `record` or `interface`, is written with
/// WIT's `%` escape wherever the WIT names it, and the bindings are asked for the world the same
/// way; a raw identifier is read without its `r#`.
#[test]
fn a_name_that_is_a_wit_keyword_is_escaped() {
    let module = expanded(
        "example:keywords@1.0.0",
        "mod list {
            pub struct Record { pub result: u32, pub from: Kind }
            pub enum Kind { Record, Variant }
            pub mod interface {
                use super::Record;
                #[wit_resource]
                pub struct Stream { at: u32 }
                impl Stream {
                    #[constructor]
                    pub fn new(with: u32) -> Self { Stream { at: with } }
                    pub fn own(&self) -> u32 { self.at }
                    pub fn tuple() -> Stream { Stream { at: 0 } }
                }
                #[service]
                pub struct Interface;
                impl Interface {
                    pub fn list(from: u32, r#use: String) -> Vec<Record> { todo!() }
                    pub fn future(at: u32) -> Stream { Stream::new(at) }
                }
            }
        }",
    );
    assert_eq!(
        resolved(&module),
        "package example:keywords@1.0.0;\n\ninterface %interface {\n  record %record {\n    %result: u32,\n    %from: kind,\n  }\n  enum kind {\n    %record,\n    %variant,\n  }\n  resource %stream {\n    constructor(%with: u32);\n    %own: func() -> u32;\n    %tuple: static func() -> %stream;\n  }\n  %list: func(%from: u32, %use: string) -> list<%record>;\n  %future: func(at: u32) -> %stream;\n}\n\nworld %list {\n  export %interface;\n}\n"
    );
    assert!(
        tokens(&module).contains("world : \"%list\" ,"),
        "{}",
        tokens(&module)
    );
}

/// A name the bindings spell otherwise than the author is bridged with the bindings' spelling: a
/// function `GET` is `get` and `r#move` is `move_`, a resource `HTTPSession` is `HttpSession`,
/// and a record `HTTPRequest` stays the author's, converted to and from the bindings'
/// `HttpRequest` where a bridge passes it.
#[test]
fn a_name_the_bindings_spell_otherwise_is_bridged() {
    let module = expanded(
        "example:web@1.0.0",
        "mod web {
            pub struct HTTPRequest { pub path: String }
            pub mod http_server {
                use super::HTTPRequest;
                #[wit_resource]
                pub struct HTTPSession { request: HTTPRequest }
                impl HTTPSession {
                    #[constructor]
                    pub fn open(path: String) -> Self { todo!() }
                    pub fn URL(&self) -> String { todo!() }
                    pub fn r#type(&self) -> u32 { 0 }
                }
                #[service]
                pub struct HTTPServer;
                impl HTTPServer {
                    pub fn GET(r#type: u32) -> u32 { r#type }
                    pub fn r#move(path: String) -> HTTPRequest { todo!() }
                    pub fn start(request: HTTPRequest) -> Option<HTTPSession> { None }
                }
            }
        }",
    );
    let text = resolved(&module);
    for expected in [
        "  record http-request {\n",
        "  resource http-session {\n",
        "    url: func() -> string;\n    %type: func() -> u32;\n",
        "  get: func(%type: u32) -> u32;\n  move: func(path: string) -> http-request;\n",
    ] {
        assert!(text.contains(expected), "{expected}\n{text}");
    }
    let generated = tokens(&module);
    let interface = "exports :: example :: web :: http_server";
    let bridge = "super :: exports :: example :: web :: http_server";
    for expected in [
        format!("impl :: core :: convert :: From < HTTPRequest > for {interface} :: HttpRequest"),
        format!("impl :: core :: convert :: From < {interface} :: HttpRequest > for HTTPRequest"),
        "type HttpSession = super :: http_server :: HTTPSession ;".into(),
        "fn get (r#type : u32) -> u32 { HTTPServer :: GET (r#type) }".into(),
        format!(
            "fn move_ (path : String) -> {bridge} :: HttpRequest {{ :: core :: convert :: Into :: into (HTTPServer :: r#move (path)) }}"
        ),
        format!(
            "fn start (request : {bridge} :: HttpRequest) -> Option < {bridge} :: HttpSession > {{ HTTPServer :: start (:: core :: convert :: Into :: into (request)) . map (| item | {bridge} :: HttpSession :: new (item)) }}"
        ),
        format!("impl {bridge} :: GuestHttpSession for HTTPSession"),
        "fn url (& self ,) -> String { HTTPSession :: URL (self ,) }".into(),
        "fn type_ (& self ,) -> u32 { HTTPSession :: r#type (self ,) }".into(),
    ] {
        assert!(generated.contains(&expected), "{expected}\n{generated}");
    }
    assert!(!generated.contains("pub use exports"), "{generated}");
}

/// The author's type keeps the names of its fields and cases, which the bindings spell otherwise,
/// from their WIT names: the conversions name each side's spelling, `userID` and `user_id`,
/// `r#type` and `type_`, `HTTP` and `Http`. A member without a WIT name is refused, and a type
/// that stays out of the WIT keeps any name.
#[test]
fn a_field_or_a_case_the_bindings_name_otherwise_keeps_its_name() {
    let module = |types: &str| {
        format!(
            "mod web {{
                {types}
                pub mod server {{
                    use super::Request;
                    #[service]
                    pub struct Server;
                    impl Server {{ pub fn get() -> Request {{ todo!() }} }}
                }}
            }}"
        )
    };
    let bindings = "exports :: example :: web :: server";
    let into = ":: core :: convert :: Into :: into";
    for (types, wit_text, outward, inward) in [
        (
            "pub struct Request { pub userID: u32 }",
            "  record request {\n    user-id: u32,\n  }\n",
            format!("Self {{ user_id : {into} (value . userID) }}"),
            format!("Self {{ userID : {into} (value . user_id) }}"),
        ),
        (
            "pub struct Request { pub r#type: u32 }",
            "  record request {\n    %type: u32,\n  }\n",
            format!("Self {{ type_ : {into} (value . r#type) }}"),
            format!("Self {{ r#type : {into} (value . type_) }}"),
        ),
        (
            "pub enum Request { HTTP, Https }",
            "  enum request {\n    http,\n    https,\n  }\n",
            "match value { Request :: HTTP => Self :: Http , Request :: Https => Self :: Https , }"
                .to_owned(),
            format!(
                "match value {{ {bindings} :: Request :: Http => Self :: HTTP , {bindings} :: Request :: Https => Self :: Https , }}"
            ),
        ),
    ] {
        let module = expanded("example:web@1.0.0", &module(types));
        let text = resolved(&module);
        assert!(text.contains(wit_text), "{types}: {wit_text}\n{text}");
        let generated = tokens(&module);
        for expected in [
            format!(
                "impl :: core :: convert :: From < Request > for {bindings} :: Request {{ fn from (value : Request) -> Self {{ {outward} }} }}"
            ),
            format!(
                "impl :: core :: convert :: From < {bindings} :: Request > for Request {{ fn from (value : {bindings} :: Request) -> Self {{ {inward} }} }}"
            ),
            format!("fn get () -> super :: {bindings} :: Request {{ {into} (Server :: get ()) }}"),
        ] {
            assert!(
                generated.contains(&expected),
                "{types}: {expected}\n{generated}"
            );
        }
        assert!(
            !generated.contains("pub use exports"),
            "{types}: {generated}"
        );
    }
    let error = refused(
        "example:web@1.0.0",
        &module("pub struct Request { pub café: u32 }"),
    );
    assert!(
        error.contains("the field `Request::café` has no WIT name: its kebab-case form `café` holds a character other than ASCII letters, digits and `-`"),
        "{error}"
    );
    let module = expanded(
        "example:web@1.0.0",
        &module("pub struct Request { pub type_: u32 }\npub struct Kept { pub userID: u32 }"),
    );
    assert!(tokens(&module).contains("pub struct Kept { pub userID : u32 }"));
}

/// Types and functions share an interface's names in WIT, a resource's methods and static
/// functions share the resource's, and the interfaces share the package's: two items of one WIT
/// name in one scope are a compile error naming both.
#[test]
fn two_items_of_one_wit_name_in_one_scope_are_refused() {
    let module = |types: &str, functions: &str| {
        format!(
            "mod office {{
                pub mod desk {{
                    {types}
                    #[service]
                    pub struct Desk;
                    impl Desk {{ {functions} }}
                }}
            }}"
        )
    };
    for (types, functions, message) in [
        (
            "pub struct Stats { pub words: u32 }",
            "pub fn stats() -> Stats { todo!() }",
            "the type `Stats` and `Desk::stats` are both `stats` in the interface `desk`, where types and functions share one namespace; rename one of them",
        ),
        (
            "pub struct Info { pub n: u32 }\npub struct Report { pub info: Info }",
            "pub fn summary() -> Report { todo!() } pub fn info() -> u32 { 0 }",
            "the type `Info` and `Desk::info` are both `info` in the interface `desk`",
        ),
        (
            "",
            "pub fn r#move(by: u32) -> u32 { by } pub fn move_(by: u32) -> u32 { by }",
            "`Desk::r#move` and `Desk::move_` are both `move` in the interface `desk`",
        ),
        (
            "#[wit_resource]\npub struct Pen;\nimpl Pen { pub fn ink_level(&self) -> u32 { 0 } }",
            "pub fn pen() -> u32 { 0 }",
            "the resource `Pen` and `Desk::pen` are both `pen` in the interface `desk`",
        ),
        (
            "#[wit_resource]\npub struct Pen;\nimpl Pen { pub fn ink_level(&self) -> u32 { 0 } pub fn inkLevel() -> u32 { 0 } }",
            "pub fn take() -> Pen { Pen }",
            "`Pen::ink_level` and `Pen::inkLevel` are both `ink-level` in the resource `pen`, where its methods and static functions share one namespace",
        ),
        (
            "",
            "pub fn add(by_count: u32, byCount: u32) -> u32 { 0 }",
            "the parameter `by_count` and the parameter `byCount` are both `by-count` in the parameters of `Desk::add`",
        ),
        (
            "",
            "pub fn café() -> u32 { 0 }",
            "`Desk::café` has no WIT name: its kebab-case form `café` holds a character other than ASCII letters, digits and `-`",
        ),
    ] {
        let error = refused("example:office@1.0.0", &module(types, functions));
        assert!(error.contains(message), "{types} {functions}: {error}");
    }
    let error = refused(
        "example:office@1.0.0",
        "mod office {
            pub mod upper {
                #[service]
                pub struct DESK;
                impl DESK { pub fn count() -> u32 { 0 } }
            }
            pub mod desk {
                #[service]
                pub struct Desk;
                impl Desk { pub fn total() -> u32 { 0 } }
            }
        }",
    );
    assert!(
        error.contains(
            "`DESK` and `Desk` are both the interface `desk` in the WIT; rename one of them"
        ),
        "{error}"
    );
}

/// An implemented interface or a consumed hook whose WIT names are Rust keywords is bridged as the
/// bindings name them, `move_`, `type_`, `return_`, and calls the author's functions by their own
/// names, matched by WIT name.
#[test]
fn a_consumed_name_that_is_a_rust_keyword_is_bridged_as_the_bindings_name_it() {
    let dir = consumed(
        "keywords",
        "package example:ledger@1.0.0;
        interface book {
          resource cursor {
            constructor(%type: u32);
            %match: func(%in: u32) -> bool;
            %static: static func(%as: u32) -> cursor;
          }
          %move: func(%type: u32) -> u32;
          get-entry: func() -> u32;
        }
        interface guard {
          record admission { value: s32 }
          %return: func(%in: admission) -> admission;
        }",
    );
    let module = orb_with(
        options("example:keeper@1.0.0", Some(&dir)),
        "mod keeper {
            pub mod keeper {
                #[service(\"example:ledger/book@1.0.0\")]
                pub struct Keeper;
                impl Keeper {
                    pub fn r#move(r#type: u32) -> u32 { r#type }
                    pub fn getEntry() -> u32 { 0 }
                }
                #[wit_resource]
                pub struct Cursor { at: u32 }
                impl Cursor {
                    #[constructor]
                    pub fn new(r#type: u32) -> Self { Cursor { at: r#type } }
                    pub fn r#match(&self, r#in: u32) -> bool { self.at == r#in }
                    pub fn static_(r#as: u32) -> Cursor { Cursor { at: r#as } }
                }
            }
            #[hook(\"example:ledger/guard@1.0.0\", priority = 1)]
            pub fn admit(input: guard::Admission) -> guard::Admission { input }
        }",
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let generated = tokens(&module);
    for expected in [
        "fn move_ (type_ : u32) -> u32 { Keeper :: r#move (type_) }",
        "fn get_entry () -> u32 { Keeper :: getEntry () }",
        "fn new (type_ : u32) -> Self { Cursor :: new (type_) }",
        "fn match_ (& self , in_ : u32) -> bool { Cursor :: r#match (self , in_) }",
        "fn static_ (as_ : u32) -> super :: exports :: example :: ledger :: book :: Cursor { super :: exports :: example :: ledger :: book :: Cursor :: new (Cursor :: static_ (as_)) }",
        "fn return_ (input : guard :: Admission) -> guard :: Admission { admit (input) }",
    ] {
        assert!(generated.contains(expected), "{expected}\n{generated}");
    }
    let declared = orb_with(
        options("example:gate@1.0.0", Some(&dir)),
        "mod gate {
            #[hook(\"example:ledger/guard@1.0.0\", composition = waterfall)]
            pub struct Guard;
            pub mod admissions {
                use super::{Guard, guard};
                #[service]
                pub struct Admissions;
                impl Admissions { pub async fn admit(value: i32) -> i32 { Guard::run(guard::Admission { value }).await.value } }
            }
        }",
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let generated = tokens(&declared);
    for expected in [
        "fn return_ (_input : exports :: example :: ledger :: guard :: Admission)",
        "__tembra_declared :: example :: ledger :: guard :: return_ (input)",
    ] {
        assert!(generated.contains(expected), "{expected}\n{generated}");
    }
    let error = refused_with(
        options("example:keeper@1.0.0", Some(&dir)),
        "mod keeper {
            pub mod keeper {
                #[service(\"example:ledger/book@1.0.0\")]
                pub struct Keeper;
                impl Keeper {
                    pub fn r#move(r#type: u32) -> u32 { r#type }
                    pub fn move_(r#type: u32) -> u32 { r#type }
                    pub fn get_entry() -> u32 { 0 }
                }
                #[wit_resource]
                pub struct Cursor;
            }
        }",
    );
    assert!(
        error.contains("`r#move` and `move_` both implement the WIT function `move`"),
        "{error}"
    );
}

/// The derived WIT, checked to resolve as a package.
fn resolved(module: &ItemMod) -> String {
    let text = wit(module);
    resolved_with(wit_parser::Resolve::default(), &text);
    text
}

/// Check that `text`, a derived WIT, resolves after the packages `resolve` holds, as the bindings
/// read it.
pub(crate) fn resolved_with(mut resolve: wit_parser::Resolve, text: &str) {
    if text.contains(tembra_contracts::guest::CONTEXT)
        && !text.contains("package tembra:guest@1.0.0 {")
        && !resolve
            .packages
            .iter()
            .any(|(_, package)| package.name.to_string() == "tembra:guest@1.0.0")
    {
        resolve
            .push_str("guest.wit", tembra_contracts::guest::SOURCE)
            .unwrap();
    }
    resolve
        .push_str("orb.wit", text)
        .unwrap_or_else(|error| panic!("{error:#}\n{text}"));
}

/// An interface `use`s what the constructors, methods and static functions of its own resources
/// name, as it does for its own functions: a module record, a type a derived hook defines. Another
/// service's resource they cannot name, which the runtime would refuse.
#[test]
fn an_interface_uses_what_its_resources_mention() {
    let record = resolved(&expanded(
        "example:wa@1.0.0",
        "mod wa {
            pub struct Info { pub n: u32 }
            pub mod main {
                #[service]
                pub struct Main;
                impl Main { pub fn ping() -> u32 { 1 } }
            }
            pub mod sessions {
                use super::Info;
                #[wit_resource]
                pub struct Session;
                impl Session { pub fn info(&self) -> Info { Info { n: 1 } } }
                #[service]
                pub struct Sessions;
                impl Sessions { pub fn open() -> Session { Session } }
            }
        }",
    ));
    assert!(
        record.contains("resource session {\n    info: func() -> info;\n  }"),
        "{record}"
    );
    let hook = resolved(&expanded(
        "example:wahook@1.0.0",
        "mod wahook {
            #[hook(composition = waterfall, input = Admission)]
            pub struct Guard;
            pub struct Admission { pub value: i32, pub blocked: bool }
            pub mod admissions {
                use super::Admission;
                #[wit_resource]
                pub struct Ticket;
                impl Ticket {
                    #[constructor]
                    pub fn new(admission: Admission) -> Self { Ticket }
                    pub fn admission(&self) -> Admission { todo!() }
                }
                #[service]
                pub struct Admissions;
                impl Admissions { pub fn issue() -> Ticket { Ticket } }
            }
        }",
    ));
    assert!(
        hook.contains("interface admissions {\n  use guard.{admission};\n"),
        "{hook}"
    );
}

const FRONT: &str = "mod wb {
    /// Counts over the texts.
    pub struct Stats { pub words: u32 }
    pub mod front {
        use super::Stats;
        use super::texts::Builder;
        #[service]
        pub struct Front;
        impl Front { pub fn start() -> Builder { Builder } }
    }
    pub mod texts {
        use super::Stats;
        #[wit_resource]
        pub struct Builder;
        impl Builder { pub fn text(&self) -> u32 { 0 } }
        #[service]
        pub struct Texts;
        impl Texts { pub fn counts() -> Stats { Stats { words: 0 } } }
    }
}";

/// A type is defined in the interface of the earliest service that mentions it, through its
/// functions, its resources' functions or other types, and converted to and from the bindings'
/// type there; a later service mentioning it `use`s it. A resource stays with its own service: another one handing it out is
/// refused, as `a_resource_is_returned_only_from_its_own_interface` shows.
#[test]
fn a_type_is_defined_by_the_earliest_service_that_mentions_it() {
    let module = expanded(
        "example:wb@1.0.0",
        &FRONT.replace(
            "impl Front { pub fn start() -> Builder { Builder } }",
            "impl Front { pub fn summary() -> Stats { Stats { words: 0 } } }",
        ),
    );
    assert_eq!(
        resolved(&module),
        "package example:wb@1.0.0;\n\ninterface front {\n  /// Counts over the texts.\n  record stats {\n    words: u32,\n  }\n  summary: func() -> stats;\n}\n\ninterface texts {\n  use front.{stats};\n  resource builder {\n    text: func() -> u32;\n  }\n  counts: func() -> stats;\n}\n\nworld wb {\n  export front;\n  export texts;\n}\n"
    );
    assert!(
        tokens(&module)
            .contains("impl :: core :: convert :: From < Stats > for exports :: example :: wb :: front :: Stats"),
        "{}",
        tokens(&module)
    );
    // A type only a later service's resource mentions is that service's.
    let record = resolved(&expanded(
        "example:wa@1.0.0",
        "mod wa {
            pub struct Info { pub n: u32, pub detail: Detail }
            pub struct Detail { pub text: String }
            pub mod main {
                #[service]
                pub struct Main;
                impl Main { pub fn ping() -> u32 { 1 } }
            }
            pub mod sessions {
                use super::Info;
                #[wit_resource]
                pub struct Session;
                impl Session { pub fn info(&self) -> Info { todo!() } }
                #[service]
                pub struct Sessions;
                impl Sessions { pub fn open() -> Session { Session } }
            }
        }",
    ));
    assert!(
        record.contains("interface main {\n  ping: func() -> u32;\n}"),
        "{record}"
    );
    assert!(
        record.contains("interface sessions {\n  record info {\n    n: u32,\n    detail: detail,\n  }\n  record detail {\n"),
        "{record}"
    );
}

/// The runtime returns a resource only from the interface that defines it, and moves one only into
/// it: a derived function, a resource's method or a static function returning another interface's
/// resource, alone, nested or in a record of the module, is refused on its result type, and so is
/// a parameter whose record holds one, or a hook's input whose record holds a resource. The
/// interface that defines the resource returns it, in a record too.
#[test]
fn a_resource_is_returned_only_from_its_own_interface() {
    for (front, message) in [
        (
            "impl Front { pub fn start() -> Builder { Builder } }",
            "`Front::start` returns `Builder`, a resource of the interface `texts`: the runtime returns a resource only from the interface that defines it, so return it from a function of `Texts` or of one of its resources",
        ),
        (
            "impl Front { pub fn find() -> Result<Option<Builder>, String> { Ok(None) } }",
            "`Front::find` returns `Builder`, a resource of the interface `texts`",
        ),
        (
            "pub struct Lease { pub builder: Builder }
            impl Front { pub fn lend() -> Vec<Lease> { Vec::new() } }",
            "`Front::lend` returns `Lease`, which holds `Builder`, a resource of the interface `texts`",
        ),
        (
            "pub struct Lease { pub builder: Builder }
            impl Front { pub fn keep(lease: Lease) {} }",
            "`Front::keep` takes `Lease`, which holds `Builder`, a resource of the interface `texts`: the runtime moves an owned resource only into the interface that defines it, so take it in a function of `Texts` or of one of its resources",
        ),
        (
            "impl Front { pub fn ping() -> u32 { 0 } }
            #[wit_resource]
            pub struct Draft;
            impl Draft {
                pub fn text(&self) -> u32 { 0 }
                pub fn fork() -> (u32, Builder) { (0, Builder) }
            }",
            "`Draft::fork` returns `Builder`, a resource of the interface `texts`",
        ),
    ] {
        let error = refused(
            "example:wb@1.0.0",
            &FRONT.replace(
                "impl Front { pub fn start() -> Builder { Builder } }",
                front,
            ),
        );
        assert!(error.contains(message), "{front}: {error}");
    }
    let error = refused(
        "example:wa@1.0.0",
        "mod wa {
            pub mod main {
                #[wit_resource]
                pub struct Token;
                impl Token { pub fn id(&self) -> u32 { 7 } }
                #[service]
                pub struct Main;
                impl Main { pub fn issue() -> Token { Token } }
            }
            pub mod sessions {
                use super::main::Token;
                #[wit_resource]
                pub struct Session;
                impl Session { pub fn grant(&self) -> Token { Token } }
                #[service]
                pub struct Sessions;
                impl Sessions { pub fn open() -> Session { Session } }
            }
        }",
    );
    assert!(
        error.contains("`Session::grant` returns `Token`, a resource of the interface `main`"),
        "{error}"
    );
    let dir = consumed("returned-cursor", CURSOR_WIT);
    let error = refused_with(
        options("example:keeper@1.0.0", Some(&dir)),
        "mod keeper {
            pub mod keeper {
                use super::book;
                #[service(\"example:ledger/book@1.0.0\")]
                pub struct Keeper;
                impl Keeper { pub fn open() -> Cursor { Cursor::start() } }
                #[wit_resource]
                pub struct Cursor { at: u32 }
                impl Cursor {
                    #[constructor]
                    pub fn start() -> Self { Cursor { at: 0 } }
                    pub fn current(&self) -> book::Entry { todo!() }
                    pub fn all(&self) -> Vec<book::Entry> { todo!() }
                    pub fn merge(&self, other: book::Cursor) -> u32 { self.at }
                }
            }
            pub mod tools {
                use super::keeper::Cursor;
                #[service]
                pub struct Tools;
                impl Tools { pub fn fresh() -> Option<Cursor> { None } }
            }
        }",
    );
    assert!(
        error.contains("`Tools::fresh` returns `Cursor`, a resource of the implemented interface example:ledger/book@1.0.0: the runtime returns a resource only from the interface that defines it"),
        "{error}"
    );
    let error = refused(
        "example:wahook@1.0.0",
        "mod wahook {
            #[hook(composition = series, input = Admission)]
            pub struct Guard;
            pub struct Admission { pub ticket: Ticket }
            use self::admissions::Ticket;
            pub mod admissions {
                #[wit_resource]
                pub struct Ticket;
                impl Ticket { pub fn id(&self) -> u32 { 0 } }
                #[service]
                pub struct Admissions;
                impl Admissions { pub fn issue() -> Ticket { Ticket } }
            }
        }",
    );
    assert!(
        error.contains("the input of the hook `Guard` holds `Admission`, which holds the resource `Ticket`: a hook's input holds no resource"),
        "{error}"
    );
    let own = resolved(&expanded(
        "example:wb@1.0.0",
        &FRONT
            .replace(
                "impl Texts { pub fn counts() -> Stats { Stats { words: 0 } } }",
                "pub struct Lease { pub builder: Builder }
            impl Texts {
                pub fn counts() -> Stats { Stats { words: 0 } }
                pub fn lend() -> Option<Lease> { None }
            }",
            )
            .replace(
                "impl Front { pub fn start() -> Builder { Builder } }",
                "impl Front { pub fn ping() -> u32 { 0 } }",
            ),
    ));
    assert!(own.contains("  lend: func() -> option<lease>;\n"), "{own}");
}

const DESK: &str = "mod desk {
    pub mod sessions {
        /// One session.
        #[wit_resource]
        pub struct Session { n: u32 }
        impl Session {
            #[constructor]
            pub fn new(n: u32) -> Session { Session { n } }
            /// The number.
            pub fn get(&self) -> u32 { self.n }
            pub fn twin(&self) -> Session { Session { n: self.n } }
            pub fn make() -> Session { Session { n: 0 } }
        }
        #[service]
        pub struct Sessions;
        impl Sessions {
            pub fn open(n: u32) -> Session { Session::new(n) }
        }
    }
}";

/// A `#[wit_resource]` struct is a `resource` of its service's interface, with its constructor,
/// methods and static functions; the bridges wrap the author's values into handles.
#[test]
fn a_wit_resource_is_derived_from_the_struct_and_its_methods() {
    let module = expanded("example:desk@1.0.0", DESK);
    assert_eq!(
        wit(&module),
        "package example:desk@1.0.0;\n\ninterface sessions {\n  /// One session.\n  resource session {\n    constructor(n: u32);\n    /// The number.\n    get: func() -> u32;\n    twin: func() -> session;\n    make: static func() -> session;\n  }\n  open: func(n: u32) -> session;\n}\n\nworld desk {\n  export sessions;\n}\n"
    );
    let generated = tokens(&module);
    assert!(
        generated.contains("type Session = super :: sessions :: Session ;"),
        "{generated}"
    );
    assert!(
        generated.contains(
            "impl super :: exports :: example :: desk :: sessions :: GuestSession for Session"
        ),
        "{generated}"
    );
    assert!(
        generated.contains("fn open (n : u32) -> super :: exports :: example :: desk :: sessions :: Session { super :: exports :: example :: desk :: sessions :: Session :: new (Sessions :: open (n)) }"),
        "{generated}"
    );
    assert!(
        generated.contains("fn get (& self ,) -> u32 { Session :: get (self ,) }"),
        "{generated}"
    );
    assert!(
        generated.contains("fn new (n : u32) -> Self { Session :: new (n) }"),
        "{generated}"
    );
    let error = refused(
        "example:desk@1.0.0",
        &DESK.replace("pub fn get(&self) -> u32", "pub fn get(&mut self) -> u32"),
    );
    assert!(error.contains("borrows `&self`"), "{error}");
}

/// A resource inside an option, a result, a list or a tuple is wrapped where it is: the bridge
/// spells the bindings' type with the handle in the resource's place and rebuilds the containers
/// around it; a value holding no resource crosses as it is.
#[test]
fn a_nested_resource_is_wrapped_where_it_is() {
    let module = expanded(
        "example:desk@1.0.0",
        &DESK.replace(
            "pub fn open(n: u32) -> Session { Session::new(n) }",
            "pub fn open(n: u32) -> Session { Session::new(n) }
            pub fn find(n: u32) -> Option<Session> { None }
            pub fn checked(n: u32) -> Result<Session, String> { todo!() }
            pub fn refused(n: u32) -> Result<u32, Session> { todo!() }
            pub fn many(n: u32) -> Vec<Session> { todo!() }
            pub fn counted(n: u32) -> (Session, u32) { todo!() }
            pub fn plain(n: u32) -> Option<u32> { None }",
        ),
    );
    let module_path = "super :: exports :: example :: desk :: sessions";
    let generated = tokens(&module);
    for expected in [
        format!(
            "fn find (n : u32) -> Option < {module_path} :: Session > {{ Sessions :: find (n) . map (| item | {module_path} :: Session :: new (item)) }}"
        ),
        format!(
            "fn checked (n : u32) -> Result < {module_path} :: Session , String > {{ match Sessions :: checked (n) {{ :: core :: result :: Result :: Ok (item) => :: core :: result :: Result :: Ok ({module_path} :: Session :: new (item)) , :: core :: result :: Result :: Err (item) => :: core :: result :: Result :: Err (item) , }} }}"
        ),
        format!(
            "fn refused (n : u32) -> Result < u32 , {module_path} :: Session > {{ match Sessions :: refused (n) {{ :: core :: result :: Result :: Ok (item) => :: core :: result :: Result :: Ok (item) , :: core :: result :: Result :: Err (item) => :: core :: result :: Result :: Err ({module_path} :: Session :: new (item)) , }} }}"
        ),
        format!(
            "fn many (n : u32) -> Vec < {module_path} :: Session > {{ Sessions :: many (n) . into_iter () . map (| item | {module_path} :: Session :: new (item)) . collect () }}"
        ),
        format!(
            "fn counted (n : u32) -> ({module_path} :: Session , u32 ,) {{ {{ let (item0 , item1 ,) = Sessions :: counted (n) ; ({module_path} :: Session :: new (item0) , item1 ,) }} }}"
        ),
        "fn plain (n : u32) -> Option < u32 > { Sessions :: plain (n) }".into(),
    ] {
        assert!(generated.contains(&expected), "{expected}\n{generated}");
    }
    // A resource's own method wraps the same way.
    let twin = expanded(
        "example:desk@1.0.0",
        &DESK.replace(
            "pub fn twin(&self) -> Session { Session { n: self.n } }",
            "pub fn twin(&self) -> Option<Session> { None }",
        ),
    );
    assert!(
        tokens(&twin).contains(&format!(
            "fn twin (& self ,) -> Option < {module_path} :: Session > {{ Session :: twin (self ,) . map (| item | {module_path} :: Session :: new (item)) }}"
        )),
        "{}",
        tokens(&twin)
    );
}

/// A derived function takes a resource of its own interface, owned, alone or inside an option, a
/// result, a list or a tuple, and so do the resource's constructor, methods and static functions:
/// the WIT names the resource where the author's type does, and the bridge takes each handle back
/// into the author's value, which consumes it.
#[test]
fn a_derived_function_takes_a_resource_of_its_interface() {
    let module = expanded(
        "example:desk@1.0.0",
        &DESK
            .replace(
                "pub fn open(n: u32) -> Session { Session::new(n) }",
                "pub fn open(n: u32) -> Session { Session::new(n) }
                pub fn close(session: Session) -> u32 { session.n }
                pub fn close_all(sessions: Vec<Session>, last: Option<Session>) -> u32 { 0 }
                pub fn settle(outcome: Result<Session, String>, pair: (Session, u32)) {}
                pub async fn later(session: Session) -> u32 { session.n }",
            )
            .replace(
                "pub fn new(n: u32) -> Session { Session { n } }",
                "pub fn new(n: u32, from: Option<Session>) -> Session { Session { n } }
                pub fn merge(&self, other: Session) -> u32 { self.n + other.n }
                pub fn adopt(other: Session) -> Session { other }",
            ),
    );
    let text = resolved(&module);
    for expected in [
        "    constructor(n: u32, %from: option<session>);\n",
        "    merge: func(other: session) -> u32;\n",
        "    adopt: static func(other: session) -> session;\n",
        "  close: func(session: session) -> u32;\n",
        "  close-all: func(sessions: list<session>, last: option<session>) -> u32;\n",
        "  settle: func(outcome: result<session, string>, pair: tuple<session, u32>);\n",
        "  later: async func(session: session) -> u32;\n",
    ] {
        assert!(text.contains(expected), "{expected}\n{text}");
    }
    let handle = "super :: exports :: example :: desk :: sessions :: Session";
    let generated = tokens(&module);
    for expected in [
        format!(
            "fn close (session : {handle}) -> u32 {{ Sessions :: close (session . into_inner ()) }}"
        ),
        format!(
            "fn close_all (sessions : Vec < {handle} > , last : Option < {handle} >) -> u32 {{ Sessions :: close_all (sessions . into_iter () . map (| item | item . into_inner ()) . collect () , last . map (| item | item . into_inner ())) }}"
        ),
        format!(
            "fn settle (outcome : Result < {handle} , String > , pair : ({handle} , u32 ,)) {{ Sessions :: settle (match outcome {{ :: core :: result :: Result :: Ok (item) => :: core :: result :: Result :: Ok (item . into_inner ()) , :: core :: result :: Result :: Err (item) => :: core :: result :: Result :: Err (item) , }} , {{ let (item0 , item1 ,) = pair ; (item0 . into_inner () , item1 ,) }}) }}"
        ),
        format!(
            "async fn later (session : {handle}) -> u32 {{ Sessions :: later (session . into_inner ()) . await }}"
        ),
        format!(
            "fn new (n : u32 , from : Option < {handle} >) -> Self {{ Session :: new (n , from . map (| item | item . into_inner ())) }}"
        ),
        format!(
            "fn merge (& self , other : {handle}) -> u32 {{ Session :: merge (self , other . into_inner ()) }}"
        ),
        format!(
            "fn adopt (other : {handle}) -> {handle} {{ {handle} :: new (Session :: adopt (other . into_inner ())) }}"
        ),
    ] {
        assert!(generated.contains(&expected), "{expected}\n{generated}");
    }
}

/// A resource named through a `use` that renames it, or through an alias, is the resource it
/// names: a function taking it in a tuple takes it back from its handle, and one returning it
/// wraps it into its handle, as with the struct's own name.
#[test]
fn a_resource_named_through_a_use_or_an_alias_crosses_as_its_handle() {
    let module = expanded(
        "example:desk@1.0.0",
        &DESK.replace(
            "pub fn open(n: u32) -> Session { Session::new(n) }",
            "pub fn open(n: u32) -> Session { Session::new(n) }
                pub fn seated(pair: (Seat, u32)) -> u32 { pair.1 }
                pub fn seat(n: u32) -> Seat { Session::new(n) }
                pub fn chaired(chair: Option<Chair>) -> Chair { todo!() }
            }
            use self::Session as Seat;
            pub type Chair = Session;
            impl Sessions {",
        ),
    );
    let text = resolved(&module);
    for expected in [
        "  seated: func(pair: tuple<session, u32>) -> u32;\n",
        "  seat: func(n: u32) -> session;\n",
        "  chaired: func(chair: option<session>) -> session;\n",
    ] {
        assert!(text.contains(expected), "{expected}\n{text}");
    }
    let handle = "super :: exports :: example :: desk :: sessions :: Session";
    let generated = tokens(&module);
    for expected in [
        format!(
            "fn seated (pair : ({handle} , u32 ,)) -> u32 {{ Sessions :: seated ({{ let (item0 , item1 ,) = pair ; (item0 . into_inner () , item1 ,) }}) }}"
        ),
        format!("fn seat (n : u32) -> {handle} {{ {handle} :: new (Sessions :: seat (n)) }}"),
        format!(
            "fn chaired (chair : Option < {handle} >) -> {handle} {{ {handle} :: new (Sessions :: chaired (chair . map (| item | item . into_inner ()))) }}"
        ),
    ] {
        assert!(generated.contains(&expected), "{expected}\n{generated}");
    }
}

/// The runtime moves an owned resource only into the interface that defines it, and carries no
/// borrowed argument between Orbs: a derived function taking a resource of another service's
/// interface, a resource of an implemented interface or a borrowed resource is refused, and so is
/// a derived hook whose input holds a resource.
#[test]
fn a_resource_the_runtime_cannot_carry_into_a_function_is_refused() {
    let error = refused(
        "example:wb@1.0.0",
        &FRONT.replace(
            "impl Front { pub fn start() -> Builder { Builder } }",
            "impl Front { pub fn start() -> Builder { Builder } pub fn take(builder: Option<Builder>) {} }",
        ),
    );
    assert!(
        error.contains("`Front::take` takes `Builder`, a resource of the interface `texts`: the runtime moves an owned resource only into the interface that defines it, so take it in a function of `Texts` or of one of its resources"),
        "{error}"
    );
    let error = refused(
        "example:wb@1.0.0",
        &FRONT.replace(
            "impl Front { pub fn start() -> Builder { Builder } }",
            "impl Front { pub fn start() -> Builder { Builder } }
            #[wit_resource]
            pub struct Draft;
            impl Draft { pub fn keep(&self, builder: Builder) {} }",
        ),
    );
    assert!(
        error.contains("`Draft::keep` takes `Builder`, a resource of the interface `texts`"),
        "{error}"
    );
    let error = refused(
        "example:desk@1.0.0",
        &DESK.replace(
            "pub fn open(n: u32) -> Session { Session::new(n) }",
            "pub fn open(n: u32) -> Session { Session::new(n) } pub fn peek(session: &Session) -> u32 { 0 }",
        ),
    );
    assert!(
        error.contains("WIT boundaries pass owned values"),
        "{error}"
    );
    let dir = consumed("taken-cursor", CURSOR_WIT);
    let error = refused_with(
        options("example:keeper@1.0.0", Some(&dir)),
        "mod keeper {
            pub mod keeper {
                use super::book;
                #[service(\"example:ledger/book@1.0.0\")]
                pub struct Keeper;
                impl Keeper { pub fn open() -> Cursor { Cursor::start() } }
                #[wit_resource]
                pub struct Cursor { at: u32 }
                impl Cursor {
                    #[constructor]
                    pub fn start() -> Self { Cursor { at: 0 } }
                    pub fn current(&self) -> book::Entry { todo!() }
                    pub fn all(&self) -> Vec<book::Entry> { todo!() }
                    pub fn merge(&self, other: book::Cursor) -> u32 { self.at }
                }
            }
            pub mod tools {
                use super::keeper::Cursor;
                #[service]
                pub struct Tools;
                impl Tools { pub fn measure(cursor: Cursor) -> u32 { 0 } }
            }
        }",
    );
    assert!(
        error.contains("`Tools::measure` takes `Cursor`, a resource of the implemented interface example:ledger/book@1.0.0"),
        "{error}"
    );
    let error = refused(
        "example:wahook@1.0.0",
        "mod wahook {
            #[hook(composition = series, input = Ticket)]
            pub struct Guard;
            use self::admissions::Ticket;
            pub mod admissions {
                #[wit_resource]
                pub struct Ticket;
                impl Ticket { pub fn id(&self) -> u32 { 0 } }
                #[service]
                pub struct Admissions;
                impl Admissions { pub fn issue() -> Ticket { Ticket } }
            }
        }",
    );
    assert!(
        error.contains("the input of the hook `Guard` holds the resource `Ticket`: a hook's input holds no resource"),
        "{error}"
    );
    let error = refused_with(
        Options {
            imports: vec![literal("wasi:filesystem/types@0.3.0")],
            ..options("example:files@1.0.0", None)
        },
        "mod storage {
            pub mod files {
                use super::types;
                #[service]
                pub struct Files;
                impl Files { pub fn size(file: types::Descriptor) -> u64 { 0 } }
            }
        }",
    );
    assert!(
        error.contains("`Files::size` takes `Descriptor`, a resource of the WASI interface wasi:filesystem/types@0.3.0: the runtime moves no WASI handle between Orbs"),
        "{error}"
    );
}

const TEXT_WIT: &str = "package example:text@1.0.0;
interface texts {
  resource builder {
    constructor();
    text: func() -> string;
  }
  resource a-b;
  start: func() -> builder;
}
";

/// An imported interface's handle, named through the interface's module, is a parameter of a
/// derived function, alone or in a container: the derived interface `use`s the resource from the
/// imported one, under the kebab-case name of its handle, and the bridge passes the handle on as
/// it is, the bindings' own type.
#[test]
fn a_derived_function_takes_an_imported_handle() {
    let dir = consumed("speller", TEXT_WIT);
    let importing = || Options {
        imports: vec![literal("example:text/texts@1.0.0")],
        ..options("example:speller@1.0.0", Some(&dir))
    };
    let module = orb_with(
        importing(),
        "mod speller {
            pub mod spelling {
                use super::texts;
                #[wit_resource]
                pub struct Note { text: String }
                impl Note {
                    #[constructor]
                    pub fn new(builder: texts::Builder) -> Self { Note { text: builder.text() } }
                    pub fn append(&self, more: Option<texts::Builder>) -> u32 { 0 }
                }
                #[service]
                pub struct Spelling;
                impl Spelling {
                    pub fn finish(builder: texts::Builder) -> String { builder.text() }
                    pub fn count(builders: Vec<texts::Builder>, odd: texts::AB) -> u32 { 0 }
                    pub fn jot(builder: texts::Builder) -> Note { Note::new(builder) }
                }
            }
        }",
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let text = wit(&module);
    for expected in [
        "interface spelling {\n  use example:text/texts@1.0.0.{builder, a-b as ab};\n",
        "    constructor(builder: builder);\n",
        "    append: func(more: option<builder>) -> u32;\n",
        "  finish: func(builder: builder) -> string;\n",
        "  count: func(builders: list<builder>, odd: ab) -> u32;\n",
        "world speller {\n  import tembra:guest/context@1.0.0;\n  import example:text/texts@1.0.0;\n  export spelling;\n}\n",
    ] {
        assert!(text.contains(expected), "{expected}\n{text}");
    }
    let mut resolve = wit_parser::Resolve::default();
    resolve.push_dir(&dir).unwrap();
    resolved_with(resolve, &text);
    let generated = tokens(&module);
    for expected in [
        "fn finish (builder : super :: example :: text :: texts :: Builder) -> String { Spelling :: finish (:: core :: convert :: Into :: into (builder)) }",
        "fn count (builders : Vec < super :: example :: text :: texts :: Builder > , odd : super :: example :: text :: texts :: AB) -> u32 { Spelling :: count (builders . into_iter () . map (| item | :: core :: convert :: Into :: into (item)) . collect () , :: core :: convert :: Into :: into (odd)) }",
        "fn new (builder : super :: example :: text :: texts :: Builder) -> Self { Note :: new (:: core :: convert :: Into :: into (builder)) }",
        "fn append (& self , more : Option < super :: example :: text :: texts :: Builder >) -> u32 { Note :: append (self , more . map (| item | :: core :: convert :: Into :: into (item))) }",
    ] {
        assert!(generated.contains(expected), "{expected}\n{generated}");
    }
    let refused = |module: &str| refused_with(importing(), module);
    let error = refused(
        "mod speller {
            pub mod spelling {
                use super::texts;
                #[service]
                pub struct Spelling;
                impl Spelling { pub fn begin() -> Option<texts::Builder> { None } }
            }
        }",
    );
    assert!(
        error.contains("`Spelling::begin` returns `Option<texts::Builder>`, which the runtime refuses in a signature: resource functions require their defining interface; the runtime returns a resource only from the interface that defines it, so a derived function takes such a handle, alone or in a record or a variant of the module, but returns none"),
        "{error}"
    );
    let error = refused(
        "mod speller {
            pub mod spelling {
                use super::texts;
                #[service]
                pub struct Spelling;
                impl Spelling { pub fn finish(builder: texts::Bulder) -> u32 { 0 } }
            }
        }",
    );
    assert!(
        error.contains("`Spelling::finish` takes `Bulder`, which names no type or resource of the imported interface example:text/texts@1.0.0: its resources are `Builder`, `AB`"),
        "{error}"
    );
    // A type of the module named like the handle clashes in an interface that knows both, and
    // nowhere else: the bridges name the handle by its path.
    let named_like = |draft: &str| {
        format!(
            "mod speller {{
                pub mod spelling {{
                    use super::texts;
                    #[service]
                    pub struct Spelling;
                    impl Spelling {{
                        pub fn finish(builder: texts::Builder) -> u32 {{ 0 }}
                    }}
                }}
                pub mod drafts {{
                    use super::texts;
                    #[wit_resource]
                    pub struct Builder {{ pub text: String }}
                    #[service]
                    pub struct Drafts;
                    impl Drafts {{ {draft} }}
                }}
            }}"
        )
    };
    let error = refused(&named_like(
        "pub fn draft() -> Builder { todo!() } pub fn finish(builder: texts::Builder) -> u32 { 0 }",
    ));
    assert!(
        error.contains("`Builder`, used from example:text/texts@1.0.0, and the resource `Builder` are both `builder` in the interface `drafts`"),
        "{error}"
    );
    let module = orb_with(
        importing(),
        &named_like("pub fn draft() -> Builder { todo!() }"),
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let generated = tokens(&module);
    for expected in [
        "fn finish (builder : super :: example :: text :: texts :: Builder) -> u32 { Spelling :: finish (:: core :: convert :: Into :: into (builder)) }",
        "fn draft () -> super :: exports :: example :: speller :: drafts :: Builder { super :: exports :: example :: speller :: drafts :: Builder :: new (Drafts :: draft ()) }",
    ] {
        assert!(generated.contains(expected), "{expected}\n{generated}");
    }
}

const PERMITS: &str = "mod office {
    /// What a holder may do.
    #[derive(Default, PartialEq)]
    pub struct Access { pub read: bool, pub write: bool, pub share: bool }
    pub struct Grant { pub who: String, pub access: Access }
    pub mod permits {
        use super::{Access, Grant};
        #[service]
        pub struct Permits;
        impl Permits {
            pub fn invert(access: Access) -> Access { todo!() }
            pub fn merged(grants: Vec<Grant>, extra: Option<Access>) -> Grant { todo!() }
        }
    }
}";

/// A struct of `bool` fields is a record like any struct with named fields: the macro has no WIT
/// `flags` of its own, so the bindings take no type through `with` and the author's struct gets no
/// bit functions.
#[test]
fn a_struct_of_bool_fields_is_a_record() {
    let module = expanded("example:office@1.0.0", PERMITS);
    let text = resolved(&module);
    for expected in [
        "  /// What a holder may do.\n  record access {\n    read: bool,\n    write: bool,\n    share: bool,\n  }\n",
        "  record grant {\n    who: string,\n    access: access,\n  }\n",
        "  invert: func(access: access) -> access;\n",
        "  merged: func(grants: list<grant>, extra: option<access>) -> grant;\n",
    ] {
        assert!(text.contains(expected), "{expected}\n{text}");
    }
    assert!(!text.contains("flags"), "{text}");
    let generated = tokens(&module);
    for unexpected in ["with :", "from_bits_retain", "BitOr"] {
        assert!(!generated.contains(unexpected), "{unexpected}\n{generated}");
    }
    for expected in [
        "impl :: core :: convert :: From < Access > for exports :: example :: office :: permits :: Access",
        "impl :: core :: convert :: From < Grant > for exports :: example :: office :: permits :: Grant { fn from (value : Grant) -> Self { Self { who : :: core :: convert :: Into :: into (value . who) , access : :: core :: convert :: Into :: into (value . access) } } }",
    ] {
        assert!(generated.contains(expected), "{expected}\n{generated}");
    }
    assert!(!generated.contains("pub use exports"), "{generated}");
}

/// What else the Orb module names in a sub-module, a state, a root resource and its marked
/// functions, and a WIT resource of a service of the Orb module, expands when it is visible to the
/// Orb module through every module between them: `pub`, `pub(crate)`, or a restricted visibility
/// that reaches the Orb module, `pub(super)` one level below it and `pub(in super::super)` two.
/// One the Orb module cannot see is left to rustc, whose error falls on the author's item (the
/// compile-fail cases).
#[test]
fn what_the_orb_module_names_is_visible_through_every_module_above_it() {
    // A state and a WIT resource sit below their service, in its module; a root resource outside
    // every service's module.
    let module = |owned: bool, inner: &str, item: &str| {
        let below = format!(
            "pub mod a {{
                {inner} mod b {{
                    {item}
                }}
            }}"
        );
        let (inside, outside) = if owned {
            (below.as_str(), "")
        } else {
            ("", below.as_str())
        };
        format!(
            "mod ledger {{
                {outside}
                pub mod passing {{
                    {inside}
                    #[service]
                    pub struct Passing;
                    impl Passing {{ pub fn add(amount: i64) -> i64 {{ amount }} }}
                }}
            }}"
        )
    };
    for (owned, item) in [
        (true, "#[state] VIS struct Balance { VIS total: i64 }"),
        (
            false,
            "#[resource] VIS struct Counts { pub seen: u32 }
            impl Counts { #[open] pub fn open() -> Self { Counts { seen: 0 } } }",
        ),
        (
            false,
            "#[resource] pub struct Counts { pub seen: u32 }
            impl Counts { #[open] VIS fn open() -> Self { Counts { seen: 0 } } }",
        ),
        (
            true,
            "#[wit_resource] VIS struct Pen { pub ink: u32 }
            impl Pen { pub fn ink(&self) -> u32 { self.ink } }",
        ),
    ] {
        let item = |vis: &str| item.replace("VIS", vis);
        expanded("example:ledger@1.0.0", &module(owned, "pub", &item("pub")));
        // `b` sits in `passing::a` when the service owns the item, in `a` otherwise: the
        // visibility that reaches the Orb module from there.
        let reaching = if owned {
            "pub(in super::super)"
        } else {
            "pub(super)"
        };
        expanded(
            "example:ledger@1.0.0",
            &module(owned, reaching, &item("pub(crate)")),
        );
    }
}

/// The bindings name a WIT resource from its service's module, so a module between the resource
/// and the Orb module may stay hidden from the Orb module when the service sits inside it; a module
/// the service's module cannot see is left to rustc, whose error falls on the module.
#[test]
fn a_wit_resource_is_named_from_its_service_module() {
    const PEN: &str = "#[wit_resource]
        pub struct Pen { pub ink: u32 }
        impl Pen { pub fn ink(&self) -> u32 { self.ink } }";
    let beside = expanded(
        "example:walk@1.0.0",
        &format!(
            "mod walk {{
                pub mod a {{
                    mod b {{
                        {PEN}
                        #[service]
                        pub struct Walker;
                        impl Walker {{ pub fn lend() -> Pen {{ todo!() }} }}
                    }}
                }}
            }}"
        ),
    );
    let generated = tokens(&beside);
    assert!(
        generated.contains("type Pen = super :: super :: a :: b :: Pen ;"),
        "{generated}"
    );
    let below = expanded(
        "example:walk@1.0.0",
        &format!(
            "mod walk {{
                pub mod a {{
                    mod b {{
                        pub mod c {{
                            {PEN}
                        }}
                        #[service]
                        pub struct Walker;
                        impl Walker {{ pub fn lend() -> c::Pen {{ todo!() }} }}
                    }}
                }}
            }}"
        ),
    );
    let generated = tokens(&below);
    assert!(
        generated.contains("type Pen = super :: super :: a :: b :: c :: Pen ;"),
        "{generated}"
    );
    let above = |c: &str| {
        format!(
            "mod walk {{
                pub mod a {{
                    pub mod b {{
                        {c} mod c {{
                            {PEN}
                        }}
                    }}
                    #[service]
                    pub struct Walker;
                    impl Walker {{ pub fn lend() -> b::c::Pen {{ todo!() }} }}
                }}
            }}"
        )
    };
    let generated = tokens(&expanded("example:walk@1.0.0", &above("pub(super)")));
    assert!(
        generated.contains("type Pen = super :: a :: b :: c :: Pen ;"),
        "{generated}"
    );
}

/// A WIT resource sits in its service's module or below it, so its module always sees the service's
/// client: natively, the constructor and the static functions go on the client from there, also
/// when the service and its module are private.
#[test]
fn a_resource_below_its_service_sees_the_client() {
    let module = |vis: &str| {
        format!(
            "mod burrow {{
                pub mod den {{
                    {vis} mod tokens {{
                        #[service]
                        {vis} struct Tokens;
                        impl Tokens {{ pub fn open(n: u32) -> tags::Token {{ tags::Token::new(n) }} }}
                        pub mod tags {{
                            #[wit_resource]
                            pub struct Token {{ pub(crate) n: u32 }}
                            impl Token {{
                                #[constructor] pub fn new(n: u32) -> Token {{ Token {{ n }} }}
                                pub fn made(n: u32) -> Token {{ Token {{ n }} }}
                                pub fn number(&self) -> u32 {{ self.n }}
                            }}
                        }}
                    }}
                }}
            }}"
        )
    };
    for vis in ["pub", ""] {
        let expanded = expanded("example:burrow@1.0.0", &module(vis));
        let tags = native(&expanded, &["den", "tokens", "tags"]);
        assert!(
            tags.contains("impl super :: super :: super :: den :: tokens :: TokensClient {"),
            "{tags}"
        );
    }
}

/// An impl names the type as a contract type's name resolves, through the glob imports from the
/// Orb's modules too: through a module a glob import brings in, `rights::Access` after
/// `use super::*;`, a glob import of the type's module, whatever namesake a third module declares,
/// or an alias of the type, `pub type Access = super::rights::Access;`. The type stays the
/// author's, so the impl is the author's own, under `#[cfg(..)]` too: the macro writes nothing
/// that needs its trait, and a derive of a type holding it that does is the compiler's to check.
/// A `crate::` path, written on the impl or reached through a `use`, is not placed in the Orb,
/// nor is a namesake outside the Orb: those impls are the compiler's as well.
#[test]
fn an_impl_names_the_type_through_a_glob_or_an_alias() {
    let office = |ops: &str, legacy: &str| {
        format!(
            "mod office {{
                pub mod rights {{
                    pub struct Access {{ pub read: bool, pub write: bool }}
                    #[derive(PartialEq)]
                    pub struct Grant {{ pub access: Access }}
                    #[service]
                    pub struct Guard;
                    impl Guard {{ pub fn check(grant: Grant) -> bool {{ grant.access.read }} }}
                }}
                pub mod ops {{
                    {ops}
                }}
                {legacy}
            }}"
        )
    };
    let equal =
        "#[cfg(test)] impl PartialEq for Access { fn eq(&self, other: &Self) -> bool { todo!() } }";
    let through = "#[cfg(test)] impl PartialEq for rights::Access { fn eq(&self, other: &Self) -> bool { todo!() } }";
    for (ops, legacy) in [
        (format!("use super::*; {through}"), ""),
        (
            format!("pub type Access = super::rights::Access; {equal}"),
            "",
        ),
        (
            format!("use super::rights::*; {equal}"),
            "pub mod legacy { pub struct Access(pub u32); }",
        ),
        (format!("use crate::office::rights::Access; {equal}"), ""),
        (format!("use crate::office::rights; {through}"), ""),
        (
            "#[cfg(test)] impl PartialEq for crate::elsewhere::Access { fn eq(&self, other: &Self) -> bool { todo!() } }".to_owned(),
            "",
        ),
    ] {
        let generated = tokens(&expanded("example:office@1.0.0", &office(&ops, legacy)));
        assert!(
            generated.contains("# [cfg (test)] impl PartialEq for"),
            "{ops}\n{generated}"
        );
    }
    // A type holding a resource handle is the author's too, with the `Clone` a type holding it
    // derives implemented by hand, through such a `use` as well.
    expanded(
        "example:walk@1.0.0",
        "mod walk {
            pub struct Lease { pub pen: Pen }
            #[derive(Clone)]
            pub struct Desk { pub lease: Lease }
            pub mod hands {
                use super::Lease;
                impl Clone for Lease { fn clone(&self) -> Self { todo!() } }
            }
            use self::walker::Pen;
            pub mod walker {
                use super::Desk;
                #[wit_resource]
                pub struct Pen { pub ink: u32 }
                impl Pen { pub fn ink(&self) -> u32 { self.ink } }
                #[service]
                pub struct Walker;
                impl Walker { pub fn lend() -> Desk { todo!() } }
            }
        }",
    );
}

/// An impl's type resolves as a contract type's name does, not by the uniqueness of its name:
/// `Token` of `a` enters the WIT, `b` declares a tuple struct `Token`, and an impl in `c` is
/// `a`'s only where its name leads there. An alias of `b`'s `Token` or a `use` through `crate::`
/// names no type of `a`, though `a`'s is the only candidate of the name, while a renaming alias
/// of `a`'s names it. Either way the impl is the author's, kept as written, under `#[cfg(..)]`
/// too: `a`'s `Token` stays the author's type, whose derive of `Grant` the compiler checks.
#[test]
fn an_impls_type_resolves_as_a_contract_types_name() {
    let desk = |c: &str| {
        format!(
            "mod desk {{
                pub mod a {{
                    pub struct Token {{ pub id: u32 }}
                    #[derive(PartialEq)]
                    pub struct Grant {{ pub token: Token }}
                    #[service]
                    pub struct Tickets;
                    impl Tickets {{ pub fn issue() -> Grant {{ todo!() }} }}
                }}
                pub mod b {{
                    pub struct Token(pub u32);
                }}
                pub mod c {{
                    {c}
                }}
            }}"
        )
    };
    let equal = |ty: &str| {
        format!(
            "#[cfg(test)] impl PartialEq for {ty} {{ fn eq(&self, other: &Self) -> bool {{ todo!() }} }}"
        )
    };
    for (c, written) in [
        (
            format!("pub type Token = super::b::Token; {}", equal("Token")),
            "# [cfg (test)] impl PartialEq for Token",
        ),
        (
            format!("use crate::desk::b::Token; {}", equal("Token")),
            "# [cfg (test)] impl PartialEq for Token",
        ),
        (
            format!("type Item = super::a::Token; {}", equal("Item")),
            "# [cfg (test)] impl PartialEq for Item",
        ),
    ] {
        let generated = tokens(&expanded("example:desk@1.0.0", &desk(&c)));
        assert!(generated.contains(written), "{c}\n{generated}");
    }
}

/// The macro reads a type that enters the WIT before the compiler evaluates `#[cfg(..)]` and
/// `#[cfg_attr(..)]`: a field, a case or a case's payload under `#[cfg(..)]`, which the WIT would
/// hold in every configuration, is refused, on a record, an enum or a variant, and so is the
/// type, a field or a case under a `#[cfg_attr(..)]` wrapping a `#[cfg(..)]`, at any depth and
/// beside any attribute, one that is no `syn::Meta` included, and the field of a newtype that
/// enters the WIT under either; any
/// other `#[cfg_attr(..)]` on the type or on a member is the compiler's to evaluate, on the
/// author's type. Kept out of the WIT, the same type is the author's, as written.
#[test]
fn what_the_macro_cannot_evaluate_is_refused() {
    let module = |types: &str, returned: &str| {
        format!(
            "mod office {{
                pub mod permits {{
                    {types}
                    #[service]
                    pub struct Permits;
                    impl Permits {{ pub fn check() -> {returned} {{ todo!() }} }}
                }}
            }}"
        )
    };
    for (types, returned, message) in [
        (
            "pub struct Grant { pub who: String, #[cfg(feature = \"audit\")] pub reason: String }",
            "Grant",
            "`#[cfg(..)]` on the field `Grant::reason`: `Grant` enters the WIT, which the macro writes before the compiler evaluates the attribute, so the WIT would hold the field in every configuration",
        ),
        (
            "pub enum Level { Read, #[cfg(feature = \"admin\")] Admin }",
            "Level",
            "`#[cfg(..)]` on the case `Level::Admin`: `Level` enters the WIT, which the macro writes before the compiler evaluates the attribute, so the WIT would hold the case in every configuration",
        ),
        (
            "pub enum Holder { Person(#[cfg(feature = \"named\")] String), Nobody }",
            "Holder",
            "`#[cfg(..)]` on the payload of `Holder::Person`: `Holder` enters the WIT, which the macro writes before the compiler evaluates the attribute, so the WIT would hold the payload in every configuration",
        ),
        (
            "#[cfg_attr(test, cfg(feature = \"audit\"))] pub struct Grant { pub who: String }",
            "Grant",
            "`#[cfg_attr(..)]` wrapping `#[cfg(..)]` on the record `Grant`: `Grant` enters the WIT, which the macro writes before the compiler evaluates the attribute, so the WIT would hold the record and the macro would convert `Grant` to and from the bindings' type in every configuration",
        ),
        (
            "pub struct Grant { pub who: String, #[cfg_attr(test, cfg(feature = \"audit\"))] pub reason: String }",
            "Grant",
            "`#[cfg_attr(..)]` wrapping `#[cfg(..)]` on the field `Grant::reason`: `Grant` enters the WIT, which the macro writes before the compiler evaluates the attribute, so the WIT would hold the field in every configuration",
        ),
        (
            "pub enum Level { Read, #[cfg_attr(test, cfg_attr(docsrs, cfg(feature = \"admin\")))] Admin }",
            "Level",
            "`#[cfg_attr(..)]` wrapping `#[cfg(..)]` on the case `Level::Admin`: `Level` enters the WIT, which the macro writes before the compiler evaluates the attribute, so the WIT would hold the case in every configuration",
        ),
        (
            "pub struct Grant { pub who: String, #[cfg_attr(test, cfg(feature = \"audit\"), doc = m!{why})] pub reason: String }",
            "Grant",
            "`#[cfg_attr(..)]` wrapping `#[cfg(..)]` on the field `Grant::reason`: `Grant` enters the WIT, which the macro writes before the compiler evaluates the attribute, so the WIT would hold the field in every configuration",
        ),
        (
            "pub struct Spot(#[cfg(feature = \"x\")] pub u32);",
            "Spot",
            "`#[cfg(..)]` on the field of the newtype `Spot`: `Spot` enters the WIT as its field, which the macro writes before the compiler evaluates the attribute, so the WIT would hold the field in every configuration",
        ),
        (
            "pub struct Spot(#[cfg_attr(test, cfg(feature = \"x\"))] pub u32);",
            "Spot",
            "`#[cfg_attr(..)]` wrapping `#[cfg(..)]` on the field of the newtype `Spot`: `Spot` enters the WIT as its field",
        ),
    ] {
        let error = refused("example:office@1.0.0", &module(types, returned));
        assert!(error.contains(message), "{types}: {error}");
        expanded("example:office@1.0.0", &module(types, "u32"));
    }
    let conditional = "#[cfg_attr(feature = \"audit\", allow(unused), cfg_attr(test, serde(skip)))] pub who: String";
    let generated = tokens(&expanded(
        "example:office@1.0.0",
        &module(&format!("pub struct Grant {{ {conditional} }}"), "Grant"),
    ));
    assert!(
        generated.contains("pub struct Grant { # [cfg_attr (feature = \"audit\" , allow (unused) , cfg_attr (test , serde (skip)))] pub who : String }"),
        "{generated}"
    );
}

/// A `#[cfg_attr(..)]` wrapping only Rust's own attributes that the generated type never takes,
/// such as `allow`, `doc` or `deprecated`, changes nothing the macro writes: it may sit on a type
/// that enters the WIT, its fields and its cases.
#[test]
fn a_cfg_attr_wrapping_only_what_the_generated_type_never_takes_expands() {
    let module = expanded(
        "example:office@1.0.0",
        "mod office {
            #[cfg_attr(test, deprecated, cfg_attr(docsrs, doc(hidden)))]
            pub struct Grant { #[cfg_attr(test, allow(dead_code))] pub who: String }
            pub enum Level { #[cfg_attr(test, allow(unused))] Read, Write }
            pub mod permits {
                use super::{Grant, Level};
                #[service]
                pub struct Permits;
                impl Permits { pub fn issue(level: Level) -> Grant { todo!() } }
            }
        }",
    );
    let text = resolved(&module);
    for expected in [
        "  record grant {\n    who: string,\n  }\n",
        "  enum level {\n    read,\n    write,\n  }\n",
    ] {
        assert!(text.contains(expected), "{expected}\n{text}");
    }
}

/// The macro writes the WIT, and the conversions of a record, an enum or a variant that enters it,
/// before the compiler evaluates `#[cfg(..)]`: the type would stay in the WIT and in the generated
/// code in every configuration, the attribute doing nothing, so a `#[cfg(..)]` on a type that
/// enters the WIT is refused. The same type without the attribute enters the WIT, and kept out
/// of the WIT, the type is the author's, as written, `#[cfg(..)]` included.
#[test]
fn a_type_entering_the_wit_under_cfg_is_refused() {
    let module = |types: &str, returned: &str| {
        format!(
            "mod office {{
                pub mod permits {{
                    {types}
                    #[service]
                    pub struct Permits;
                    impl Permits {{ pub fn check() -> {returned} {{ todo!() }} }}
                }}
            }}"
        )
    };
    for (kind, name, item, entered, kept) in [
        (
            "record",
            "Grant",
            "pub struct Grant { pub who: String }",
            "  record grant {\n    who: string,\n  }\n",
            "# [cfg (feature = \"audit\")] pub struct Grant { pub who : String }",
        ),
        (
            "enum",
            "Level",
            "pub enum Level { Read, Write }",
            "  enum level {\n    read,\n    write,\n  }\n",
            "# [cfg (feature = \"audit\")] pub enum Level { Read , Write }",
        ),
        (
            "variant",
            "Holder",
            "pub enum Holder { Person(String), Nobody }",
            "  variant holder {\n    person(string),\n    nobody,\n  }\n",
            "# [cfg (feature = \"audit\")] pub enum Holder { Person (String) , Nobody }",
        ),
    ] {
        let conditional = format!("#[cfg(feature = \"audit\")] {item}");
        let error = refused("example:office@1.0.0", &module(&conditional, name));
        let message = format!(
            "`#[cfg(..)]` on the {kind} `{name}`: `{name}` enters the WIT, which the macro writes before the compiler evaluates the attribute, so the WIT would hold the {kind} and the macro would convert `{name}` to and from the bindings' type in every configuration; remove the attribute, or keep `{name}` out of the WIT"
        );
        assert!(error.contains(&message), "{item}: {error}");
        let text = resolved(&expanded("example:office@1.0.0", &module(item, name)));
        assert!(text.contains(entered), "{entered}\n{text}");
        let generated = tokens(&expanded(
            "example:office@1.0.0",
            &module(&conditional, "u32"),
        ));
        assert!(generated.contains(kept), "{kept}\n{generated}");
    }
}

/// A `#[cfg(..)]` as an author writes it on an item, plainly or under `#[cfg_attr(..)]`, which
/// keeps the item in some configurations only, with how the errors name it.
const CONDITIONS: [(&str, &str); 2] = [
    ("#[cfg(feature = \"audit\")]", "`#[cfg(..)]`"),
    (
        "#[cfg_attr(test, cfg(feature = \"audit\"))]",
        "`#[cfg_attr(..)]` wrapping `#[cfg(..)]`",
    ),
];

/// The conditions an item takes refused, by whether the macro evaluates a plain `#[cfg(..)]` on it
/// itself (`cfg`): on a service, its `impl` blocks and their functions, a hook and a sub-module
/// holding one of these it does, so only the one under `#[cfg_attr(..)]` is refused there, and
/// otherwise both are.
fn refused_conditions(evaluated: bool) -> impl Iterator<Item = (&'static str, &'static str)> {
    CONDITIONS.into_iter().skip(usize::from(evaluated))
}

/// What the error asks for: the plain form where the macro evaluates it, else no attribute.
fn instead(evaluated: bool) -> &'static str {
    if evaluated {
        "write the condition as a plain `#[cfg(..)]`, which the macro evaluates"
    } else {
        "remove the attribute"
    }
}

/// The macro writes the code serving a struct it marks before the compiler evaluates
/// `#[cfg(..)]`, and that code names the struct in every configuration: the kernel's callbacks
/// build and read a state and open and close a resource of the root, a bridge calls the functions
/// of a service and of a WIT resource, and a declared hook's export and `run` serve its struct.
/// Where the attribute is off, the compiler would find the struct gone, so a `#[cfg(..)]` on a
/// marked struct is refused, before or after the marker, written plainly or under
/// `#[cfg_attr(..)]`, and the same module without it expands. On a service and on a hook the
/// macro evaluates a plain `#[cfg(..)]` itself (`cfg`), so only one under `#[cfg_attr(..)]` is
/// refused there, pointing to the plain form.
#[test]
fn a_marked_struct_under_cfg_is_refused() {
    // A state and a WIT resource are the service's, in its module; the rest are the Orb's.
    let module = |items: &str, owned: bool| {
        let (root, owned) = if owned { ("", items) } else { (items, "") };
        format!(
            "mod office {{
                {root}
                pub mod permits {{
                    {owned}
                    #[service]
                    pub struct Permits;
                    impl Permits {{ pub fn check() -> u32 {{ 0 }} }}
                }}
            }}"
        )
    };
    for (items, owned, what, name, does, evaluated) in [
        (
            "{cfg} #[state] pub struct Tally { pub count: u32 }",
            true,
            "state",
            "Tally",
            "builds and reads it",
            false,
        ),
        (
            "{cfg} #[resource] pub struct Pool { pub size: u32 }
            impl Pool { #[open] pub fn open() -> Self { Pool { size: 0 } } }",
            false,
            "resource",
            "Pool",
            "opens and closes it",
            false,
        ),
        (
            "{cfg} #[wit_resource] pub struct Badge { holder: String }
            impl Badge {
                #[constructor]
                pub fn new(holder: String) -> Self { Badge { holder } }
                pub fn holder(&self) -> String { self.holder.clone() }
            }",
            true,
            "resource",
            "Badge",
            "calls its functions",
            false,
        ),
        (
            "pub mod ledger {
                #[service] {cfg} pub struct Ledger;
                impl Ledger { pub fn count() -> u32 { 0 } }
            }",
            false,
            "service",
            "Ledger",
            "calls its functions",
            true,
        ),
        (
            "{cfg} #[hook(composition = series, input = Grant)] pub struct Granted;
            pub struct Grant { pub who: String }",
            false,
            "hook",
            "Granted",
            "runs it",
            true,
        ),
    ] {
        for (condition, written) in refused_conditions(evaluated) {
            let conditional = module(&items.replace("{cfg}", condition), owned);
            let error = refused("example:office@1.0.0", &conditional);
            let message = format!(
                "{written} on the {what} `{name}`: the macro writes the code that {does} before the compiler evaluates the attribute, so that code would name `{name}` in every configuration; {}",
                instead(evaluated)
            );
            assert!(error.contains(&message), "{condition} {items}: {error}");
        }
        expanded(
            "example:office@1.0.0",
            &module(&items.replace("{cfg}", ""), owned),
        );
    }
}

/// The macro writes the code calling a function it reads before the compiler evaluates
/// `#[cfg(..)]`, and that code names the function in every configuration: a bridge calls the
/// `pub fn` of a service, derived or implemented, and of a WIT resource, and its constructor, the
/// kernel's callbacks a function marked `#[validate]`, `#[open]` or `#[close]`, and a hook's
/// export a contribution. Where the attribute is off, the compiler would find the function gone,
/// or a WIT resource's bridge calling itself, so a `#[cfg(..)]` on such a function, or on the
/// `impl` block holding it, is refused, written plainly or under `#[cfg_attr(..)]`, and the same
/// module without it expands. On a service's `pub fn`, the `impl` block holding it and a
/// contribution the macro evaluates a plain `#[cfg(..)]` itself (`cfg`), so only one under
/// `#[cfg_attr(..)]` is refused there, pointing to the plain form. A function the macro does not
/// read keeps its `#[cfg(..)]`.
#[test]
fn a_function_under_cfg_is_refused() {
    // The items of the service, in its module, and those of the Orb, beside it.
    let module = |owned: &str, root: &str| {
        format!(
            "mod office {{
                {root}
                pub mod permits {{
                    {owned}
                    #[service]
                    pub struct Permits;
                    impl Permits {{ pub fn check() -> u32 {{ 0 }} }}
                }}
            }}"
        )
    };
    let office = |items: &str| module(items, "");
    let beside = |items: &str| module("", items);
    let keeper = consumed("cfg-keeper", LEDGER_WIT);
    let blocker = consumed("cfg-blocker", ADMISSION_WIT);
    for (package, dir, module, what, name, evaluated) in [
        (
            "example:office@1.0.0",
            None,
            office("impl Permits { {cfg} pub fn audit() -> u32 { 1 } }"),
            "function",
            "Permits::audit",
            true,
        ),
        (
            "example:office@1.0.0",
            None,
            office("{cfg} impl Permits { fn helper() {} pub fn audit() -> u32 { 1 } }"),
            "`impl` block holding",
            "Permits::audit",
            true,
        ),
        (
            "example:keeper@1.0.0",
            Some(&keeper),
            KEEPER.replace("pub fn total", "{cfg} pub fn total"),
            "function",
            "Keeper::total",
            true,
        ),
        (
            "example:office@1.0.0",
            None,
            office(
                "#[wit_resource] pub struct Badge { holder: String }
                impl Badge {
                    #[constructor]
                    pub fn new(holder: String) -> Self { Badge { holder } }
                    {cfg} pub fn holder(&self) -> String { self.holder.clone() }
                }",
            ),
            "function",
            "Badge::holder",
            false,
        ),
        (
            "example:office@1.0.0",
            None,
            office(
                "#[wit_resource] pub struct Badge { holder: String }
                impl Badge { #[constructor] pub fn new(holder: String) -> Self { Badge { holder } } }
                {cfg} impl Badge { pub fn holder(&self) -> String { self.holder.clone() } }",
            ),
            "`impl` block holding",
            "Badge::holder",
            false,
        ),
        (
            "example:office@1.0.0",
            None,
            office(
                "#[wit_resource] pub struct Badge { holder: String }
                impl Badge {
                    {cfg} #[constructor]
                    pub fn new(holder: String) -> Self { Badge { holder } }
                }",
            ),
            "function",
            "Badge::new",
            false,
        ),
        (
            "example:office@1.0.0",
            None,
            office(
                "#[state] pub struct Tally { pub count: u32 }
                impl Tally {
                    #[validate] {cfg}
                    pub fn check(&self) -> Result<(), String> { Ok(()) }
                }",
            ),
            "function",
            "Tally::check",
            false,
        ),
        (
            "example:office@1.0.0",
            None,
            beside(
                "#[resource] pub struct Pool { pub size: u32 }
                impl Pool { {cfg} #[open] pub fn open() -> Self { Pool { size: 0 } } }",
            ),
            "function",
            "Pool::open",
            false,
        ),
        (
            "example:office@1.0.0",
            None,
            beside(
                "#[resource] pub struct Pool { pub size: u32 }
                {cfg} impl Pool {
                    #[open] pub fn open() -> Self { Pool { size: 0 } }
                    #[close] pub fn close(self) {}
                }",
            ),
            "`impl` block holding",
            "Pool::open",
            false,
        ),
        (
            "example:blocker@1.0.0",
            Some(&blocker),
            "mod blocker {
                {cfg}
                #[hook(\"example:admission/guard@1.0.0\", priority = -7)]
                pub fn block(input: guard::Admission) -> guard::Admission { input }
            }"
            .to_owned(),
            "contribution",
            "block",
            true,
        ),
    ] {
        let with = || options(package, dir.map(std::path::PathBuf::as_path));
        for (condition, written) in refused_conditions(evaluated) {
            let error = refused_with(with(), &module.replace("{cfg}", condition));
            let message = format!(
                "{written} on the {what} `{name}`: the macro writes the code that calls it before the compiler evaluates the attribute, so that code would name `{name}` in every configuration; {}",
                instead(evaluated)
            );
            assert!(error.contains(&message), "{condition} {module}: {error}");
        }
        expanded_with(with(), &module.replace("{cfg}", ""));
    }
    let kept = tokens(&expanded(
        "example:office@1.0.0",
        &office(
            "impl Permits { #[cfg(test)] fn helper() -> u32 { 2 } }
            #[cfg(test)] impl Permits { fn other() {} }",
        ),
    ));
    for expected in [
        "# [cfg (test)] fn helper () -> u32 { 2 }",
        "# [cfg (test)] impl Permits { fn other () { } }",
    ] {
        assert!(kept.contains(expected), "{expected}\n{kept}");
    }
}

/// A `#[cfg(..)]` on a sub-module drops every item of the module where it is off, while the code
/// the macro writes for a struct it marks or a contribution counts on the item in every
/// configuration, as under a `#[cfg(..)]` of the item's own: the export of a service, a hook or a
/// contribution, which the bindings require, is written in the item's module and goes with it,
/// and the code written elsewhere names a state, a resource or a WIT resource through the module.
/// So a `#[cfg(..)]` on a sub-module holding such an item, in the module itself or below it, is
/// refused, written plainly, under `#[cfg_attr(..)]` or inside the module, and the same module
/// without it expands. On a sub-module holding a service or a hook the macro evaluates a plain
/// `#[cfg(..)]` itself (`cfg`), so only one under `#[cfg_attr(..)]` is refused there, pointing to
/// the plain form. A sub-module holding nothing the macro marks keeps its `#[cfg(..)]`.
#[test]
fn a_sub_module_under_cfg_holding_a_marked_item_is_refused() {
    // The items of the service, in its module, and those of the Orb, beside it.
    let module = |owned: &str, root: &str| {
        format!(
            "mod office {{
                pub mod desk {{
                    #[service]
                    pub struct Desk;
                    impl Desk {{ pub fn open() -> u32 {{ 1 }} }}
                    {owned}
                }}
                {root}
            }}"
        )
    };
    let office = |items: &str| module("", items);
    let desk = |items: &str| module(items, "");
    let blocker = consumed("cfg-module-blocker", ADMISSION_WIT);
    for (package, dir, module, what, name, does, evaluated) in [
        (
            "example:office@1.0.0",
            None,
            office(
                "{cfg} pub mod audit {
                    #[service]
                    pub struct Permits;
                    impl Permits { pub fn check() -> u32 { 0 } }
                }",
            ),
            "module `audit` holding the service",
            "Permits",
            "calls its functions",
            true,
        ),
        (
            "example:office@1.0.0",
            None,
            office(
                "{cfg} pub mod audit {
                    pub mod checks {
                        #[service]
                        pub struct Permits;
                        impl Permits { pub fn check() -> u32 { 0 } }
                    }
                }",
            ),
            "module `audit` holding the service",
            "Permits",
            "calls its functions",
            true,
        ),
        (
            "example:office@1.0.0",
            None,
            desk("{cfg} pub mod kept { #[state] pub struct Tally { pub count: u32 } }"),
            "module `kept` holding the state",
            "Tally",
            "builds and reads it",
            false,
        ),
        (
            "example:office@1.0.0",
            None,
            office(
                "{cfg} pub mod pools {
                    #[resource] pub struct Pool { pub size: u32 }
                    impl Pool { #[open] pub fn open() -> Self { Pool { size: 0 } } }
                }",
            ),
            "module `pools` holding the resource",
            "Pool",
            "opens and closes it",
            false,
        ),
        (
            "example:office@1.0.0",
            None,
            desk(
                "{cfg} pub mod badges {
                    #[wit_resource] pub struct Badge { holder: String }
                    impl Badge {
                        #[constructor]
                        pub fn new(holder: String) -> Self { Badge { holder } }
                        pub fn holder(&self) -> String { self.holder.clone() }
                    }
                }",
            ),
            "module `badges` holding the resource",
            "Badge",
            "calls its functions",
            false,
        ),
        (
            "example:office@1.0.0",
            None,
            office(
                "{cfg} pub mod grants {
                    #[hook(composition = series, input = Grant)] pub struct Granted;
                    pub struct Grant { pub who: String }
                }",
            ),
            "module `grants` holding the hook",
            "Granted",
            "runs it",
            true,
        ),
        (
            "example:blocker@1.0.0",
            Some(&blocker),
            office(
                "{cfg} pub mod blocks {
                    #[hook(\"example:admission/guard@1.0.0\", priority = -7)]
                    pub fn block(input: super::guard::Admission) -> super::guard::Admission { input }
                }",
            ),
            "module `blocks` holding the contribution",
            "block",
            "calls it",
            true,
        ),
    ] {
        let with = || options(package, dir.map(std::path::PathBuf::as_path));
        for (condition, written) in refused_conditions(evaluated) {
            let error = refused_with(with(), &module.replace("{cfg}", condition));
            let message = format!(
                "{written} on the {what} `{name}`: the macro writes the code that {does} before the compiler evaluates the attribute, so that code would name `{name}` in every configuration; {}",
                instead(evaluated)
            );
            assert!(error.contains(&message), "{condition} {module}: {error}");
        }
        expanded_with(with(), &module.replace("{cfg}", ""));
    }
    let inner = office(
        "pub mod audit {
            #![cfg_attr(test, cfg(feature = \"audit\"))]
            pub mod permits {
                #[service]
                pub struct Permits;
                impl Permits { pub fn check() -> u32 { 0 } }
            }
        }",
    );
    let error = refused("example:office@1.0.0", &inner);
    assert!(
        error.contains("`#[cfg_attr(..)]` wrapping `#[cfg(..)]` on the module `audit` holding the service `Permits`: the macro writes the code that calls its functions before the compiler evaluates the attribute, so that code would name `Permits` in every configuration; write the condition as a plain `#[cfg(..)]`, which the macro evaluates"),
        "{error}"
    );
    let kept = tokens(&expanded(
        "example:office@1.0.0",
        &office(
            "#[cfg(feature = \"audit\")] pub mod extra {
                pub struct Note { pub text: String }
                pub fn two() -> u32 { 2 }
            }
            #[cfg(test)] mod tests { #[test] fn one() {} }",
        ),
    ));
    for expected in [
        "# [cfg (feature = \"audit\")] pub mod extra {",
        "# [cfg (test)] mod tests {",
    ] {
        assert!(kept.contains(expected), "{expected}\n{kept}");
    }
}

/// The code the macro writes calling a function it reads passes each parameter it read, before
/// the compiler evaluates `#[cfg(..)]`: where the attribute is off, the compiler drops the
/// parameter and the call passes one too many. So a `#[cfg(..)]` on a parameter, `self` included,
/// of a service's `pub fn`, derived or implemented, of a WIT resource's function or constructor,
/// of a function marked `#[validate]`, `#[open]` or `#[close]`, or of a contribution, is refused,
/// written plainly or under `#[cfg_attr(..)]`, and the same module without it expands. A function
/// the macro does not read keeps its parameter's `#[cfg(..)]`, and so does a
/// `#[cfg(test)] mod tests` holding only tests and impls.
#[test]
fn a_parameter_under_cfg_is_refused() {
    // The items of the service, in its module, and those of the Orb, beside it.
    let module = |owned: &str, root: &str| {
        format!(
            "mod office {{
                {root}
                pub mod permits {{
                    {owned}
                    #[service]
                    pub struct Permits;
                    impl Permits {{ pub fn check() -> u32 {{ 0 }} }}
                }}
            }}"
        )
    };
    let office = |items: &str| module(items, "");
    let beside = |items: &str| module("", items);
    let badge = |functions: &str| {
        office(&format!(
            "#[wit_resource] pub struct Badge {{ holder: String }}
            impl Badge {{ {functions} }}"
        ))
    };
    let keeper = consumed("cfg-param-keeper", LEDGER_WIT);
    let blocker = consumed("cfg-param-blocker", ADMISSION_WIT);
    let constructor = "#[constructor] pub fn new(holder: String) -> Self { Badge { holder } }";
    for (package, dir, module, what, name, param) in [
        (
            "example:office@1.0.0",
            None,
            office("impl Permits { pub fn audit(level: u32, {cfg} extra: u32) -> u32 { level } }"),
            "function",
            "Permits::audit",
            "extra",
        ),
        (
            "example:keeper@1.0.0",
            Some(&keeper),
            KEEPER.replace("add(entry", "add({cfg} entry"),
            "function",
            "Keeper::add",
            "entry",
        ),
        (
            "example:office@1.0.0",
            None,
            badge("#[constructor] pub fn new({cfg} holder: String) -> Self { Badge { holder } }"),
            "function",
            "Badge::new",
            "holder",
        ),
        (
            "example:office@1.0.0",
            None,
            badge(&format!(
                "{constructor} pub fn holder({{cfg}} &self) -> String {{ self.holder.clone() }}"
            )),
            "function",
            "Badge::holder",
            "self",
        ),
        (
            "example:office@1.0.0",
            None,
            badge(&format!(
                "{constructor} pub fn signed(&self, {{cfg}} by: String) -> String {{ by }}"
            )),
            "function",
            "Badge::signed",
            "by",
        ),
        (
            "example:office@1.0.0",
            None,
            office(
                "#[state] pub struct Tally { pub count: u32 }
                impl Tally {
                    #[validate]
                    pub fn check({cfg} &self) -> Result<(), String> { Ok(()) }
                }",
            ),
            "function",
            "Tally::check",
            "self",
        ),
        (
            "example:office@1.0.0",
            None,
            beside(
                "#[resource] pub struct Pool { pub size: u32 }
                impl Pool {
                    #[open] pub fn open() -> Self { Pool { size: 0 } }
                    #[close] pub fn close({cfg} self) {}
                }",
            ),
            "function",
            "Pool::close",
            "self",
        ),
        (
            "example:blocker@1.0.0",
            Some(&blocker),
            "mod blocker {
                #[hook(\"example:admission/guard@1.0.0\", priority = -7)]
                pub fn block({cfg} input: guard::Admission) -> guard::Admission { input }
            }"
            .to_owned(),
            "contribution",
            "block",
            "input",
        ),
    ] {
        let with = || options(package, dir.map(std::path::PathBuf::as_path));
        for (condition, written) in CONDITIONS {
            let error = refused_with(with(), &module.replace("{cfg}", condition));
            let message = format!(
                "{written} on the parameter `{param}` of the {what} `{name}`: the macro writes the code that calls it before the compiler evaluates the attribute, so that code would pass `{param}` in every configuration; remove the attribute"
            );
            assert!(error.contains(&message), "{condition} {module}: {error}");
        }
        expanded_with(with(), &module.replace("{cfg}", ""));
    }
    let kept = tokens(&expanded(
        "example:office@1.0.0",
        &office(
            "impl Permits { fn helper(level: u32, #[cfg(test)] extra: u32) -> u32 { level } }
            #[cfg(test)]
            mod tests {
use super::*;
                impl Permits { pub fn probe(#[cfg(test)] extra: u32) -> u32 { extra } }
                #[test]
                fn one() {}
            }",
        ),
    ));
    for expected in [
        "fn helper (level : u32 , # [cfg (test)] extra : u32)",
        "# [cfg (test)] mod tests {",
        "pub fn probe (# [cfg (test)] extra : u32)",
    ] {
        assert!(kept.contains(expected), "{expected}\n{kept}");
    }
}

const NESTED_WIT: &str = "package example:ledger@1.0.0;
interface book {
  resource entry {
    constructor(label: string);
    next: func() -> option<entry>;
    split: static func() -> tuple<entry, entry>;
  }
  type maybe = option<entry>;
  find: func(label: string) -> option<entry>;
  aliased: func(label: string) -> maybe;
  many: func() -> list<result<entry, string>>;
}
";

/// An implemented interface wraps its resources inside options, lists, results and tuples too,
/// through an alias of one: the WIT says where they are.
#[test]
fn an_implemented_interface_wraps_its_nested_resources() {
    let dir = consumed("nested", NESTED_WIT);
    let module = orb_with(
        options("example:keeper@1.0.0", Some(&dir)),
        "mod keeper {
            pub mod keeper {
                #[wit_resource]
                pub struct Entry { label: String }
                impl Entry {
                    #[constructor]
                    pub fn new(label: String) -> Self { Entry { label } }
                    pub fn next(&self) -> Option<Entry> { None }
                    pub fn split() -> (Entry, Entry) { todo!() }
                }
                #[service(\"example:ledger/book@1.0.0\")]
                pub struct Keeper;
                impl Keeper {
                    pub fn find(label: String) -> Option<Entry> { None }
                    pub fn aliased(label: String) -> Option<Entry> { None }
                    pub fn many() -> Vec<Result<Entry, String>> { Vec::new() }
                }
            }
        }",
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let book = "super :: exports :: example :: ledger :: book";
    let generated = tokens(&module);
    for expected in [
        format!(
            "fn find (label : __tembra_alloc :: string :: String) -> :: core :: option :: Option < {book} :: Entry > {{ Keeper :: find (label) . map (| item | {book} :: Entry :: new (item)) }}"
        ),
        format!(
            "fn aliased (label : __tembra_alloc :: string :: String) -> {book} :: Maybe {{ Keeper :: aliased (label) . map (| item | {book} :: Entry :: new (item)) }}"
        ),
        format!(
            "Keeper :: many () . into_iter () . map (| item | match item {{ :: core :: result :: Result :: Ok (item) => :: core :: result :: Result :: Ok ({book} :: Entry :: new (item)) ,"
        ),
        format!(
            "fn next (& self ,) -> :: core :: option :: Option < {book} :: Entry > {{ Entry :: next (self ,) . map (| item | {book} :: Entry :: new (item)) }}"
        ),
        format!(
            "fn split () -> ({book} :: Entry , {book} :: Entry ,) {{ {{ let (item0 , item1 ,) = Entry :: split () ; ({book} :: Entry :: new (item0) , {book} :: Entry :: new (item1) ,) }} }}"
        ),
    ] {
        assert!(generated.contains(&expected), "{expected}\n{generated}");
    }
}

/// The constructor is the function marked `#[constructor]`, of any name; a `pub fn new` without
/// the marker is a static function of the resource, and the marked function has one shape.
#[test]
fn the_constructor_is_the_marked_function_not_the_one_named_new() {
    let renamed = expanded(
        "example:desk@1.0.0",
        &DESK.replace(
            "pub fn new(n: u32) -> Session { Session { n } }",
            "fn numbered(n: u32) -> Self { Session { n } }",
        ),
    );
    assert!(
        wit(&renamed).contains("    constructor(n: u32);\n"),
        "{}",
        wit(&renamed)
    );
    assert!(
        tokens(&renamed).contains("fn new (n : u32) -> Self { Session :: numbered (n) }"),
        "{}",
        tokens(&renamed)
    );
    let unmarked = expanded("example:desk@1.0.0", &DESK.replace("#[constructor]\n", ""));
    assert!(
        !wit(&unmarked).contains("constructor("),
        "{}",
        wit(&unmarked)
    );
    assert!(
        wit(&unmarked).contains("    new: static func(n: u32) -> session;\n"),
        "{}",
        wit(&unmarked)
    );
    for wrong in [
        "pub fn new(&self) -> Session { Session { n: 0 } }",
        "pub fn new(n: u32) -> u32 { n }",
    ] {
        let error = refused(
            "example:desk@1.0.0",
            &DESK.replace("pub fn new(n: u32) -> Session { Session { n } }", wrong),
        );
        assert!(error.contains("#[constructor] marks"), "{wrong}: {error}");
    }
}

/// A state has an independent WIT schema while its Rust type stays the author's.
#[test]
fn a_state_enters_the_wit_only_when_a_method_mentions_it() {
    let module = expanded(
        "example:ledger@1.0.0",
        "mod ledger {
            pub mod pinned {
                #[state]
                pub struct Balance { pub total: i64 }
                #[service]
                pub struct Pinned;
                impl Pinned { pub fn add(amount: i64) -> i64 { Balance::update(|b| b.total += amount).total } }
            }
        }",
    );
    assert!(
        wit(&module).contains("interface state-pinned"),
        "{}",
        wit(&module)
    );
    assert!(
        wit(&module).contains("record balance {\n    total: s64,"),
        "{}",
        wit(&module)
    );
    assert_eq!(wit(&module).matches("record balance").count(), 1);
    let generated = tokens(&module);
    assert!(
        generated.contains("pub struct Balance { pub total : i64 }"),
        "{generated}"
    );
    assert!(!generated.contains("# [derive (:: serde"), "{generated}");
    assert!(!generated.contains("pub use exports :: example :: ledger :: pinned :: { Balance }"));
}

/// Structural state schemas preserve all author types and serialization attributes as written.
#[test]
fn the_types_a_state_out_of_the_wit_reaches_stay_as_written() {
    let module = expanded(
        "example:ledger@1.0.0",
        "mod ledger {
            #[derive(Default, serde::Serialize, serde::Deserialize)]
            pub enum Phase { #[default] Open, Closed }
            #[derive(serde::Serialize, serde::Deserialize)]
            pub struct Note { pub text: String }
            #[derive(Default, serde::Serialize, serde::Deserialize)]
            pub struct Shown { pub at: u64 }
            pub mod pinned {
                use super::{Note, Phase, Shown};
                #[state]
                #[derive(Default, serde::Serialize, serde::Deserialize)]
                pub struct Balance { pub total: i64, pub phase: Phase, pub notes: Vec<Note>, pub shown: Shown }
                #[service]
                pub struct Pinned;
                impl Pinned {
                    pub fn add(amount: i64) -> i64 { amount }
                    pub fn last_shown() -> Shown { todo!() }
                }
            }
        }",
    );
    let derived = "# [derive (Default , serde :: Serialize , serde :: Deserialize)]";
    let generated = tokens(&module);
    for expected in [
        format!("{derived} pub struct Balance"),
        format!("{derived} pub enum Phase"),
        "# [derive (serde :: Serialize , serde :: Deserialize)] pub struct Note".into(),
        format!("{derived} pub struct Shown"),
    ] {
        assert!(generated.contains(&expected), "{expected}\n{generated}");
    }
    assert!(!generated.contains("# [derive (:: serde"), "{generated}");
}

/// A type is translated to WIT only once a method, a resource or a hook reaches it: a type no
/// method mentions stays ordinary Rust whatever it holds, an array, a reference or a variant with
/// named fields, and the same type is a compile error once it enters the WIT.
#[test]
fn only_a_type_that_enters_the_wit_needs_a_wit_spelling() {
    let module = |returned: &str| {
        format!(
            "mod safe {{
                pub struct Digest {{ pub bytes: [u8; 32] }}
                pub enum Shape {{ Circle {{ radius: u32 }}, Rectangle(u32, u32) }}
                #[resource]
                pub struct Banner {{ pub text: &'static str }}
                impl Banner {{ #[open] pub fn open() -> Self {{ Banner {{ text: \"safe\" }} }} }}
                pub mod vault {{
                    use super::{{Banner, Digest, Shape}};
                    #[state]
                    pub struct Sealed {{ pub count: u32 }}
                    #[service]
                    pub struct Vault;
                    impl Vault {{ pub fn get() -> {returned} {{ todo!() }} }}
                }}
            }}"
        )
    };
    let kept = expanded("example:vault@1.0.0", &module("u32"));
    let text = wit(&kept);
    for expected in [
        "get: func() -> u32;",
        "interface state-vault",
        "import tembra:guest/resources@1.0.0;",
    ] {
        assert!(text.contains(expected), "{expected}\n{text}");
    }
    assert!(!text.contains("record digest"), "{text}");
    let generated = tokens(&kept);
    for expected in [
        "pub struct Digest { pub bytes : [u8 ; 32] }",
        "pub struct Sealed { pub count : u32 }",
        "pub enum Shape { Circle { radius : u32 } , Rectangle (u32 , u32) }",
        "pub struct Banner { pub text : & 'static str }",
    ] {
        assert!(generated.contains(expected), "{expected}\n{generated}");
    }
    for (returned, message) in [
        ("Digest", "this type has no WIT equivalent"),
        (
            "Shape",
            "`Shape::Rectangle` carries 2 unnamed payloads: a case carries nothing, one unnamed payload or named fields",
        ),
        ("Banner", "WIT boundaries pass owned values"),
    ] {
        let error = refused("example:vault@1.0.0", &module(returned));
        assert!(error.contains(message), "{returned}: {error}");
    }
}

/// A type that enters the WIT stays the author's, with what a generated type in its place would
/// have dropped: an explicit discriminant, which the conversions never read, and `#[serde(..)]` on
/// the item, its fields or its variants, a state's included, which serde reads on the author's type.
#[test]
fn what_a_generated_type_would_drop_stays_the_authors() {
    let module = |types: &str, returned: &str| {
        format!(
            "mod ledger {{
                pub mod desk {{
                    {types}
                    #[service]
                    pub struct Desk;
                    impl Desk {{ pub fn get() -> {returned} {{ todo!() }} }}
                }}
            }}"
        )
    };
    for (types, returned, kept) in [
        (
            "pub enum Priority { Low = 10, High = 90 }",
            "Priority",
            "pub enum Priority { Low = 10 , High = 90 } impl :: core :: convert :: From < Priority > for super :: exports :: example :: ledger :: desk :: Priority { fn from (value : Priority) -> Self { match value { Priority :: Low => Self :: Low , Priority :: High => Self :: High , } } }",
        ),
        (
            "#[serde(rename_all = \"camelCase\")] pub struct Entry { pub total_amount: i64 }",
            "Entry",
            "# [serde (rename_all = \"camelCase\")] pub struct Entry { pub total_amount : i64 }",
        ),
        (
            "pub struct Entry { #[serde(rename = \"t\")] pub total: i64 }",
            "Entry",
            "pub struct Entry { # [serde (rename = \"t\")] pub total : i64 }",
        ),
        (
            "pub enum Kind { #[serde(rename = \"p\")] Plain, Weighted(u32) }",
            "Vec<Kind>",
            "pub enum Kind { # [serde (rename = \"p\")] Plain , Weighted (u32) }",
        ),
        (
            "#[state] #[serde(deny_unknown_fields)] pub struct Entry { pub total: i64 }",
            "Entry",
            "# [serde (deny_unknown_fields)] pub struct Entry { pub total : i64 }",
        ),
    ] {
        let generated = tokens(&expanded("example:ledger@1.0.0", &module(types, returned)));
        assert!(generated.contains(kept), "{types}: {kept}\n{generated}");
        let out = tokens(&expanded("example:ledger@1.0.0", &module(types, "u32")));
        let (kept, _) = kept.split_once(" impl ").unwrap_or((kept, ""));
        assert!(out.contains(kept), "{types}: {kept}\n{out}");
    }
}

const REVIEW: &str = "mod review {
    /// What a reviewer decided.
    #[derive(Debug, Clone, PartialEq)]
    pub enum Outcome {
        Accepted,
        /// Why, and how badly.
        Refused { reason: String, severity: u32 },
        Deferred(u32),
    }
    /// A decision with its reviewer.
    pub struct Decision { pub reviewer: String, outcome: Outcome }
    /// How a reviewer voted.
    #[derive(Debug, Clone, Copy, PartialEq)]
    pub enum Vote { Yes, No }
    pub mod reviews {
        use super::{Decision, Outcome, Vote};
        #[service]
        pub struct Reviews;
        impl Reviews {
            pub fn decide(reviewer: String, vote: Vote) -> Decision { todo!() }
            pub fn outcomes(decisions: Vec<Decision>) -> Vec<Outcome> { todo!() }
            pub fn worst(outcomes: Vec<Outcome>, fallback: Option<Outcome>) -> Result<Outcome, String> { todo!() }
        }
    }
}";

/// A case with named fields enters the WIT as a record of its own, `<enum>-<case>`, the case's
/// payload. The bindings give such a case a tuple payload; the enum stays the author's, as written,
/// like every type of the module, and the macro converts each between the author's type and the
/// bindings' with `From` in both directions, in the type's module, a case with named fields field
/// by field into the record, an enum case by case. A bridge spells each type of the module as the
/// bindings' and converts it where it is, inside lists, options and results too; a string or a
/// scalar crosses as it is.
#[test]
fn an_enum_case_with_named_fields_gets_a_record_as_its_payload() {
    let module = expanded("example:review@1.0.0", REVIEW);
    assert_eq!(
        resolved(&module),
        "package example:review@1.0.0;

interface reviews {
  record outcome-refused {
    reason: string,
    severity: u32,
  }
  /// What a reviewer decided.
  variant outcome {
    accepted,
    refused(outcome-refused),
    deferred(u32),
  }
  /// A decision with its reviewer.
  record decision {
    reviewer: string,
    outcome: outcome,
  }
  /// How a reviewer voted.
  enum vote {
    yes,
    no,
  }
  decide: func(reviewer: string, vote: vote) -> decision;
  outcomes: func(decisions: list<decision>) -> list<outcome>;
  worst: func(outcomes: list<outcome>, fallback: option<outcome>) -> result<outcome, string>;
}

world review {
  export reviews;
}
"
    );
    let generated = tokens(&module);
    let bindings = "exports :: example :: review :: reviews";
    let bridge = "super :: exports :: example :: review :: reviews";
    let into = ":: core :: convert :: Into :: into";
    for expected in [
        // The author's types stay, as written.
        "# [doc = \" What a reviewer decided.\"] # [derive (Debug , Clone , PartialEq)] pub enum Outcome { Accepted , # [doc = \" Why, and how badly.\"] Refused { reason : String , severity : u32 } , Deferred (u32) , }".to_owned(),
        "# [doc = \" A decision with its reviewer.\"] pub struct Decision { pub reviewer : String , outcome : Outcome }".to_owned(),
        // The conversions of the plain enum, case by case.
        format!(
            "impl :: core :: convert :: From < Vote > for {bindings} :: Vote {{ fn from (value : Vote) -> Self {{ match value {{ Vote :: Yes => Self :: Yes , Vote :: No => Self :: No , }} }} }}"
        ),
        format!(
            "impl :: core :: convert :: From < {bindings} :: Vote > for Vote {{ fn from (value : {bindings} :: Vote) -> Self {{ match value {{ {bindings} :: Vote :: Yes => Self :: Yes , {bindings} :: Vote :: No => Self :: No , }} }} }}"
        ),
        // The conversions of the enum: the named case field by field into the record.
        format!(
            "impl :: core :: convert :: From < Outcome > for {bindings} :: Outcome {{ fn from (value : Outcome) -> Self {{ match value {{ Outcome :: Accepted => Self :: Accepted , Outcome :: Refused {{ reason , severity }} => Self :: Refused ({bindings} :: OutcomeRefused {{ reason : {into} (reason) , severity : {into} (severity) }}) , Outcome :: Deferred (item) => Self :: Deferred ({into} (item)) , }} }} }}"
        ),
        format!(
            "impl :: core :: convert :: From < {bindings} :: Outcome > for Outcome {{ fn from (value : {bindings} :: Outcome) -> Self {{ match value {{ {bindings} :: Outcome :: Accepted => Self :: Accepted , {bindings} :: Outcome :: Refused (item) => Self :: Refused {{ reason : {into} (item . reason) , severity : {into} (item . severity) }} , {bindings} :: Outcome :: Deferred (item) => Self :: Deferred ({into} (item)) , }} }} }}"
        ),
        // The conversions of the record holding it, field by field.
        format!(
            "impl :: core :: convert :: From < Decision > for {bindings} :: Decision {{ fn from (value : Decision) -> Self {{ Self {{ reviewer : {into} (value . reviewer) , outcome : {into} (value . outcome) }} }} }}"
        ),
        format!(
            "impl :: core :: convert :: From < {bindings} :: Decision > for Decision {{ fn from (value : {bindings} :: Decision) -> Self {{ Self {{ reviewer : {into} (value . reviewer) , outcome : {into} (value . outcome) }} }} }}"
        ),
        // The bridges spell the bindings' types and convert where the author's types are.
        format!("fn decide (reviewer : String , vote : {bridge} :: Vote) -> {bridge} :: Decision {{ {into} (Reviews :: decide (reviewer , {into} (vote))) }}"),
        format!(
            "fn outcomes (decisions : Vec < {bridge} :: Decision >) -> Vec < {bridge} :: Outcome > {{ Reviews :: outcomes (decisions . into_iter () . map (| item | {into} (item)) . collect ()) . into_iter () . map (| item | {into} (item)) . collect () }}"
        ),
        format!(
            "fn worst (outcomes : Vec < {bridge} :: Outcome > , fallback : Option < {bridge} :: Outcome >) -> Result < {bridge} :: Outcome , String > {{ match Reviews :: worst (outcomes . into_iter () . map (| item | {into} (item)) . collect () , fallback . map (| item | {into} (item))) {{ :: core :: result :: Result :: Ok (item) => :: core :: result :: Result :: Ok ({into} (item)) , :: core :: result :: Result :: Err (item) => :: core :: result :: Result :: Err ({into} (item)) , }} }}"
        ),
    ] {
        assert!(generated.contains(&expected), "{expected}\n{generated}");
    }
    assert!(
        !generated.contains(&format!("pub use {bindings}")),
        "{generated}"
    );
    assert!(
        !generated.contains("additional_type_attributes"),
        "{generated}"
    );
}

/// A type the macro converts goes back to its own module, where its fields are visible, with its
/// conversions, which name the bindings from there; a function of another module names it through
/// the module. It keeps the author's derives and gets none from the macro, a state or a type a
/// state reaches neither, whose serde derives are the author's. A type that
/// stays the author's keeps the names the bindings would spell otherwise: the conversions use both.
#[test]
fn a_converted_type_is_converted_in_its_own_module() {
    let module = expanded(
        "example:review@1.0.0",
        "mod review {
            pub mod verdicts {
                /// What a reviewer decided.
                pub enum Outcome { Accepted, Refused { reason: String } }
                #[derive(Debug, Clone, PartialEq)]
                pub enum Mood { Calm, Upset { since: u64, HTTPCode: u16 } }
            }
            pub struct Report { pub mood: verdicts::Mood }
            pub mod reviews {
                use super::{Report, verdicts};
                /// The last decision, kept by the kernel.
                #[state]
                pub struct Last { pub outcome: Option<verdicts::Outcome>, pub count: u32 }
                #[service]
                pub struct Reviews;
                impl Reviews {
                    pub fn decide(reason: Option<String>) -> verdicts::Outcome { todo!() }
                    pub fn latest() -> Last { todo!() }
                    pub fn moods() -> Report { todo!() }
                }
            }
        }",
    );
    let text = wit(&module);
    for expected in [
        "  record outcome-refused {\n    reason: string,\n  }\n  /// What a reviewer decided.\n  variant outcome {\n    accepted,\n    refused(outcome-refused),\n  }\n",
        "  record mood-upset {\n    since: u64,\n    http-code: u16,\n  }\n  variant mood {\n    calm,\n    upset(mood-upset),\n  }\n",
        "  /// The last decision, kept by the kernel.\n  record last {\n    outcome: option<outcome>,\n    count: u32,\n  }\n",
    ] {
        assert!(text.contains(expected), "{expected}\n{text}");
    }
    let generated = tokens(&module);
    let bindings = "super :: exports :: example :: review :: reviews";
    let into = ":: core :: convert :: Into :: into";
    for expected in [
        // Each type keeps the author's derives, and only those.
        "pub struct Last { pub outcome : Option < verdicts :: Outcome > , pub count : u32 }".to_owned(),
        "# [doc = \" What a reviewer decided.\"] pub enum Outcome { Accepted , Refused { reason : String } }".to_owned(),
        "# [derive (Debug , Clone , PartialEq)] pub enum Mood { Calm , Upset { since : u64 , HTTPCode : u16 } }".to_owned(),
        // The conversions sit in the sub-module and name the bindings from there, each side with
        // its own names.
        format!("impl :: core :: convert :: From < Outcome > for {bindings} :: Outcome {{ fn from (value : Outcome) -> Self {{ match value {{ Outcome :: Accepted => Self :: Accepted , Outcome :: Refused {{ reason }} => Self :: Refused ({bindings} :: OutcomeRefused {{ reason : {into} (reason) }}) , }} }} }}"),
        format!("Mood :: Upset {{ since , HTTPCode }} => Self :: Upset ({bindings} :: MoodUpset {{ since : {into} (since) , http_code : {into} (HTTPCode) }})"),
        format!("{bindings} :: Mood :: Upset (item) => Self :: Upset {{ since : {into} (item . since) , HTTPCode : {into} (item . http_code) }}"),
        format!("impl :: core :: convert :: From < Last > for super :: exports :: example :: review :: reviews :: Last {{ fn from (value : Last) -> Self {{ Self {{ outcome : value . outcome . map (| item | {into} (item)) , count : {into} (value . count) }} }} }}"),
        // The bridges name the sub-module's types as the bindings do.
        format!("fn decide (reason : Option < String >) -> super :: exports :: example :: review :: reviews :: Outcome {{ {into} (Reviews :: decide (reason)) }}"),
        format!("fn latest () -> super :: exports :: example :: review :: reviews :: Last {{ {into} (Reviews :: latest ()) }}"),
        format!("fn moods () -> super :: exports :: example :: review :: reviews :: Report {{ {into} (Reviews :: moods ()) }}"),
    ] {
        assert!(generated.contains(&expected), "{expected}\n{generated}");
    }
    assert!(
        generated.contains("pub mod verdicts { # [doc = \" What a reviewer decided.\"]"),
        "{generated}"
    );
    assert!(!generated.contains("pub use exports"), "{generated}");
    assert!(!generated.contains("# [derive (:: serde"), "{generated}");
}

/// What a type the macro converts cannot do is refused: a case with named fields but none of
/// them, and a type or a function whose WIT name is the record's; a case with two unnamed payloads
/// stays refused.
#[test]
fn what_a_converted_type_cannot_be_is_refused() {
    let module = |types: &str, methods: &str| {
        format!(
            "mod review {{
                pub mod reviews {{
                    {types}
                    #[service]
                    pub struct Reviews;
                    impl Reviews {{ {methods} }}
                }}
            }}"
        )
    };
    for (types, methods, message) in [
        (
            "pub enum Outcome { Accepted, Refused {} }".to_owned(),
            "pub fn decide() -> Outcome { todo!() }",
            "`Outcome::Refused {}` has no field: a case carries nothing, one unnamed payload or named fields, at least one, which enter the WIT as a record of their own",
        ),
        (
            "pub enum Outcome { Accepted, Refused(String, u32) }".to_owned(),
            "pub fn decide() -> Outcome { todo!() }",
            "`Outcome::Refused` carries 2 unnamed payloads: a case carries nothing, one unnamed payload or named fields, which enter the WIT as a record of their own",
        ),
        (
            "pub struct OutcomeRefused { pub code: u32 } pub enum Outcome { Accepted, Refused { reason: String } }".to_owned(),
            "pub fn code() -> OutcomeRefused { todo!() } pub fn decide() -> Outcome { todo!() }",
            "the type `OutcomeRefused` and the record of the case `Outcome::Refused` are both `outcome-refused` in the interface `reviews`, where types and functions share one namespace; rename one of them",
        ),
        (
            "pub enum Outcome { Accepted, Refused { reason: String } }".to_owned(),
            "pub fn decide() -> Outcome { todo!() } pub fn outcome_refused() -> u32 { 0 }",
            "the record of the case `Outcome::Refused` and `Reviews::outcome_refused` are both `outcome-refused` in the interface `reviews`",
        ),
    ] {
        let error = refused("example:review@1.0.0", &module(&types, methods));
        assert!(error.contains(message), "{types} {methods}: {error}");
    }
}

/// A type the macro converts carries the resources it holds: its conversions wrap each into the
/// bindings' handle type and take it back, inside the record of a case with named fields too, and
/// a bridge spells a resource beside such a type with the handle type. A derived hook's input
/// reaching such a type converts the author's type to and from both copies of the bindings: its
/// export takes the export's copy, as a service's bridge does, and `run` converts to and from the
/// import's, which no conversion between the two copies replaces. Natively, the record of a case
/// holding a resource stays component-only.
#[test]
fn a_converted_type_carries_its_resources_and_reaches_a_derived_hook() {
    let draft = "#[wit_resource] pub struct Draft; impl Draft { #[constructor] pub fn new() -> Self { Draft } }";
    let module = expanded(
        "example:review@1.0.0",
        &format!(
            "mod review {{
                pub enum Outcome {{ Accepted, Opened {{ draft: Draft }} }}
                pub enum Verdict {{ Accepted, Refused {{ reason: String }} }}
                pub struct Decision {{ pub verdict: Verdict }}
                use self::reviews::Draft;
                pub mod reviews {{
                    use super::{{Decision, Outcome, Verdict}};
                    {draft}
                    #[service]
                    pub struct Reviews;
                    impl Reviews {{
                        pub fn open() -> Outcome {{ todo!() }}
                        pub fn reopen(outcome: Outcome) -> Result<Draft, Verdict> {{ todo!() }}
                        pub fn pair(draft: (Draft, Decision)) -> u32 {{ 0 }}
                    }}
                }}
                #[hook(composition = waterfall, input = Decision)]
                pub struct Vetting;
            }}"
        ),
    );
    let generated = tokens(&module);
    let reviews = "exports :: example :: review :: reviews";
    let bridge = "super :: exports :: example :: review :: reviews";
    let export = "exports :: example :: review :: vetting";
    let import = "self :: example :: review :: vetting";
    let into = ":: core :: convert :: Into :: into";
    for expected in [
        format!(
            "Outcome :: Opened {{ draft }} => Self :: Opened ({reviews} :: OutcomeOpened {{ draft : {reviews} :: Draft :: new (draft) }})"
        ),
        format!(
            "{reviews} :: Outcome :: Opened (item) => Self :: Opened {{ draft : item . draft . into_inner () }}"
        ),
        format!("fn open () -> {bridge} :: Outcome {{ {into} (Reviews :: open ()) }}"),
        format!(
            "fn reopen (outcome : {bridge} :: Outcome) -> Result < {bridge} :: Draft , {bridge} :: Verdict > {{ match Reviews :: reopen ({into} (outcome)) {{ :: core :: result :: Result :: Ok (item) => :: core :: result :: Result :: Ok ({bridge} :: Draft :: new (item)) , :: core :: result :: Result :: Err (item) => :: core :: result :: Result :: Err ({into} (item)) , }} }}"
        ),
        format!(
            "fn pair (draft : ({bridge} :: Draft , {bridge} :: Decision ,)) -> u32 {{ Reviews :: pair ({{ let (item0 , item1 ,) = draft ; (item0 . into_inner () , {into} (item1) ,) }}) }}"
        ),
        // Both copies of the hook's types convert to and from the author's.
        format!("impl :: core :: convert :: From < Verdict > for {export} :: Verdict {{"),
        format!(
            "impl :: core :: convert :: From < Verdict > for {import} :: Verdict {{ fn from (value : Verdict) -> Self {{ match value {{ Verdict :: Accepted => Self :: Accepted , Verdict :: Refused {{ reason }} => Self :: Refused ({import} :: VerdictRefused {{ reason : {into} (reason) }}) , }} }} }}"
        ),
        format!(
            "impl :: core :: convert :: From < {import} :: Decision > for Decision {{ fn from (value : {import} :: Decision) -> Self {{ Self {{ verdict : {into} (value . verdict) }} }} }}"
        ),
        format!("fn apply (_input : {export} :: Decision) -> {export} :: Decision {{"),
        format!("let input : {import} :: Decision = {into} (input) ;"),
        format!("let answer = {import} :: apply (& input) ; {into} (answer)"),
    ] {
        assert!(generated.contains(&expected), "{expected}\n{generated}");
    }
    assert!(
        !generated.contains(&format!(
            "From < {export} :: Decision > for {import} :: Decision"
        )),
        "{generated}"
    );
    let native = expanded(
        "example:review@1.0.0",
        &format!(
            "mod review {{
                pub enum Outcome {{ Accepted, Opened {{ draft: Draft }} }}
                use self::reviews::Draft;
                pub mod reviews {{
                    use super::Outcome;
                    {draft}
                    #[service]
                    pub struct Reviews;
                    impl Reviews {{ pub fn open() -> Outcome {{ todo!() }} }}
                }}
            }}"
        ),
    );
    let native = tokens(&native);
    assert!(
        native.contains("a record or a variant holding a resource is component-only"),
        "{native}"
    );
}

const WALK: &str = "mod walk {
    /// A point on a grid.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, core::default::Default)]
    pub struct Point { pub x: i32, pub y: i32 }
    /// A note left on the way.
    #[derive(Clone, ::std::hash::Hash, std::fmt::Debug)]
    pub struct Note { pub text: String, pub at: Point }
    /// Where a walker faces.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
    pub enum Heading { #[default] North, East }
    /// One move of a walk.
    #[derive(Clone, PartialEq, Eq, Hash)]
    pub enum Move { Step(Heading), Jump(Point), Rest }
    /// The notes of a walk; it derives nothing.
    pub struct Trace { pub notes: Vec<Note> }
    pub mod walker {
        use super::{Move, Point, Trace};
        #[service]
        pub struct Walker;
        impl Walker {
            pub fn walk(moves: Vec<Move>) -> Point { todo!() }
            pub fn last_trace() -> Trace { todo!() }
        }
    }
}";

/// A type that enters the WIT stays the author's, with its derives as written, in any spelling: the
/// bindings' type, internal to the generated code, takes none of them, so the module hands the
/// bindings no type or member attribute, and the author's `#[default]` stays on its case.
#[test]
fn a_type_that_enters_the_wit_keeps_its_derives() {
    let module = expanded("example:walk@1.0.0", WALK);
    let generated = tokens(&module);
    for expected in [
        "# [doc = \" A point on a grid.\"] # [derive (Debug , Clone , Copy , PartialEq , Eq , Hash , core :: default :: Default)] pub struct Point { pub x : i32 , pub y : i32 }",
        "# [doc = \" A note left on the way.\"] # [derive (Clone , :: std :: hash :: Hash , std :: fmt :: Debug)] pub struct Note { pub text : String , pub at : Point }",
        "# [doc = \" Where a walker faces.\"] # [derive (Debug , Clone , Copy , PartialEq , Eq , PartialOrd , Ord , Hash , Default)] pub enum Heading { # [default] North , East }",
        "# [doc = \" One move of a walk.\"] # [derive (Clone , PartialEq , Eq , Hash)] pub enum Move { Step (Heading) , Jump (Point) , Rest }",
        "# [doc = \" The notes of a walk; it derives nothing.\"] pub struct Trace { pub notes : Vec < Note > }",
    ] {
        assert!(generated.contains(expected), "{expected}\n{generated}");
    }
    for unexpected in [
        "additional_type_attributes",
        "additional_member_attributes",
        "pub use exports",
    ] {
        assert!(!generated.contains(unexpected), "{unexpected}\n{generated}");
    }
}

/// The helper attributes a type's derives read, on the type and on its members, a
/// `#[cfg_attr(..)]` around them and an enum's explicit discriminants are the author's as well: the
/// type keeps them as written, and the bindings' type takes none of them.
#[test]
fn a_type_that_enters_the_wit_keeps_its_attributes() {
    let module = expanded(
        "example:walk@1.0.0",
        "mod walk {
            #[derive(Clone, serde::Serialize, serde::Deserialize)]
            #[serde(rename_all = \"camelCase\")]
            pub struct Step {
                #[serde(default)]
                pub step_length: u32,
                #[cfg_attr(test, serde(skip))]
                pub note: String,
            }
            #[derive(Clone, Copy)]
            #[repr(u8)]
            pub enum Heading { North = 1, East = 2 }
            pub mod walker {
                use super::{Heading, Step};
                #[service]
                pub struct Walker;
                impl Walker {
                    pub fn walk(step: Step, heading: Heading) -> Step { todo!() }
                }
            }
        }",
    );
    let generated = tokens(&module);
    for expected in [
        "# [derive (Clone , serde :: Serialize , serde :: Deserialize)] # [serde (rename_all = \"camelCase\")] pub struct Step { # [serde (default)] pub step_length : u32 , # [cfg_attr (test , serde (skip))] pub note : String , }",
        "# [derive (Clone , Copy)] # [repr (u8)] pub enum Heading { North = 1 , East = 2 }",
    ] {
        assert!(generated.contains(expected), "{expected}\n{generated}");
    }
    for unexpected in ["additional_type_attributes", "additional_member_attributes"] {
        assert!(!generated.contains(unexpected), "{unexpected}\n{generated}");
    }
}

/// The types a derived hook reaches are defined in its interface, which the world imports and
/// exports: the bindings generate each twice, and the author's type, with its derives as written,
/// converts to and from both.
#[test]
fn a_derived_hook_input_keeps_its_derives() {
    let module = expanded(
        "example:gate@1.0.0",
        &GATE.replace(
            "    /// One admission.",
            "    /// One admission.\n    #[derive(Debug, Clone, PartialEq, Eq, Hash)]",
        ),
    );
    let generated = tokens(&module);
    for expected in [
        "# [doc = \" One admission.\"] # [derive (Debug , Clone , PartialEq , Eq , Hash)] pub struct Admission { pub value : i32 , pub blocked : bool }",
        "impl :: core :: convert :: From < Admission > for exports :: example :: gate :: guard :: Admission",
        "impl :: core :: convert :: From < Admission > for self :: example :: gate :: guard :: Admission",
    ] {
        assert!(generated.contains(expected), "{expected}\n{generated}");
    }
    assert!(
        !generated.contains("additional_type_attributes"),
        "{generated}"
    );
}

/// The bindings implement `Debug` for every type they generate, `Clone` and `Copy` as far as its
/// contents allow, the comparisons for an enum, and `Display` and `Error` for the error of a
/// function's result, and they derive `serde`'s traits on it in an Orb with a state; but a record,
/// an enum or a variant of the module stays the author's, so an impl the Orb's modules write for
/// it, of any of those traits, in any module, under `#[cfg(..)]` too, is the author's own, which
/// nothing implements twice: the error of a function's result may implement `Display` by hand.
#[test]
fn a_hand_impl_for_a_type_of_the_module_is_the_authors() {
    let module = |items: &str, owned: &str| {
        format!(
            "mod walk {{
                use std::fmt;
                pub struct Point {{ pub x: i32 }}
                pub struct Lease {{ pub pen: Pen }}
                pub enum Fault {{ Lost, Stuck }}
                pub enum Heading {{ North, East }}
                pub struct Access {{ pub read: bool }}
                {items}
                use self::walker::Pen;
                pub mod walker {{
                    use super::{{Access, Fault, Heading, Lease, Point}};
                    {owned}
                    #[wit_resource]
                    pub struct Pen {{ pub ink: u32 }}
                    impl Pen {{ pub fn ink(&self) -> u32 {{ self.ink }} }}
                    #[service]
                    pub struct Walker;
                    impl Walker {{
                        pub fn walk(access: Access, heading: Heading) -> Result<Point, Fault> {{ todo!() }}
                        pub fn lend() -> Lease {{ todo!() }}
                    }}
                }}
            }}"
        )
    };
    let fmt = "fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { todo!() }";
    let serialize = "fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> { todo!() }";
    let state = "#[state] pub struct Count { pub steps: u32 }";
    let display = format!("impl fmt::Display for Fault {{ {fmt} }}");
    let generated = tokens(&expanded("example:walk@1.0.0", &module(&display, "")));
    let bindings = "super :: exports :: example :: walk :: walker";
    for expected in [
        "impl fmt :: Display for Fault { fn fmt (& self , f : & mut fmt :: Formatter < '_ >) -> fmt :: Result { todo ! () } }".to_owned(),
        format!("fn walk (access : {bindings} :: Access , heading : {bindings} :: Heading) -> Result < {bindings} :: Point , {bindings} :: Fault >"),
    ] {
        assert!(generated.contains(&expected), "{expected}\n{generated}");
    }
    for items in [
        String::new(),
        display,
        "impl std::error::Error for Fault {}".to_owned(),
        format!("use core::fmt::Debug; impl Debug for Point {{ {fmt} }}"),
        "impl Clone for Point { fn clone(&self) -> Self { todo!() } }".to_owned(),
        "impl PartialEq<Heading> for Heading { fn eq(&self, other: &Heading) -> bool { todo!() } }".to_owned(),
        "pub mod ops { use super::Point; impl core::fmt::Debug for Point { fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { todo!() } } }".to_owned(),
        "#[cfg(test)]
        mod tests {
            use super::*;
            impl PartialEq for Heading { fn eq(&self, other: &Self) -> bool { todo!() } }
        }".to_owned(),
        "impl PartialEq<Self> for Heading { fn eq(&self, other: &Self) -> bool { todo!() } }".to_owned(),
        "impl<T> PartialEq<T> for Heading { fn eq(&self, other: &T) -> bool { todo!() } }".to_owned(),
        format!("impl fmt::Display for Point {{ {fmt} }}"),
        "impl PartialEq for Point { fn eq(&self, other: &Self) -> bool { todo!() } }".to_owned(),
        "impl core::cmp::PartialEq<u8> for Heading { fn eq(&self, other: &u8) -> bool { todo!() } }".to_owned(),
        "impl PartialOrd<u8> for Heading { fn partial_cmp(&self, other: &u8) -> Option<core::cmp::Ordering> { todo!() } }
        impl PartialEq<u8> for Heading { fn eq(&self, other: &u8) -> bool { todo!() } }".to_owned(),
        "impl Clone for Lease { fn clone(&self) -> Self { todo!() } }".to_owned(),
        format!("impl serde::Serialize for Point {{ {serialize} }}"),
        "impl crate::walk::Display for Fault {} pub trait Display {}".to_owned(),
        format!("use pretty::*; impl Display for Fault {{ {fmt} }}"),
        "pub trait Clone { fn dup(&self) -> u32; } impl Clone for Point { fn dup(&self) -> u32 { 0 } }".to_owned(),
        "pub trait Ord { fn rank(&self) -> u32; } impl Ord for Heading { fn rank(&self) -> u32 { 0 } }".to_owned(),
        "pub mod traits { pub trait PartialEq { fn same(&self) -> bool; } }
        use traits::*;
        impl PartialEq for Heading { fn same(&self) -> bool { true } }".to_owned(),
        "pub mod ops { use crate::geometry::*; impl core::fmt::Debug for Point { fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { todo!() } } }".to_owned(),
        "pub mod legacy { pub struct Heading(pub u8); }
        impl PartialEq<legacy::Heading> for Heading { fn eq(&self, other: &legacy::Heading) -> bool { todo!() } }".to_owned(),
    ] {
        expanded("example:walk@1.0.0", &module(&items, ""));
    }
    for items in [
        format!("impl serde::Serialize for Point {{ {serialize} }}"),
        "impl rkyv::Serialize<u32> for Point {}".to_owned(),
        "pub trait Serialize { fn bytes(&self) -> u32; } impl Serialize for Point { fn bytes(&self) -> u32 { 0 } }".to_owned(),
    ] {
        expanded("example:walk@1.0.0", &module(&items, state));
    }
}

/// Two modules of one name, which `#[cfg(..)]`s select, are two modules: the macro reads the
/// impls and the attributes of each, and puts a type it reads back in the type's own: a sub-module
/// of the second, beside a state kept out of the WIT or a type that enters it, and a type kept out of
/// the WIT in either stay where they are written.
#[test]
fn modules_of_one_name_under_cfg_are_each_read_as_their_own() {
    let ledger = |items: &str| {
        format!(
            "mod ledger {{
                {items}
                pub mod pinned {{
                    #[state]
                    pub struct Balance {{ pub total: i64 }}
                    #[service]
                    pub struct Pinned;
                    impl Pinned {{ pub fn add(amount: i64) -> i64 {{ amount }} }}
                }}
            }}"
        )
    };
    let office = |items: &str| {
        format!(
            "mod office {{
                pub struct Access {{ pub read: bool }}
                {items}
                pub mod guard {{
                    use super::Access;
                    #[service]
                    pub struct Guard;
                    impl Guard {{ pub fn check(access: Access) -> bool {{ access.read }} }}
                }}
            }}"
        )
    };
    let audit = "#[cfg(feature = \"audit\")] mod audit { pub struct Entry { pub at: u64 } }
        #[cfg(not(feature = \"audit\"))] mod audit { pub struct Entry { pub at: u32 } mod sink {} }";
    for module in [ledger(audit), office(audit)] {
        let kept = tokens(&expanded("example:ledger@1.0.0", &module));
        for written in [
            "# [cfg (feature = \"audit\")] mod audit { pub struct Entry { pub at : u64 } }",
            "# [cfg (not (feature = \"audit\"))] mod audit { pub struct Entry { pub at : u32 } mod sink { } }",
        ] {
            assert!(kept.contains(written), "{written}\n{kept}");
        }
    }
}

/// State initialization uses the author's Default, while structural codecs need no Serde traits.
#[test]
fn a_states_default_and_serde_derives_are_the_authors() {
    let state = |attributes: &str, extra: &str, returned: &str| {
        format!(
            "mod ledger {{
                pub mod pinned {{
                    {attributes}
                    {extra}
                    #[state]
                    pub struct Balance {{ pub total: i64 }}
                    #[service]
                    pub struct Pinned;
                    impl Pinned {{ pub fn add(amount: i64) -> {returned} {{ todo!() }} }}
                }}
            }}"
        )
    };
    let written = "impl :: core :: default :: Default for";
    for attributes in [
        "#[derive(Default, serde::Serialize, serde::Deserialize)]",
        "",
    ] {
        for returned in ["i64", "Balance"] {
            let generated = tokens(&expanded(
                "example:ledger@1.0.0",
                &state(attributes, "", returned),
            ));
            assert!(generated.contains("WitState for Balance"), "{generated}");
            assert!(!generated.contains(written), "{generated}");
            assert!(!generated.contains("# [derive (:: serde"), "{generated}");
        }
    }
    let by_hand = "impl Default for Balance { fn default() -> Self { Balance { total: 100 } } }";
    for extra in [
        by_hand.to_owned(),
        format!("#[cfg(feature = \"seeded\")] {by_hand}"),
        format!("#[cfg(feature = \"seeded\")] {by_hand} #[cfg(test)] {by_hand}"),
    ] {
        for returned in ["i64", "Balance"] {
            let generated = tokens(&expanded(
                "example:ledger@1.0.0",
                &state("", &extra, returned),
            ));
            assert!(!generated.contains(written), "{extra}\n{generated}");
        }
    }
    // A state that enters the WIT stays the author's struct, with its derive as written.
    for (attributes, kept_as) in [
        ("#[derive(Default)]", "# [derive (Default)]"),
        (
            "#[derive(core::default::Default)]",
            "# [derive (core :: default :: Default)]",
        ),
        (
            "#[derive(::std::default::Default)]",
            "# [derive (:: std :: default :: Default)]",
        ),
        (
            "#[derive(smart_default::SmartDefault)]",
            "# [derive (smart_default :: SmartDefault)]",
        ),
        (
            "#[derive(derivative::Derivative)] #[derivative(Default(bound = \"\"))]",
            "# [derive (derivative :: Derivative)] # [derivative (Default (bound = \"\"))]",
        ),
    ] {
        let entered = tokens(&expanded(
            "example:ledger@1.0.0",
            &state(attributes, "", "Balance"),
        ));
        assert!(
            entered.contains(&format!(
                "{kept_as} pub struct Balance {{ pub total : i64 }}"
            )),
            "{entered}"
        );
        assert!(entered.contains("WitState for Balance"), "{entered}");
        for unexpected in [written, "pub use exports"] {
            assert!(!entered.contains(unexpected), "{unexpected}\n{entered}");
        }
    }
    // Independent scoped states can retain the same author identifier.
    let module = expanded("example:ledger@1.0.0", LEDGER);
    let generated = tokens(&module);
    assert_eq!(
        generated.matches("WitState for Balance").count(),
        2,
        "{generated}"
    );
    let text = wit(&module);
    assert!(text.contains("interface state-pinned"), "{text}");
    assert!(text.contains("interface state-passing"), "{text}");
    assert!(!generated.contains(written), "{generated}");
}

const GATE: &str = "mod gate {
    /// Each contributor may change the admission or block it.
    #[hook(composition = waterfall, input = Admission)]
    pub struct Guard;
    /// One admission.
    pub struct Admission { pub value: i32, pub blocked: bool }
    pub mod admissions {
        use super::{Admission, Guard};
        #[service]
        pub struct Admissions;
        impl Admissions {
            pub async fn admit(value: i32) -> Admission { Guard::run(Admission { value, blocked: false }).await }
        }
    }
}";

/// A hook declared from `input = Type` is an interface of the package, derived from the struct:
/// its types are defined there and borrowed by the services, the world imports and exports it,
/// the manifest declares it, and `run` speaks the module's own types through generated
/// conversions to the import side of the bindings, as the services' bridges do to the export side.
#[test]
fn a_declared_hook_is_derived_from_its_input() {
    let module = expanded("example:gate@1.0.0", GATE);
    assert_eq!(
        wit(&module),
        "package example:gate@1.0.0;\n\n/// Each contributor may change the admission or block it.\ninterface guard {\n  /// One admission.\n  record admission {\n    value: s32,\n    blocked: bool,\n  }\n  apply: func(input: admission) -> admission;\n}\n\ninterface admissions {\n  use guard.{admission};\n  admit: async func(value: s32) -> admission;\n}\n\nworld gate {\n  import tembra:guest/context@1.0.0;\n  import guard;\n  export guard;\n  export admissions;\n}\n"
    );
    assert_eq!(
        manifest(&module).as_deref(),
        Some(
            r#"{"contributes":{},"declares":{"example:gate/guard@1.0.0":"waterfall"},"services":{}}"#
        )
    );
    let generated = tokens(&module);
    for expected in [
        "pub struct Admission { pub value : i32 , pub blocked : bool }",
        "pub async fn run (input : Admission) -> :: core :: result :: Result < Admission , :: tembra :: ContextError >",
        "let input : self :: example :: gate :: guard :: Admission = :: core :: convert :: Into :: into (input) ;",
        "let answer = self :: example :: gate :: guard :: apply (input) ;",
        "impl :: core :: convert :: From < Admission > for exports :: example :: gate :: guard :: Admission",
        "impl :: core :: convert :: From < exports :: example :: gate :: guard :: Admission > for Admission",
        "impl :: core :: convert :: From < Admission > for self :: example :: gate :: guard :: Admission",
        "impl :: core :: convert :: From < self :: example :: gate :: guard :: Admission > for Admission",
        "Self { value : :: core :: convert :: Into :: into (value . value) , blocked : :: core :: convert :: Into :: into (value . blocked) }",
        "fn apply (_input : exports :: example :: gate :: guard :: Admission) -> exports :: example :: gate :: guard :: Admission",
        "async fn admit (value : i32) -> super :: exports :: example :: gate :: admissions :: Admission { :: core :: convert :: Into :: into (Admissions :: admit (value) . await) }",
    ] {
        assert!(generated.contains(expected), "{expected}\n{generated}");
    }
    for unexpected in [
        "pub use self :: example :: gate :: guard ;",
        "pub use exports :: example :: gate :: guard :: {",
    ] {
        assert!(!generated.contains(unexpected), "{unexpected}\n{generated}");
    }
}

/// A derived hook's input resolves as a signature's name does: through a renaming `use`, a
/// path-only alias and a path into another module, the WIT and the import side of the bindings
/// name the type by its own name, and a list it holds crosses to the import by reference.
#[test]
fn a_derived_hooks_input_resolves_as_a_signatures_name() {
    for (uses, input) in [
        ("use super::model::Entry as Admission;", "Admission"),
        ("pub type Admission = super::model::Entry;", "Admission"),
        ("", "super::model::Entry"),
    ] {
        let module = expanded(
            "example:gate@1.0.0",
            &format!(
                "mod gate {{
                    pub mod model {{ pub struct Entry {{ pub value: i32, pub notes: Vec<String> }} }}
                    pub mod hooks {{
                        {uses}
                        #[hook(composition = waterfall, input = {input})]
                        pub struct Guard;
                        pub mod admissions {{
                            #[service]
                            pub struct Admissions;
                            impl Admissions {{ pub fn count() -> u32 {{ 0 }} }}
                        }}
                    }}
                }}"
            ),
        );
        let text = resolved(&module);
        for expected in [
            "  record entry {\n    value: s32,\n    notes: list<string>,\n  }\n",
            "  apply: func(input: entry) -> entry;\n",
        ] {
            assert!(text.contains(expected), "{uses}\n{expected}\n{text}");
        }
        let generated = tokens(&module);
        for expected in [
            "let input : super :: example :: gate :: guard :: Entry = :: core :: convert :: Into :: into (input) ;",
            "let answer = super :: example :: gate :: guard :: apply (& input) ;",
        ] {
            assert!(
                generated.contains(expected),
                "{uses}\n{expected}\n{generated}"
            );
        }
    }
}

/// A state's fields and the module types they reach name their types through forms the macro
/// follows: a glob import or a `crate::` path is refused, while an explicit named import expands.
#[test]
fn a_state_names_its_types_through_forms_the_macro_follows() {
    let ledger = |uses: &str, field: &str| {
        format!(
            "mod ledger {{
                pub mod model {{ pub struct Entry {{ pub id: u32 }} }}
                pub mod pinned {{
                    {uses}
                    #[state]
                    #[derive(Default, serde::Serialize, serde::Deserialize)]
                    pub struct Balance {{ pub entries: {field} }}
                    #[service]
                    pub struct Pinned;
                    impl Pinned {{ pub fn count() -> u32 {{ 0 }} }}
                }}
            }}"
        )
    };
    for (uses, field, message) in [
        (
            "use super::model::*;",
            "Vec<Entry>",
            "`Entry` comes into this module through a glob import, which the macro does not follow for a contract type; import it by name, `use super::model::Entry;`",
        ),
        (
            "",
            "Vec<crate::ledger::model::Entry>",
            "`Entry` is named through `crate::`, which the macro cannot place in the Orb module",
        ),
    ] {
        let error = refused("example:ledger@1.0.0", &ledger(uses, field));
        assert!(error.contains(message), "{field}\n{error}");
    }
    expanded(
        "example:ledger@1.0.0",
        &ledger("use super::model::Entry;", "Vec<Entry>"),
    );
}

/// The composition shapes the callback: a series hook returns nothing, a bail hook an option.
#[test]
fn a_derived_hook_follows_its_composition() {
    let series = expanded(
        "example:gate@1.0.0",
        &GATE.replace("composition = waterfall", "composition = series"),
    );
    assert!(
        wit(&series).contains("  apply: func(input: admission);\n"),
        "{}",
        wit(&series)
    );
    assert!(
        tokens(&series).contains("pub async fn run (input : Admission) -> :: core :: result :: Result < () , :: tembra :: ContextError > {"),
        "{}",
        tokens(&series)
    );
    let bail = expanded(
        "example:gate@1.0.0",
        &GATE.replace("composition = waterfall", "composition = bail"),
    );
    assert!(
        wit(&bail).contains("  apply: func(input: admission) -> option<admission>;\n"),
        "{}",
        wit(&bail)
    );
    assert!(
        tokens(&bail).contains(
            "pub async fn run (input : Admission) -> :: core :: result :: Result < :: core :: option :: Option < Admission > , :: tembra :: ContextError >"
        ),
        "{}",
        tokens(&bail)
    );
    assert!(
        tokens(&bail).contains("answer . map (| item | :: core :: convert :: Into :: into (item))"),
        "{}",
        tokens(&bail)
    );
}

/// A scalar input needs no record and no conversion; a list crosses to the import by reference;
/// the shapes a hook reaches, through lists, options and variants, get conversions each, to and
/// from each side of the bindings.
#[test]
fn a_derived_hook_converts_what_its_input_reaches() {
    let scalar = expanded(
        "example:gate@1.0.0",
        &GATE
            .replace("input = Admission", "input = i32")
            .replace(
                "pub async fn admit(value: i32) -> Admission { Guard::run(Admission { value, blocked: false }).await }",
                "pub async fn admit(value: i32) -> i32 { Guard::run(value).await }",
            ),
    );
    assert!(
        wit(&scalar).contains("interface guard {\n  apply: func(input: s32) -> s32;\n}"),
        "{}",
        wit(&scalar)
    );
    assert!(!wit(&scalar).contains("use guard"), "{}", wit(&scalar));
    assert!(!tokens(&scalar).contains("convert :: From"));
    let list = expanded(
        "example:gate@1.0.0",
        &GATE.replace("input = Admission", "input = Vec<Admission>"),
    );
    assert!(
        wit(&list).contains("apply: func(input: list<admission>) -> list<admission>;"),
        "{}",
        wit(&list)
    );
    assert!(
        tokens(&list).contains("self :: example :: gate :: guard :: apply (& input)"),
        "{}",
        tokens(&list)
    );
    let nested = expanded(
        "example:gate@1.0.0",
        "mod gate {
            #[hook(composition = waterfall, input = Admission)]
            pub struct Guard;
            pub struct Admission { pub tags: Vec<Tag>, pub note: Option<Note>, pub kind: Kind }
            pub enum Tag { Hot, Cold }
            pub enum Kind { Plain, Weighted(u32) }
            pub struct Note { pub text: String }
            pub mod admissions {
                #[service]
                pub struct Admissions;
                impl Admissions { pub fn count() -> u32 { 0 } }
            }
        }",
    );
    let text = wit(&nested);
    for expected in [
        "  record admission {\n",
        "  enum tag {\n",
        "  variant kind {\n",
        "  record note {\n",
    ] {
        assert!(text.contains(expected), "{expected}\n{text}");
    }
    assert!(
        text.contains("interface admissions {\n  count: func() -> u32;\n}"),
        "{text}"
    );
    let generated = tokens(&nested);
    for expected in [
        "From < Tag > for exports :: example :: gate :: guard :: Tag",
        "From < Tag > for self :: example :: gate :: guard :: Tag",
        "From < self :: example :: gate :: guard :: Note > for Note",
        "value . tags . into_iter () . map (| item | :: core :: convert :: Into :: into (item)) . collect ()",
        "value . note . map (| item | :: core :: convert :: Into :: into (item))",
        "Kind :: Weighted (item) => Self :: Weighted (:: core :: convert :: Into :: into (item))",
        "self :: example :: gate :: guard :: Kind :: Weighted (item) => Self :: Weighted (:: core :: convert :: Into :: into (item))",
        "Tag :: Hot => Self :: Hot",
        "self :: example :: gate :: guard :: Tag :: Hot => Self :: Hot",
    ] {
        assert!(generated.contains(expected), "{expected}\n{generated}");
    }
}

/// A declaration names an existing interface or derives one, never both or neither; its input is a
/// type of the module or a scalar, string or list; its name is free of the world's and the services'.
#[test]
fn a_derived_hook_is_refused_when_ill_formed() {
    let error = refused(
        "example:gate@1.0.0",
        &GATE.replace(
            "#[hook(composition = waterfall, input = Admission)]",
            "#[hook(\"example:admission/guard@1.0.0\", composition = waterfall, input = Admission)]",
        ),
    );
    assert!(error.contains("not both"), "{error}");
    let error = refused(
        "example:gate@1.0.0",
        &GATE.replace(", input = Admission", ""),
    );
    assert!(
        error.contains("names an existing interface or its input type"),
        "{error}"
    );
    let error = refused(
        "example:gate@1.0.0",
        &GATE.replace("input = Admission", "input = Missing"),
    );
    assert!(
        error.contains("is not a struct or enum of this module"),
        "{error}"
    );
    let error = refused(
        "example:gate@1.0.0",
        &GATE.replace("input = Admission", "input = Option<Admission>"),
    );
    assert!(error.contains("a hook's input is a record"), "{error}");
    let error = refused(
        "example:gate@1.0.0",
        &GATE.replace("pub struct Guard;", "pub struct Gate;"),
    );
    assert!(error.contains("also the name of the world"), "{error}");
    let error = refused(
        "example:gate@1.0.0",
        &GATE.replace("pub struct Guard;", "pub struct Admissions;"),
    );
    assert!(
        error.contains("names both a hook and the service"),
        "{error}"
    );
    let error = refused(
        "example:gate@1.0.0",
        &GATE.replace("pub struct Guard;", "pub struct Guard { pub n: u32 }"),
    );
    assert!(
        error.contains("a hook declaration is a unit struct"),
        "{error}"
    );
}

const ADMISSION_WIT: &str = "package example:admission@1.0.0;
interface guard {
  record admission { value: s32, blocked: bool }
  apply: func(input: admission) -> admission;
}
";

const SHARED_GATE: &str = "mod gate {
    #[hook(\"example:admission/guard@1.0.0\", composition = waterfall)]
    pub struct Guard;
    pub mod admissions {
        use super::{Guard, guard};
        #[service]
        pub struct Admissions;
        impl Admissions {
            pub async fn admit(value: i32) -> i32 { Guard::run(guard::Admission { value, blocked: false }).await.value }
        }
    }
}";

/// A hook declared from a consumed package keeps that package's types: the world imports and
/// exports the identity, the export module is re-exported under the interface's name and `run`
/// takes its types, which the bindings of the hook's import, generated apart, name too; the
/// composition must fit the callback.
#[test]
fn a_declared_hook_may_name_a_consumed_interface() {
    let dir = consumed("admission", ADMISSION_WIT);
    let module = orb_with(options("example:gate@1.0.0", Some(&dir)), SHARED_GATE)
        .unwrap_or_else(|error| panic!("{error}"));
    assert!(
        wit(&module).contains(
            "world gate {\n  import tembra:guest/context@1.0.0;\n  import example:admission/guard@1.0.0;\n  export example:admission/guard@1.0.0;\n  export admissions;\n}"
        ),
        "{}",
        wit(&module)
    );
    let generated = tokens(&module);
    assert!(
        generated.contains("pub use exports :: example :: admission :: guard ;"),
        "{generated}"
    );
    assert!(
        generated.contains("pub async fn run (input : exports :: example :: admission :: guard :: Admission) -> :: core :: result :: Result < exports :: example :: admission :: guard :: Admission , :: tembra :: ContextError >"),
        "{generated}"
    );
    for expected in [
        "with : { \"example:admission/guard@1.0.0\" : self :: exports :: example :: admission :: guard } ,",
        "mod __tembra_declared {",
        "world tembra-declared-hooks {\\n  import example:admission/guard@1.0.0;\\n}",
        "with : { \"example:admission/guard@1.0.0/admission\" : super :: super :: super :: super :: exports :: example :: admission :: guard :: Admission } ,",
    ] {
        assert!(generated.contains(expected), "{expected}\n{generated}");
    }
    let error = refused_with(
        options("example:gate@1.0.0", Some(&dir)),
        &SHARED_GATE.replace("composition = waterfall", "composition = series"),
    );
    assert!(
        error.contains("example:admission/guard@1.0.0: series callbacks must return no value"),
        "{error}"
    );
    let error = refused("example:gate@1.0.0", SHARED_GATE);
    assert!(error.contains("hooks need wit ="), "{error}");
}

/// The world of the hooks' imports takes a name that no interface or world of the Orb's package
/// holds: an Orb module `tembra_declared_hooks`, whose world has the name, and a service whose
/// interface has the next one lengthen it twice.
#[test]
fn the_world_of_a_declared_hooks_import_takes_a_free_name() {
    let dir = consumed("admission-names", ADMISSION_WIT);
    let source = SHARED_GATE
        .replace("mod gate {", "mod tembra_declared_hooks {")
        .replace("Admissions", "TembraDeclaredHooksX");
    let module = orb_with(options("example:gate@1.0.0", Some(&dir)), &source)
        .unwrap_or_else(|error| panic!("{error}"));
    let text = wit(&module);
    for taken in [
        "world tembra-declared-hooks {",
        "interface tembra-declared-hooks-x {",
    ] {
        assert!(text.contains(taken), "{taken}\n{text}");
    }
    let generated = tokens(&module);
    for expected in [
        "world tembra-declared-hooks-x-x {\\n  import example:admission/guard@1.0.0;\\n}",
        "world : \"tembra-declared-hooks-x-x\"",
    ] {
        assert!(generated.contains(expected), "{expected}\n{generated}");
    }
}

/// `run` hands the hook's import its input the way the bindings take it: by reference for a
/// string, a list, or a record or variant that holds one anywhere, by value otherwise; for a hook
/// derived from the module and for one named from a consumed package alike.
#[test]
fn run_borrows_an_input_that_holds_a_string_or_a_list() {
    let derived = |types: &str| {
        tokens(&expanded(
            "example:gate@1.0.0",
            &GATE.replace(
                "pub struct Admission { pub value: i32, pub blocked: bool }",
                types,
            ),
        ))
    };
    let borrowed = "self :: example :: gate :: guard :: apply (& input)";
    let owned = "self :: example :: gate :: guard :: apply (input)";
    for (types, by_reference) in [
        (
            "pub struct Admission { pub value: i32, pub blocked: bool }",
            false,
        ),
        (
            "pub struct Admission { pub value: i32, pub blocked: bool, pub note: String }",
            true,
        ),
        (
            "pub struct Admission { pub value: i32, pub blocked: bool, pub detail: Option<Detail> }
            pub struct Detail { pub tags: Vec<u32> }",
            true,
        ),
        (
            "pub struct Admission { pub value: i32, pub blocked: bool, pub kind: Kind }
            pub enum Kind { Plain, Named(String) }",
            true,
        ),
    ] {
        let generated = derived(types);
        let expected = if by_reference { borrowed } else { owned };
        assert!(generated.contains(expected), "{types}\n{generated}");
    }
    let consumed_run = |name: &str, record: &str| {
        let dir = consumed(
            name,
            &ADMISSION_WIT.replace("record admission { value: s32, blocked: bool }", record),
        );
        tokens(
            &orb_with(options("example:gate@1.0.0", Some(&dir)), SHARED_GATE)
                .unwrap_or_else(|error| panic!("{error}")),
        )
    };
    let plain = consumed_run("plain", "record admission { value: s32, blocked: bool }");
    assert!(
        plain.contains(":: core :: result :: Result :: Ok (__tembra_declared :: example :: admission :: guard :: apply (input))"),
        "{plain}"
    );
    let noted = consumed_run(
        "noted",
        "record admission { value: s32, blocked: bool, notes: list<string> }",
    );
    assert!(
        noted.contains(":: core :: result :: Result :: Ok (__tembra_declared :: example :: admission :: guard :: apply (& input))"),
        "{noted}"
    );
}

/// An input that is an option, a result or a tuple over strings, lists or records holding one is
/// lent piece by piece, as the bindings borrow it: a string as `&str`, a list as `&[T]`, a record
/// as `&T`, and the other parts copied; an input holding no string or list crosses by value.
#[test]
fn run_lends_the_parts_of_an_option_a_result_or_a_tuple() {
    let run = |name: &str, input: &str| {
        let dir = consumed(
            name,
            &format!(
                "package example:admission@1.0.0;
                interface guard {{
                  record note {{ text: string }}
                  apply: func(input: {input}) -> {input};
                }}"
            ),
        );
        let module = orb_with(
            options("example:gate@1.0.0", Some(&dir)),
            "mod gate {
                #[hook(\"example:admission/guard@1.0.0\", composition = waterfall)]
                pub struct Guard;
                pub mod admissions {
                    #[service]
                    pub struct Admissions;
                    impl Admissions { pub fn count() -> u32 { 0 } }
                }
            }",
        )
        .unwrap_or_else(|error| panic!("{input}: {error}"));
        let generated = tokens(&module);
        let call = "__tembra_declared :: example :: admission :: guard :: apply (";
        let start = generated.find(call).expect("the call") + call.len();
        generated[start..].to_owned()
    };
    let some = ":: core :: option :: Option :: Some";
    let none = ":: core :: option :: Option :: None";
    let ok = ":: core :: result :: Result :: Ok";
    let err = ":: core :: result :: Result :: Err";
    for (name, input, expected) in [
        (
            "lent-option",
            "option<string>",
            format!(
                "match & input {{ {some} (item) => {some} (item . as_str ()) , {none} => {none} , }})"
            ),
        ),
        (
            "lent-result",
            "result<list<u8>, string>",
            format!(
                "match & input {{ {ok} (item) => {ok} (item . as_slice ()) , {err} (item) => {err} (item . as_str ()) , }})"
            ),
        ),
        (
            "lent-tuple",
            "tuple<option<note>, u64, result<_, string>>",
            format!(
                "{{ let (item0 , item1 , item2 ,) = & input ; (match item0 {{ {some} (item) => {some} (item) , {none} => {none} , }} , :: core :: clone :: Clone :: clone (item1) , match item2 {{ {ok} (item) => {ok} (:: core :: clone :: Clone :: clone (item)) , {err} (item) => {err} (item . as_str ()) , }} ,) }})"
            ),
        ),
        ("lent-plain", "option<u32>", "input)".to_owned()),
    ] {
        let lent = run(name, input);
        assert!(lent.starts_with(&expected), "{input}: {expected}\n{lent}");
    }
}

/// A waterfall callback returns its input type, through aliases and anonymous types alike, as
/// tembra-contracts compares them for `cargo tembra build` and the kernel: `type out = admission`
/// returns an admission, `list<u32>` is one type wherever it is written; a record of another
/// shape is not the input type.
#[test]
fn a_waterfall_result_is_its_input_type_through_aliases() {
    let waterfall = |name: &str, callback: &str| {
        let dir = consumed(
            name,
            &ADMISSION_WIT.replace("  apply: func(input: admission) -> admission;", callback),
        );
        orb_with(options("example:gate@1.0.0", Some(&dir)), SHARED_GATE)
    };
    let module = waterfall(
        "aliased",
        "  type out = admission;\n  apply: func(input: admission) -> out;",
    )
    .unwrap_or_else(|error| panic!("{error}"));
    assert!(
        tokens(&module).contains("pub async fn run (input : exports :: example :: admission :: guard :: Admission) -> :: core :: result :: Result < exports :: example :: admission :: guard :: Out , :: tembra :: ContextError >"),
        "{}",
        tokens(&module)
    );
    for (name, callback) in [
        (
            "doubled",
            "  type entry = admission;\n  type out = entry;\n  apply: func(input: entry) -> out;",
        ),
        (
            "listed",
            "  type batch = list<admission>;\n  apply: func(input: list<admission>) -> batch;",
        ),
        (
            "optional",
            "  apply: func(input: option<tuple<admission, u32>>) -> option<tuple<admission, u32>>;",
        ),
    ] {
        let accepted = waterfall(name, callback);
        // The module's own `run` speaks the old input, so a compile error about it is expected;
        // the composition itself is accepted.
        if let Err(error) = accepted {
            assert!(
                !error.to_string().contains("waterfall input and result"),
                "{name}: {error}"
            );
        }
    }
    let error = waterfall(
        "unlike",
        "  record other { value: s32 }\n  apply: func(input: admission) -> other;",
    )
    .map(|_| ())
    .unwrap_err()
    .to_string();
    assert!(
        error.contains(
            "example:admission/guard@1.0.0: waterfall input and result must have the same WIT type"
        ),
        "{error}"
    );
}

/// A waterfall callback may return a record that holds the input's fields under another name, as
/// `cargo tembra build` accepts it: the types are compared by shape, so the macro writes the hook
/// without a refusal.
#[test]
fn a_waterfall_result_may_be_a_record_of_the_inputs_fields_under_another_name() {
    let dir = consumed(
        "renamed-result",
        &ADMISSION_WIT.replace(
            "  apply: func(input: admission) -> admission;",
            "  record verdict { value: s32, blocked: bool }\n  apply: func(input: admission) -> verdict;",
        ),
    );
    let module = orb_with(options("example:gate@1.0.0", Some(&dir)), SHARED_GATE)
        .unwrap_or_else(|error| panic!("{error}"));
    assert!(
        tokens(&module).contains("example :: admission :: guard"),
        "{}",
        tokens(&module)
    );
}

/// A `#[cfg_attr(.., derive(..))]` on a state outside the WIT is the author's, as written: the
/// macro expands it and keeps the attribute on the state.
#[test]
fn a_cfg_attr_derive_on_a_state_outside_the_wit_expands() {
    let module = expanded(
        "example:tally@1.0.0",
        "mod tally {
            pub mod counter {
                #[state]
                #[cfg_attr(test, derive(Default, serde::Serialize, serde::Deserialize))]
                pub struct Count { pub total: u32 }
                #[service]
                pub struct Counter;
                impl Counter {
                    pub fn add(by: u32) -> u32 { Count::update(|count| count.total += by).total }
                }
            }
        }",
    );
    let generated = tokens(&module);
    assert!(
        generated.contains(
            "# [cfg_attr (test , derive (Default , serde :: Serialize , serde :: Deserialize))] pub struct Count"
        ),
        "{generated}"
    );
}

const LEDGER: &str = "mod ledger {
    pub mod pinned {
        /// The balance of a pinned ledger object.
        #[state]
        pub struct Balance { pub total: i64 }
        /// A ledger pinned until the host closes.
        #[service(lifetime = host)]
        pub struct Pinned;
        impl Pinned {
            /// Add to the balance and return it.
            pub fn add(amount: i64) -> Balance { Balance::update(|balance| balance.total += amount) }
        }
    }
    pub mod passing {
        #[state]
        pub struct Balance { pub total: i64 }
        #[service]
        pub struct Passing;
        impl Passing {
            pub fn add(amount: i64) -> i64 { Balance::update(|balance| balance.total += amount).total }
        }
    }
}";

/// A sub-module groups a service with its state: the state belongs to its module's service, two
/// states of two modules may share a name in independent state schemas, a type's conversions are
/// generated where the author declared it, and the bridges in the service's module, naming the Orb
/// module through `super::`.
#[test]
fn sub_modules_group_a_service_with_its_state() {
    let module = expanded("example:ledger@1.0.0", LEDGER);
    let text = wit(&module);
    for expected in [
        "interface pinned",
        "record balance",
        "interface passing",
        "interface state-pinned",
        "interface state-passing",
        "import state-pinned;",
        "import state-passing;",
    ] {
        assert!(text.contains(expected), "{expected}\n{text}");
    }
    let role: serde_json::Value = serde_json::from_str(&manifest(&module).unwrap()).unwrap();
    assert_eq!(role["states"].as_object().unwrap().len(), 2);
    assert_eq!(
        role["states"]["example:ledger/pinned@1.0.0"]["binding"],
        "example:ledger/state-pinned@1.0.0"
    );
    assert_eq!(
        role["services"]["example:ledger/pinned@1.0.0"]["lifetime"],
        "host"
    );
    let generated = tokens(&module);
    for expected in [
        "impl :: core :: convert :: From < Balance > for super :: exports :: example :: ledger :: pinned :: Balance",
        "impl super :: exports :: example :: ledger :: pinned :: Guest for super :: __TembraExports { fn add (amount : i64) -> super :: exports :: example :: ledger :: pinned :: Balance { :: core :: convert :: Into :: into (Pinned :: add (amount)) } }",
        "impl super :: exports :: example :: ledger :: passing :: Guest for super :: __TembraExports { fn add (amount : i64) -> i64 { Passing :: add (amount) } }",
        "pub struct Balance { pub total : i64 }",
        "< pinned :: Balance as :: core :: default :: Default > :: default ()",
        "< passing :: Balance as :: core :: default :: Default > :: default ()",
    ] {
        assert!(generated.contains(expected), "{expected}\n{generated}");
    }
}

/// A service's module holds one service; a file module cannot be read; a name that enters the WIT
/// is one across the modules.
#[test]
fn sub_modules_are_refused_when_ill_formed() {
    let error = refused(
        "example:ledger@1.0.0",
        &LEDGER.replace(
            "        #[service]\n        pub struct Passing;",
            "        #[service]\n        pub struct Passing;\n        #[service]\n        pub struct Other;\n        impl Other { pub fn count() -> u32 { 0 } }",
        ),
    );
    assert!(
        error.contains(
            "`Other` shares the module `passing` with the service `Passing`: put each service in a module of its own"
        ),
        "{error}"
    );
    let error = refused(
        "example:ledger@1.0.0",
        &LEDGER.replace(
            "    pub mod passing {",
            "    mod elsewhere;\n    pub mod passing {",
        ),
    );
    assert!(error.contains("written inline"), "{error}");
    let error = refused(
        "example:ledger@1.0.0",
        &LEDGER.replace(
            "pub fn add(amount: i64) -> i64 { Balance::update(|balance| balance.total += amount).total }",
            "pub fn add(amount: i64) -> Balance { Balance::update(|balance| balance.total += amount) }",
        ),
    );
    assert!(
        error.contains("`Balance` is declared in `pinned` and in `passing`"),
        "{error}"
    );
}

/// The owner of a state or a WIT resource is the service of the nearest service's module at or
/// above it: a state and a resource in the service's module, or in a module below it, belong to
/// that service, whichever other services the Orb holds.
#[test]
fn the_owner_is_the_service_of_the_nearest_services_module() {
    let module = expanded(
        "example:ledger@1.0.0",
        "mod ledger {
            pub mod passing {
                pub mod books {
                    pub mod kept {
                        #[state]
                        #[derive(Default, serde::Serialize, serde::Deserialize)]
                        pub struct Balance { pub total: i64 }
                    }
                    #[wit_resource]
                    pub struct Receipt { pub total: i64 }
                    impl Receipt { pub fn total(&self) -> i64 { self.total } }
                }
                #[service]
                pub struct Passing;
                impl Passing {
                    pub fn add(amount: i64) -> books::Receipt {
                        let total = books::kept::Balance::update(|balance| balance.total += amount).total;
                        books::Receipt { total }
                    }
                }
            }
            pub mod pinned {
                #[service]
                pub struct Pinned;
                impl Pinned { pub fn count() -> u32 { 0 } }
            }
        }",
    );
    let text = wit(&module);
    for expected in [
        "interface passing {\n  resource receipt {\n    total: func() -> s64;\n  }\n  add: func(amount: s64) -> receipt;\n}\n",
        "interface pinned {\n  count: func() -> u32;\n}\n",
        "  import state-passing;\n",
    ] {
        assert!(text.contains(expected), "{expected}\n{text}");
    }
    let generated = tokens(&module);
    assert!(
        generated.contains("state_passing_init :: Guest"),
        "{generated}"
    );
    assert!(
        !generated.contains("state_pinned_init :: Guest"),
        "{generated}"
    );
}

/// The macro refuses an item outside its owner's module, on the item, with the fix: a service in
/// the Orb module, two services in one module, a service's module inside another's, a state or a
/// WIT resource outside every service's module, `service = Name` on either, and the Orb's items,
/// the root, the inputs and a hook, inside a service's module.
#[test]
fn an_item_outside_its_owners_module_is_refused() {
    let service = |name: &str| {
        format!(
            "#[service]
            pub struct {name};
            impl {name} {{ pub fn count() -> u32 {{ 0 }} }}"
        )
    };
    let package = "example:desk@1.0.0";
    let cases = [
        (
            format!("mod desk {{ {} }}", service("Tickets")),
            "`Tickets` is a #[service] of the Orb module: put each service in a module of its own, with its impl, its state and its WIT resources, `pub mod tickets { #[service] pub struct Tickets; .. }`",
        ),
        (
            format!(
                "mod desk {{ pub mod tickets {{ {} {} }} }}",
                service("Tickets"),
                service("Other")
            ),
            "`Other` shares the module `tickets` with the service `Tickets`: put each service in a module of its own",
        ),
        (
            format!(
                "mod desk {{ pub mod tickets {{ {} pub mod other {{ {} }} }} }}",
                service("Tickets"),
                service("Other")
            ),
            "the module of `Other` is inside `tickets`, the module of the service `Tickets`: put each service's module outside every other service's module",
        ),
        (
            format!(
                "mod desk {{
                    #[state]
                    pub struct Count {{ pub total: u32 }}
                    pub mod tickets {{ {} }}
                }}",
                service("Tickets")
            ),
            "the #[state] `Count` is outside every service's module: put it in the module of the service whose objects own it",
        ),
        (
            format!(
                "mod desk {{
                    pub mod tokens {{
                        #[wit_resource]
                        pub struct Token;
                        impl Token {{ pub fn id(&self) -> u32 {{ 0 }} }}
                    }}
                    pub mod tickets {{ {} }}
                }}",
                service("Tickets")
            ),
            "the #[wit_resource] `Token` is outside every service's module: put it in the module of the service whose interface defines it",
        ),
        (
            format!(
                "mod desk {{ pub mod tickets {{
                    #[state(service = Tickets)]
                    pub struct Count {{ pub total: u32 }}
                    {}
                }} }}",
                service("Tickets")
            ),
            "#[state] takes no `service`: the state belongs to the service whose module holds it, so put it in that module",
        ),
        (
            format!(
                "mod desk {{ pub mod tickets {{
                    #[wit_resource(service = Tickets)]
                    pub struct Token;
                    impl Token {{ pub fn id(&self) -> u32 {{ 0 }} }}
                    {}
                }} }}",
                service("Tickets")
            ),
            "#[wit_resource] takes no `service`: the resource belongs to the service whose module holds it, so put it in that module",
        ),
        (
            format!(
                "mod desk {{ pub mod tickets {{
                    pub mod gate {{
                        #[hook(composition = series, input = u32)]
                        pub struct Guard;
                    }}
                    {}
                }} }}",
                service("Tickets")
            ),
            "the #[hook] `Guard` is in `tickets`, the module of the service `Tickets`: it belongs to the Orb, so put it outside every service's module",
        ),
        (
            format!(
                "mod desk {{ pub mod tickets {{
                    #[hook(\"example:admission/guard@1.0.0\")]
                    pub fn raise(input: guard::Admission) -> guard::Admission {{ input }}
                    {}
                }} }}",
                service("Tickets")
            ),
            "the #[hook] `raise` is in `tickets`, the module of the service `Tickets`: it belongs to the Orb, so put it outside every service's module",
        ),
        (
            format!(
                "mod desk {{ pub mod tickets {{
                    #[root]
                    fn start(inputs: &super::Inputs, declaration: &Declaration) -> tembra::Result<()> {{ Ok(()) }}
                    {}
                }}
                #[inputs]
                pub struct Inputs;
                }}",
                service("Tickets")
            ),
            "the #[root] `start` is in `tickets`, the module of the service `Tickets`: it belongs to the Orb, so put it outside every service's module",
        ),
        (
            format!(
                "mod desk {{ pub mod tickets {{
                    #[inputs]
                    pub struct Inputs;
                    {}
                }} }}",
                service("Tickets")
            ),
            "the #[inputs] `Inputs` is in `tickets`, the module of the service `Tickets`: it belongs to the Orb, so put it outside every service's module",
        ),
    ];
    for (module, expected) in cases {
        let error = refused(package, &module);
        assert_eq!(error, expected, "{module}");
    }
}

/// A name resolves in the module that writes it first: a record named like a resource of another
/// module is the record where its own module names it, in a parameter, a result or a hook's
/// input, so the two are refused for sharing a name that enters the WIT, not read as the resource.
#[test]
fn a_name_resolves_in_the_module_that_writes_it_first() {
    let desk = |record: &str, tickets: &str| {
        format!(
            "mod desk {{
                pub mod tickets {{
                    pub struct {record} {{ pub id: u32 }}
                    #[service]
                    pub struct Tickets;
                    {tickets}
                }}
                pub mod sessions {{
                    #[wit_resource]
                    pub struct Token;
                    impl Token {{ pub fn id(&self) -> u32 {{ 0 }} }}
                    #[service]
                    pub struct Sessions;
                    impl Sessions {{ pub fn open() -> Token {{ Token }} }}
                }}
            }}"
        )
    };
    for tickets in [
        "impl Tickets { pub fn check(token: Token) -> u32 { token.id } }",
        "impl Tickets { pub fn issue() -> Token { Token { id: 1 } } }",
    ] {
        let error = refused("example:desk@1.0.0", &desk("Token", tickets));
        assert!(
            error.contains("`Token` is declared in `tickets` and in `sessions`; a name that enters the WIT is one across the Orb module"),
            "{tickets}: {error}"
        );
        expanded(
            "example:desk@1.0.0",
            &desk("Stamp", &tickets.replace("Token", "Stamp")),
        );
    }
    let gate = |record: &str| {
        desk(
            "Pass",
            &format!(
                "impl Tickets {{ pub fn count() -> u32 {{ 0 }} }}
                }}
                pub mod gate {{
                    pub struct {record} {{ pub id: u32 }}
                    #[hook(composition = series, input = {record})]
                    pub struct Guard;"
            ),
        )
    };
    let error = refused("example:desk@1.0.0", &gate("Token"));
    assert!(
        error.contains("`Token` is declared in `gate` and in `sessions`; a name that enters the WIT is one across the Orb module"),
        "{error}"
    );
    expanded("example:desk@1.0.0", &gate("Stamp"));
}

/// A type of any shape takes its name in the module declaring it before a resource of another
/// module: a unit struct, a type alias or a union named like the resource is refused as a type of
/// the module that cannot enter the WIT, whichever interface the resource belongs to, and a tuple
/// struct of one field is a newtype of the module, which crosses as its field. An alias whose path
/// ends in its own name stands for that path, as a `use` of it does, so an alias of the resource
/// is the resource.
#[test]
fn a_type_the_module_declares_takes_its_name_before_a_resource() {
    let desk = |declared: &str, owner: &str| {
        let resource = "#[wit_resource]
            pub struct Token;
            impl Token { pub fn id(&self) -> u32 { 0 } }";
        let (issued, sessions) = match owner {
            "Tickets" => (resource, ""),
            _ => ("", resource),
        };
        format!(
            "mod desk {{
                pub mod tickets {{
                    {declared}
                    pub mod issued {{ {issued} }}
                    #[service]
                    pub struct Tickets;
                    impl Tickets {{ pub fn check(token: Token) -> u32 {{ 0 }} }}
                }}
                pub mod sessions {{
                    {sessions}
                    #[service]
                    pub struct Sessions;
                    impl Sessions {{ pub fn count() -> u32 {{ 0 }} }}
                }}
            }}"
        )
    };
    for owner in ["Sessions", "Tickets"] {
        let text = resolved(&expanded(
            "example:desk@1.0.0",
            &desk("pub struct Token(pub u32);", owner),
        ));
        assert!(
            text.contains("  check: func(token: u32) -> u32;\n"),
            "a resource of `{owner}`\n{text}"
        );
    }
    for declared in [
        "pub struct Token;",
        "pub type Token = u32;",
        "pub union Token { pub id: u32 }",
    ] {
        for owner in ["Sessions", "Tickets"] {
            let error = refused("example:desk@1.0.0", &desk(declared, owner));
            assert!(
                error.contains("`Token` is used by a service method or a hook but is not a struct or enum of this module"),
                "{declared}, a resource of `{owner}`: {error}"
            );
        }
    }
    let error = refused(
        "example:desk@1.0.0",
        &desk("pub type Token = super::sessions::Token;", "Sessions"),
    );
    assert!(
        error.contains("`Tickets::check` takes `Token`, a resource of the interface `sessions`"),
        "{error}"
    );
    expanded(
        "example:desk@1.0.0",
        &desk("pub type Token = issued::Token;", "Tickets"),
    );
}

/// A path into another module of the Orb names its type there, as in Rust: `passes::Token`,
/// `self::passes::Token` or `super::model::Entry`, or `p::Token` after `use self::passes as p;`,
/// written in a module declaring a `Token` or an `Entry` of its own,
/// in a signature or in a record's field, is the other module's resource or record, which the bare
/// name would not be, so the function takes the resource or returns the record as it would after a
/// `use` of the type.
#[test]
fn a_path_into_another_module_names_its_type_there() {
    let desk = |uses: &str, token: &str| {
        format!(
            "mod desk {{
                pub mod tickets {{
                    {uses}
                    pub struct Token(pub u32);
                    pub mod passes {{
                        #[wit_resource]
                        pub struct Token;
                        impl Token {{ pub fn id(&self) -> u32 {{ 0 }} }}
                    }}
                    #[service]
                    pub struct Tickets;
                    impl Tickets {{ pub fn check(token: {token}) -> u32 {{ 0 }} }}
                }}
            }}"
        )
    };
    for (uses, token) in [
        ("", "passes::Token"),
        ("", "self::passes::Token"),
        ("use self::passes as p;", "p::Token"),
    ] {
        let text = resolved(&expanded("example:desk@1.0.0", &desk(uses, token)));
        assert!(
            text.contains("  check: func(token: token) -> u32;\n"),
            "{uses} {token}\n{text}"
        );
    }
    let books = |api: &str| {
        format!(
            "mod books {{
                pub mod model {{ pub struct Entry {{ pub id: u32 }} }}
                pub mod api {{
                    pub struct Entry(pub u32);
                    {api}
                    #[service]
                    pub struct Shelf;
                }}
            }}"
        )
    };
    let entry = "  record entry {\n    id: u32,\n  }\n";
    let text = resolved(&expanded(
        "example:books@1.0.0",
        &books("impl Shelf { pub fn first() -> super::model::Entry { todo!() } }"),
    ));
    for expected in [entry, "  first: func() -> entry;\n"] {
        assert!(text.contains(expected), "{expected}\n{text}");
    }
    let text = resolved(&expanded(
        "example:books@1.0.0",
        &books(
            "pub struct Stack { pub top: super::model::Entry }
            impl Shelf { pub fn first() -> Stack { todo!() } }",
        ),
    ));
    for expected in [
        entry,
        "  record stack {\n    top: entry,\n  }\n",
        "  first: func() -> stack;\n",
    ] {
        assert!(text.contains(expected), "{expected}\n{text}");
    }
}

/// A type the module declares takes its name there wherever the module writes it, as in Rust: a
/// unit struct named like another module's record, in a parameter or in a record's field, is
/// refused as a type of the module that cannot enter the WIT, not read as that record, and so is
/// one in a field named like another module's resource; a tuple struct of one field so named is
/// the module's newtype, which crosses as its field. A module that declares no type of the name,
/// importing it, still takes the other module's type.
#[test]
fn a_type_the_module_declares_takes_its_name_before_another_modules_record() {
    let desk = |tickets: &str, shelves: &str, stock: &str| {
        format!(
            "mod desk {{
                pub mod tickets {{
                    {tickets}
                    pub mod stock {{ {stock} }}
                    #[service]
                    pub struct Tickets;
                }}
                pub mod shelves {{
                    {shelves}
                    #[service]
                    pub struct Shelves;
                    impl Shelves {{ pub fn count() -> u32 {{ 0 }} }}
                }}
            }}"
        )
    };
    let record = "pub struct Token { pub id: u32 }";
    let resource = "#[wit_resource]
        pub struct Token { id: u32 }
        impl Token { pub fn id(&self) -> u32 { self.id } }";
    let parameter = "impl Tickets { pub fn check(token: Token) -> u32 { 0 } }";
    let field = "pub struct Pass { pub token: Token }
        impl Tickets { pub fn check(pass: Pass) -> bool { true } }";
    // The other module's type: a record of `shelves`, or a resource of `Tickets` in `stock`.
    for (uses, shelves, stock, path) in [
        (parameter, record, "", "super::shelves::Token"),
        (field, record, "", "super::shelves::Token"),
        (field, "", resource, "self::stock::Token"),
    ] {
        let error = refused(
            "example:desk@1.0.0",
            &desk(&format!("pub struct Token;\n{uses}"), shelves, stock),
        );
        let text = resolved(&expanded(
            "example:desk@1.0.0",
            &desk(
                &format!("pub struct Token(pub u64);\n{uses}"),
                shelves,
                stock,
            ),
        ));
        assert!(text.contains("u64"), "{uses}\n{shelves}\n{text}");
        assert!(!text.contains("record token"), "{uses}\n{shelves}\n{text}");
        assert!(
            error.contains("`Token` is used by a service method or a hook but is not a struct or enum of this module"),
            "{uses}\n{shelves}: {error}"
        );
        expanded(
            "example:desk@1.0.0",
            &desk(&format!("use {path};\n{uses}"), shelves, stock),
        );
    }
    let text = wit(&expanded(
        "example:desk@1.0.0",
        &desk(
            &format!("use super::shelves::Token;\n{parameter}"),
            record,
            "",
        ),
    ));
    for expected in [
        "  record token {\n    id: u32,\n  }\n",
        "  check: func(token: token) -> u32;\n",
    ] {
        assert!(text.contains(expected), "{expected}\n{text}");
    }
}

/// A `use` names one of two resources of one name in other modules, as in Rust: a function of a
/// third module taking the name takes the resource the `use` imports, and a record of that name
/// in another module stays out of the WIT. Two resources of one name that both enter the WIT are
/// refused for sharing a WIT name, not for the name the module writes.
#[test]
fn a_use_names_one_of_two_types_of_one_name() {
    let desk = |second: &str| {
        format!(
            "mod desk {{
                pub mod c {{
                    pub mod a {{
                        #[wit_resource]
                        pub struct Token;
                        impl Token {{ pub fn id(&self) -> u32 {{ 0 }} }}
                    }}
                    pub mod b {{
                        {second}
                    }}
                    use self::a::Token;
                    #[service]
                    pub struct Tickets;
                    impl Tickets {{ pub fn check(token: Token) -> u32 {{ token.id() }} }}
                }}
            }}"
        )
    };
    let text = resolved(&expanded(
        "example:desk@1.0.0",
        &desk("pub struct Token { pub id: u32, pub kept: bool }"),
    ));
    for expected in [
        "  resource token {\n",
        "  check: func(token: token) -> u32;\n",
    ] {
        assert!(text.contains(expected), "{expected}\n{text}");
    }
    assert!(!text.contains("record token"), "{text}");
    let error = refused(
        "example:desk@1.0.0",
        &desk(
            "#[wit_resource]
            pub struct Token;
            impl Token { pub fn id(&self) -> u32 { 1 } }",
        ),
    );
    assert!(
        error.contains("`Token` is declared in `c`::`a` and in `c`::`b`; a name that enters the WIT is one across the Orb module"),
        "{error}"
    );
}

/// The Orb of the forms a contract type's name takes: `model` declares `Entry` and `Shelf`, and
/// `api` names them as `uses` and `signature` write them.
fn books(uses: &str, signature: &str) -> String {
    format!(
        "mod books {{
            pub mod model {{
                pub struct Entry {{ pub id: u32 }}
                pub enum Shelf {{ Top, Bottom }}
            }}
            pub mod other {{
                pub struct Entry {{ pub name: String, pub pages: u32 }}
            }}
            pub mod api {{
                {uses}
                #[service]
                pub struct Library;
                impl Library {{ {signature} }}
            }}
        }}"
    )
}

/// A type from outside the Orb named like a resource of the module is not the resource: beside the
/// service's own `kept::Tally` in a signature, `Option<other::Tally>` and a `Tally` the service's
/// module's `use other::Tally;` brings are refused as types declared outside the Orb module, never
/// wrapped as the resource's handle, and the signature without them expands, the resource wrapped.
#[test]
fn a_type_from_outside_named_like_a_resource_is_not_its_handle() {
    let counter = |uses: &str, outside: &str| {
        format!(
            "mod counter {{
                pub mod api {{
                    pub mod kept {{
                        #[wit_resource]
                        pub struct Tally {{ count: u32 }}
                        impl Tally {{ pub fn count(&self) -> u32 {{ self.count }} }}
                    }}
                    {uses}
                    #[service]
                    pub struct Counting;
                    impl Counting {{ pub fn pair() -> (kept::Tally, {outside}) {{ todo!() }} }}
                }}
            }}"
        )
    };
    for (uses, outside) in [
        ("", "Option<other::Tally>"),
        ("use other::Tally;", "Option<Tally>"),
    ] {
        let error = refused("example:counter@1.0.0", &counter(uses, outside));
        assert!(
            error.contains("`Tally` is declared outside the Orb module"),
            "{uses}\n{error}"
        );
    }
    let generated = tokens(&expanded(
        "example:counter@1.0.0",
        &counter("", "Option<u32>"),
    ));
    assert!(
        generated.contains("fn pair () -> (super :: exports :: example :: counter :: counting :: Tally , Option < u32 > ,)"),
        "{generated}"
    );
}

/// A newtype may hold a newtype of the same name in another module: `a`'s `Id` holds `c`'s, which
/// the WIT spells as its own field, `u64`, without taking the two for one newtype holding itself.
#[test]
fn a_newtype_holds_a_same_named_newtype_of_another_module() {
    let text = resolved(&expanded(
        "example:desk@1.0.0",
        "mod desk {
            pub mod a { pub struct Id(pub super::c::Id); }
            pub mod c { pub struct Id(pub u64); }
            pub mod tickets {
                use super::a;
                #[service]
                pub struct Tickets;
                impl Tickets {
                    pub fn check(id: a::Id) -> bool { true }
                }
            }
        }",
    ));
    assert!(text.contains("  check: func(id: u64) -> bool;\n"), "{text}");
}

/// A newtype is the one its name resolves to, whatever another module declares of the name: `a`'s
/// tuple struct `Id` crosses as its field beside `b`'s record `Id`, which stays out of the WIT, and
/// so does a second newtype `Id` of `c`, each read through to its own field.
#[test]
fn a_newtype_is_the_one_its_name_resolves_to() {
    let text = resolved(&expanded(
        "example:desk@1.0.0",
        "mod desk {
            pub mod a { pub struct Id(pub String); }
            pub mod b { pub struct Id { pub n: u32 } }
            pub mod c {
                pub struct Id(pub u64);
                #[service]
                pub struct Tickets;
                impl Tickets {
                    pub fn check(id: super::a::Id, serial: Id) -> bool { true }
                }
            }
        }",
    ));
    assert!(
        text.contains("  check: func(id: string, serial: u64) -> bool;\n"),
        "{text}"
    );
    assert!(!text.contains("record id"), "{text}");
}

/// A contract type's name resolves as rustc resolves it inside the Orb module, whatever another
/// module declares of the name: a `use` of the type, with `as`, in a group, through a sub-module's
/// `pub use`, an alias that is only a path, and a path into the module. The WIT names the type by
/// its own name, `entry` for `Item` after `use super::model::Entry as Item;`, and takes the type of
/// the module the name leads to, not `other`'s `Entry`; the bridge spells the bindings' type of
/// the same name, `Entry`, and converts the author's, whatever the author calls it.
#[test]
fn a_contract_types_name_resolves_as_rustc_resolves_it() {
    let entry = "  record entry {\n    id: u32,\n  }\n";
    let bindings = "super :: exports :: example :: books :: library";
    let bridge = format!(
        "fn first (shelf : {bindings} :: Shelf) -> {bindings} :: Entry {{ :: core :: convert :: Into :: into (Library :: first (:: core :: convert :: Into :: into (shelf))) }}"
    );
    for (uses, signature) in [
        (
            "use super::model::Entry;",
            "pub fn first(shelf: super::model::Shelf) -> Entry { todo!() }",
        ),
        (
            "use super::model::Entry as Item;",
            "pub fn first(shelf: super::model::Shelf) -> Item { todo!() }",
        ),
        (
            "use super::model::{Entry as Item, Shelf};",
            "pub fn first(shelf: Shelf) -> Item { todo!() }",
        ),
        (
            "use super::{model::{self, Shelf as Rack}};",
            "pub fn first(shelf: Rack) -> model::Entry { todo!() }",
        ),
        (
            "pub type Item = super::model::Entry; type Rack = self::Place; use super::model::Shelf as Place;",
            "pub fn first(shelf: Rack) -> Item { todo!() }",
        ),
        (
            "use self::reexported::{Entry, Shelf}; pub mod reexported { pub use super::super::model::{Entry, Shelf}; }",
            "pub fn first(shelf: Shelf) -> Entry { todo!() }",
        ),
    ] {
        let module = expanded("example:books@1.0.0", &books(uses, signature));
        let text = resolved(&module);
        for expected in [
            entry,
            "  enum shelf {\n    top,\n    bottom,\n  }\n",
            "  first: func(shelf: shelf) -> entry;\n",
        ] {
            assert!(text.contains(expected), "{uses}\n{expected}\n{text}");
        }
        assert!(!text.contains("pages"), "{uses}\n{text}");
        let generated = tokens(&module);
        assert!(generated.contains(&bridge), "{uses}\n{bridge}\n{generated}");
    }
    // In a record's field as in a signature.
    let text = resolved(&expanded(
        "example:books@1.0.0",
        &books(
            "use super::model::Entry as Item; pub struct Stack { pub top: Item }",
            "pub fn pile() -> Stack { todo!() }",
        ),
    ));
    for expected in [entry, "  record stack {\n    top: entry,\n  }\n"] {
        assert!(text.contains(expected), "{expected}\n{text}");
    }
}

/// A name the macro does not follow to a contract type is refused, with how to write it: a glob
/// import, in a signature or a record's field, a path or a `use` through `crate::`, an alias that is
/// more than a path, a type declared outside the Orb module, and a name the module neither declares
/// nor imports, though another module declares it. The module that imports the type by name
/// expands.
#[test]
fn a_contract_type_the_macro_does_not_follow_is_refused_with_how_to_name_it() {
    for (uses, signature, message) in [
        (
            "use super::model::*;",
            "pub fn first() -> Entry { todo!() }",
            "`Entry` comes into this module through a glob import, which the macro does not follow for a contract type; import it by name, `use super::model::Entry;`",
        ),
        (
            "use super::*;",
            "pub fn first() -> model::Entry { todo!() }",
            "`model` comes into this module through a glob import, which the macro does not follow for a contract type; import it by name, `use super::model;`",
        ),
        (
            "use super::model::*; pub struct Stack { pub top: Entry }",
            "pub fn pile() -> Stack { todo!() }",
            "`Entry` comes into this module through a glob import",
        ),
        (
            "",
            "pub fn first() -> crate::books::model::Entry { todo!() }",
            "`Entry` is named through `crate::`, which the macro cannot place in the Orb module; name it from this module, through `self::`, `super::` or a `use` of the Orb's modules, `use super::model::Entry;`",
        ),
        (
            "use crate::books::model::Entry;",
            "pub fn first() -> Entry { todo!() }",
            "is named through `crate::`, which the macro cannot place in the Orb module",
        ),
        (
            "pub type Entries = Vec<super::model::Entry>;",
            "pub fn all() -> Entries { todo!() }",
            "`Entries` is an alias of `Vec < super :: model :: Entry >`, which is more than a path: the macro follows an alias of a contract type only when it names the type by its path, `type Entries = model::Entry;`; write `Vec < super :: model :: Entry >` where `Entries` stands",
        ),
        (
            "use elsewhere::Entry;",
            "pub fn first() -> Entry { todo!() }",
            "`Entry` is declared outside the Orb module, or in a module the macro does not read: a contract type is declared inside the Orb module, or is a consumed interface's type, named through its module, `greeting::Entry`, or a `use` of it",
        ),
        (
            "",
            "pub fn first() -> Entry { todo!() }",
            "`Entry` is used by a service method or a hook but is not a struct or enum of this module; `Entry` is declared in `model`, which this module names through its path or a `use` of it, `use super::model::Entry;`",
        ),
    ] {
        let error = refused("example:books@1.0.0", &books(uses, signature));
        assert!(error.contains(message), "{uses} {signature}\n{error}");
        let fixed = uses
            .replace("use super::model::*;", "use super::model::Entry;")
            .replace("use super::*;", "use super::model;")
            .replace("use crate::books::", "use super::")
            .replace("use elsewhere::", "use super::model::")
            .replace("Vec<super::model::Entry>", "super::model::Entry");
        let fixed = if uses.is_empty() {
            "use super::model::Entry;".to_owned()
        } else {
            fixed
        };
        let signature = signature.replace("crate::books::model::Entry", "Entry");
        expanded("example:books@1.0.0", &books(&fixed, &signature));
    }
}

/// The `use` a refusal suggests is written from the module that writes the name to the module that
/// declares the type: for a `crate::` path, and for a glob that a module two levels up re-exports
/// from another module, and it resolves where it is written.
#[test]
fn the_suggested_use_leads_from_the_writing_module_to_the_type() {
    let shelf = |inner: &str, signature: &str| {
        format!(
            "mod books {{
                pub mod model {{ pub struct Entry {{ pub id: u32 }} }}
                pub mod shelf {{
                    pub use super::model::*;
                    pub mod api {{
                        pub mod inner {{
                            {inner}
                            #[service]
                            pub struct Library;
                            impl Library {{ {signature} }}
                        }}
                    }}
                }}
            }}"
        )
    };
    let suggested = "use super::super::super::model::Entry;";
    for (inner, signature, message) in [
        (
            "",
            "pub fn first() -> super::super::Entry { todo!() }",
            format!(
                "`Entry` comes into this module through a glob import, which the macro does not follow for a contract type; import it by name, `{suggested}`"
            ),
        ),
        (
            "",
            "pub fn first() -> crate::books::model::Entry { todo!() }",
            format!(
                "`Entry` is named through `crate::`, which the macro cannot place in the Orb module; name it from this module, through `self::`, `super::` or a `use` of the Orb's modules, `{suggested}`"
            ),
        ),
        (
            "use crate::books::model::Entry as Item;",
            "pub fn first() -> Item { todo!() }",
            "is named through `crate::`, which the macro cannot place in the Orb module; name it from this module, through `self::`, `super::` or a `use` of the Orb's modules, `use super::super::super::model::Entry as Item;`".to_owned(),
        ),
    ] {
        let error = refused("example:books@1.0.0", &shelf(inner, signature));
        assert!(error.contains(&message), "{signature}\n{error}");
    }
    for (inner, signature) in [
        (suggested, "pub fn first() -> Entry { todo!() }"),
        (
            "use super::super::super::model::Entry as Item;",
            "pub fn first() -> Item { todo!() }",
        ),
    ] {
        let text = resolved(&expanded("example:books@1.0.0", &shelf(inner, signature)));
        assert!(text.contains("  record entry {\n"), "{text}");
    }
}

/// Documentation over several lines, a block comment or a `#[doc]` string, is carried line by
/// line into the WIT, each line after its own `///`, so no line of it becomes WIT; a character
/// the WIT lexer refuses is an error on the attribute.
#[test]
fn documentation_over_several_lines_stays_comment_text() {
    let module = expanded(
        PACKAGE,
        "mod book {
        pub mod ledger {
        /** The ledger.
        interface injected { surprise: func() -> u32; } */
        #[service]
        pub struct Ledger;
        impl Ledger {
            #[doc = \"How many entries.\\n  type extra = u64;\\r\\nThe end.\"]
            pub fn count() -> u32 { 0 }
        }
        }
    }",
    );
    let text = wit(&module);
    assert!(
        text.contains("\n/// The ledger.\n///        interface injected { surprise: func() -> u32; } \ninterface ledger {\n"),
        "{text}"
    );
    assert!(
        text.contains(
            "  ///How many entries.\n  ///  type extra = u64;\n  ///The end.\n  count: func() -> u32;\n"
        ),
        "{text}"
    );
    let mut resolve = wit_parser::Resolve::default();
    resolve.push_str("book.wit", &text).unwrap();
    let names: Vec<_> = resolve
        .interfaces
        .iter()
        .filter_map(|(_, interface)| interface.name.clone())
        .collect();
    assert_eq!(names, ["ledger"]);
    assert_eq!(resolve.types.len(), 0, "{text}");
    // A block comment's blank opening and closing lines are left out.
    let block = expanded(PACKAGE, &ledger("/**\n The ledger.\n */\n#[service]"));
    assert!(
        wit(&block).contains("\n/// The ledger.\ninterface ledger {\n"),
        "{}",
        wit(&block)
    );
    let error = refused(
        PACKAGE,
        &ledger("#[doc = \"Turned \u{202e} around.\"]\n#[service]"),
    );
    assert!(
        error.contains("this documentation holds U+202E, a character WIT refuses"),
        "{error}"
    );
}

/// Inner attributes, `//!` and `#![..]`, of the Orb module and of a sub-module stay first inside
/// their module's braces; outer ones stay before `mod`.
#[test]
fn inner_attributes_stay_inside_their_module() {
    let module = expanded(
        PACKAGE,
        "/// The book.
        #[allow(unused)]
        mod book {
            //! The Orb module's own documentation.
            #![allow(dead_code)]
            /// The rules.
            pub mod rules {
                //! A sub-module's documentation.
                #![allow(unused_imports)]
                pub fn helper() {}
            }
            pub mod ledger {
                #[service]
                pub struct Ledger;
                impl Ledger { pub fn count() -> u32 { 0 } }
            }
        }",
    );
    let styles = |module: &ItemMod| -> Vec<(String, bool)> {
        module
            .attrs
            .iter()
            .map(|attribute| {
                let path = attribute.path().get_ident().map(ToString::to_string);
                let inner = matches!(attribute.style, syn::AttrStyle::Inner(_));
                (path.unwrap_or_default(), inner)
            })
            .collect()
    };
    assert_eq!(
        styles(&module),
        [
            ("doc".into(), false),
            ("allow".into(), false),
            ("doc".into(), true),
            ("allow".into(), true)
        ]
    );
    let rules = items(&module)
        .iter()
        .find_map(|item| match item {
            Item::Mod(rules) if rules.ident == "rules" => Some(rules),
            _ => None,
        })
        .expect("the sub-module");
    assert_eq!(
        styles(rules),
        [
            ("doc".into(), false),
            ("doc".into(), true),
            ("allow".into(), true)
        ]
    );
}

/// A contribution in a sub-module names the Orb module's generated modules through `super::`.
#[test]
fn a_contribution_in_a_sub_module_names_the_root_through_super() {
    let dir = consumed("contributor", ADMISSION_WIT);
    let module = orb_with(
        options("example:blocker@1.0.0", Some(&dir)),
        "mod blocker {
            pub mod rules {
                #[hook(\"example:admission/guard@1.0.0\", priority = -7)]
                pub fn block(input: super::guard::Admission) -> super::guard::Admission { input }
            }
        }",
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let generated = tokens(&module);
    assert!(
        generated.contains("impl super :: exports :: example :: admission :: guard :: Guest for super :: __TembraExports { fn apply (input : super :: guard :: Admission) -> super :: guard :: Admission { block (input) } }"),
        "{generated}"
    );
    assert!(
        generated.contains("pub use exports :: example :: admission :: guard ;"),
        "{generated}"
    );
}

const ACCESS_WIT: &str = "package example:access@1.0.0;
interface grants {
  flags permissions { read, write }
  record grant { who: string, permissions: permissions }
  variant change { granted(grant), revoked(string) }
  record plain { who: string, count: option<u32> }
  resource token;
  record held { tokens: list<option<token>> }
  give: func(grant: grant) -> u32;
  apply: func(change: change) -> u32;
  hold: func(held: held, plain: plain) -> u32;
}
";

/// A state makes the bindings derive serde's traits only on the consumed types it holds: a state
/// holding none asks for no derive, whatever the imported interfaces define, flags and records
/// holding a resource handle included, and neither does a module without a state.
#[test]
fn a_state_holding_no_consumed_type_asks_the_bindings_for_no_derive() {
    let dir = consumed("access", ACCESS_WIT);
    let imports = Options {
        imports: vec![literal("example:access/grants@1.0.0")],
        ..options("example:keeper@1.0.0", Some(&dir))
    };
    let module = orb_with(
        imports,
        "mod vault {
            pub mod keeper {
                #[state]
                pub struct Count { pub total: u32 }
                #[service]
                pub struct Keeper;
                impl Keeper { pub fn total() -> u32 { Count::read().total } }
            }
        }",
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let generated = tokens(&module);
    for unexpected in [
        "additional_derives",
        ":: serde :: Serialize",
        ":: serde :: Deserialize",
    ] {
        assert!(!generated.contains(unexpected), "{unexpected}\n{generated}");
    }
    // Without a state the bindings derive nothing more, and nothing is left out.
    let stateless = orb_with(
        Options {
            imports: vec![literal("example:access/grants@1.0.0")],
            ..options("example:keeper@1.0.0", Some(&dir))
        },
        &ledger("#[service]"),
    )
    .unwrap_or_else(|error| panic!("{error}"));
    assert!(
        !tokens(&stateless).contains("additional_derives"),
        "{}",
        tokens(&stateless)
    );
}

/// A freestanding (`no_std`) guest gets the runtime prelude once, inside its module, and a refused
/// module still brings it next to the error, so the crate reports the macro's error alone, not the
/// allocator and the panic handler it lacks without the module. A std guest never gets it.
#[test]
fn a_refused_module_brings_the_runtime_prelude_of_a_freestanding_guest() {
    let count = |tokens: &str, needle: &str| tokens.matches(needle).count();
    for (freestanding, tail) in [(true, quote::quote!(, no_std)), (false, quote::quote!())] {
        let prelude = usize::from(freestanding);
        let accepted = expansion(
            quote::quote!(package = "example:book@1.0.0" #tail),
            syn::parse_str(&ledger("#[service]")).unwrap(),
        )
        .to_string();
        assert_eq!(count(&accepted, "compile_error"), 0, "{accepted}");
        assert_eq!(
            count(&accepted, "# [global_allocator]"),
            prelude,
            "{accepted}"
        );
        assert_eq!(count(&accepted, "# [panic_handler]"), prelude, "{accepted}");
        for (attribute, module, message) in [
            (
                quote::quote!(package = "example:book@1.0.0" #tail),
                ledger("#[service]").replace("pub fn count", "pub fn then"),
                "a member every reference to a service object has",
            ),
            (
                quote::quote!(package = "example:book@1.0.0", colour #tail),
                ledger("#[service]"),
                "unknown option",
            ),
            (
                quote::quote!(package = "example:book@1.0.0" #tail),
                "pub struct NotAModule;".to_owned(),
                "expected `mod`",
            ),
        ] {
            let refused = expansion(attribute, syn::parse_str(&module).unwrap()).to_string();
            assert_eq!(count(&refused, "compile_error"), 1, "{refused}");
            assert!(refused.contains(message), "{message}\n{refused}");
            assert_eq!(
                count(&refused, "# [global_allocator]"),
                prelude,
                "{refused}"
            );
            assert_eq!(count(&refused, "# [panic_handler]"), prelude, "{refused}");
        }
    }
}

const FIRST_WIT: &str = "package example:first@1.0.0;
interface counter {
  add: func(by: u32) -> u32;
}
world first {
  import tembra:guest/state@1.0.0;
  export tembra:guest/state-init@1.0.0;
  export counter;
}
";

/// A contract `cargo tembra build` wrote for an Orb with kernel state holds the kernel's package in
/// `deps/`: an Orb with a state of its own consuming it reads that package once, the bundled copy
/// left out of its inline WIT. The copy is the bundled file line for line, whatever its line
/// endings, as `Contract::from_dir` reads it; a copy that differs, if only in its comments, is an
/// error naming its file.
#[test]
fn a_consumed_contract_may_bring_the_kernel_package() {
    const GUEST: &str = tembra_contracts::guest::SOURCE;
    let fourth = "mod fourth {
        pub mod relay {
            use super::counter;
            #[state]
            pub struct Seen { pub calls: u32 }
            #[service]
            pub struct Relay;
            impl Relay { pub fn add(by: u32) -> u32 { counter::add(by) } }
        }
    }";
    let with_deps = |name: &str, guest: &str| {
        let dir = consumed(name, FIRST_WIT);
        std::fs::create_dir_all(dir.join("deps")).unwrap();
        std::fs::write(dir.join("deps").join("tembra-guest.wit"), guest).unwrap();
        orb_with(
            Options {
                imports: vec![literal("example:first/counter@1.0.0")],
                ..options("example:fourth@1.0.0", Some(&dir))
            },
            fourth,
        )
    };
    let checked_out = GUEST.replace('\n', "\r\n");
    for (name, guest) in [
        ("first-deps", GUEST),
        ("first-line-endings", checked_out.as_str()),
    ] {
        let module = with_deps(name, guest).unwrap_or_else(|error| panic!("{name}: {error}"));
        let generated = tokens(&module);
        assert!(
            generated.contains("inline : \"package example:fourth@1.0.0;"),
            "{generated}"
        );
        assert!(
            !generated.contains("package tembra:guest@1.0.0"),
            "{name}: {generated}"
        );
    }
    for (name, guest) in [
        (
            "first-comments",
            GUEST.replace("/// ", "/// (another text) "),
        ),
        (
            "first-different",
            GUEST.replacen("read: func() -> string;", "read: func() -> u32;", 1),
        ),
    ] {
        let error = with_deps(name, &guest).map(|_| ()).unwrap_err().to_string();
        assert!(
            error.contains("WIT package tembra:guest@1.0.0 in ")
                && error.contains("deps/tembra-guest.wit is already provided by the standard contracts bundled with Tembra; remove the duplicate"),
            "{name}: {error}"
        );
    }
    // Without the package in the consumed directory, the inline WIT brings the bundled one.
    let dir = consumed("first-alone", LEDGER_WIT);
    let module = orb_with(
        options("example:fourth@1.0.0", Some(&dir)),
        &fourth.replace("counter::add(by)", "by"),
    )
    .unwrap_or_else(|error| panic!("{error}"));
    assert!(tokens(&module).contains("package tembra:guest@1.0.0 {"));
}

/// The prelude names the generated code could mean; it spells each by its path instead.
const PRELUDE: &[&str] = &[
    "Option", "Some", "None", "Result", "Ok", "Err", "Default", "From", "Into", "FnOnce", "Sync",
    "String", "Vec", "Box", "Clone", "Iterator", "format", "vec", "panic",
];

/// The prelude names a token stream uses bare, not after `::`, outside the macro's own hidden
/// modules, whose names resolve in a module of their own.
fn bare_prelude_names(stream: proc_macro2::TokenStream, found: &mut Vec<String>) {
    use proc_macro2::TokenTree;
    let mut previous: Option<TokenTree> = None;
    let mut hidden = false;
    for tree in stream {
        match &tree {
            TokenTree::Group(group) if !hidden => bare_prelude_names(group.stream(), found),
            TokenTree::Group(_) => hidden = false,
            TokenTree::Ident(ident) => {
                let name = ident.to_string();
                let after_mod =
                    matches!(&previous, Some(TokenTree::Ident(keyword)) if keyword == "mod");
                hidden = after_mod && name.starts_with("__tembra_");
                let qualified =
                    matches!(&previous, Some(TokenTree::Punct(punct)) if punct.as_char() == ':');
                if !qualified && PRELUDE.contains(&name.as_str()) {
                    found.push(name);
                }
            }
            _ => {}
        }
        previous = Some(tree);
    }
}

const SHAPES_WIT: &str = "package example:ledger@1.0.0;
interface book {
  find: func(label: string) -> option<s64>;
  check: func(amount: s64) -> result<s64, string>;
}
";

/// The generated code names the prelude's items by their paths, so a module's own `Result`,
/// `Option` or `Ok` cannot change what it means: the state's accessors and callbacks, the root
/// resources, a derived hook's conversions and an implemented interface's bridge.
#[test]
fn generated_code_names_prelude_items_by_their_paths() {
    let dir = consumed("hygiene", SHAPES_WIT);
    let module = orb_with(
        options("example:keeper@1.0.0", Some(&dir)),
        "mod keeper {
            #[resource]
            pub struct Counts { pub seen: u32 }
            impl Counts {
                #[open]
                fn open() -> Self { Counts { seen: 0 } }
                #[close]
                fn close(self) {}
            }
            #[hook(composition = bail, input = Admission)]
            pub struct Guard;
            pub struct Admission { pub value: core::result::Result<u32, alloc::string::String> }
            pub mod keeper {
                #[state]
                pub struct Count { pub total: i64 }
                impl Count {
                    #[validate]
                    fn check(&self) -> core::result::Result<(), alloc::string::String> {
                        core::result::Result::Ok(())
                    }
                }
                #[service(\"example:ledger/book@1.0.0\")]
                pub struct Keeper;
                impl Keeper {
                    pub fn find(label: alloc::string::String) -> core::option::Option<i64> {
                        core::option::Option::None
                    }
                    pub fn check(amount: i64) -> core::result::Result<i64, alloc::string::String> {
                        core::result::Result::Ok(amount)
                    }
                }
            }
        }",
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let mut found = Vec::new();
    bare_prelude_names(
        quote::quote! { fn f() -> Result<(), ()> { Ok(()) } },
        &mut found,
    );
    assert_eq!(found, ["Result", "Ok"]);
    found.clear();
    bare_prelude_names(quote::quote!(#module), &mut found);
    assert!(found.is_empty(), "{found:?}\n{}", tokens(&module));
    let generated = tokens(&module);
    for expected in [
        "super :: example :: keeper :: state_keeper as bindings",
        "exports :: example :: keeper :: state_keeper_init :: Guest",
    ] {
        assert!(generated.contains(expected), "{expected}\n{generated}");
    }
    assert!(
        !generated.contains("exports :: example :: ledger :: state_keeper_init"),
        "{generated}"
    );
    let roles: serde_json::Value = serde_json::from_str(&manifest(&module).unwrap()).unwrap();
    assert_eq!(
        roles["states"]["example:ledger/book@1.0.0"]["binding"],
        "example:keeper/state-keeper@1.0.0"
    );

    for expected in [
        "fn find (label : __tembra_alloc :: string :: String) -> :: core :: option :: Option < i64 >",
        "fn check (amount : i64) -> :: core :: result :: Result < i64 , __tembra_alloc :: string :: String >",
        ":: core :: result :: Result :: Ok (item) => :: core :: result :: Result :: Ok (:: core :: convert :: Into :: into (item))",
        "fn validate (value :",
        "pub fn update (change : impl :: core :: ops :: FnOnce (& mut Self) ,) -> :: core :: result :: Result < () , :: tembra :: StateError >",
        "if let :: core :: option :: Option :: Some (value) = __TEMBRA_RESOURCE_COUNTS . close ()",
    ] {
        assert!(generated.contains(expected), "{expected}\n{generated}");
    }
}

/// The native side generates `orb()`, inside the facade's wrapper: `orb_named` with the name and
/// version of the manifest's table. `orb_named` builds the Orb under the name and version it is
/// given, with one `Service` per `#[service]`, built by a hidden function of the service's module,
/// of the registry of that module, and named `{orb}::{identity}`, with the signature constant and one `method_with` per `pub fn`
/// under its WIT name, whose handle checks the context first and whose codec the function
/// declares. The manifest is included, so Cargo rebuilds the crate when only the table changes.
#[test]
fn the_native_side_generates_orb_from_the_manifest_and_the_services() {
    let module = orb_as(
        options(PACKAGE, None),
        Metadata {
            name: "ledgers".into(),
            api_version: 3,
        },
        &ledger("#[service]"),
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let root = native(&module, &[]);
    let ledger = native(&module, &["ledger"]);
    let (manifest, _) = root
        .split_once(" ;")
        .expect("first item tracks the manifest");
    assert!(manifest.starts_with("const _ : & [u8] = :: core :: include_bytes !"));
    assert!(manifest.contains("/Cargo.toml"));
    for expected in [
        "pub fn orb () -> :: tembra :: Result < :: tembra :: Orb > { orb_named (\"ledgers\" , 3u32) }",
        "pub fn orb_named (name : & str , api_version : u32) -> :: tembra :: Result < :: tembra :: Orb > { :: core :: result :: Result :: Ok (:: tembra :: Orb :: new (name , api_version) . service (self :: __TembraRegistry :: < 1 > :: __tembra_service_ledger (name))) }",
        "struct __TembraRegistry < const SCOPE : usize > ;",
    ] {
        assert!(root.contains(expected), "{expected}\n{root}");
    }
    for expected in [
        "impl super :: __TembraRegistry < 1 > { # [doc = \" The service `Ledger` of the native Orb named `orb`, as `orb()` registers it.\"] pub (crate) fn __tembra_service_ledger (orb : & str) -> :: tembra :: Service < () > { const __TEMBRA_CODEC_COUNT : :: tembra :: Codec < () , u32 > = :: tembra :: Codec { decode : | value | {",
        "} ; :: tembra :: Service :: new (:: std :: format ! (\"{}::{}\" , orb , \"example:book/ledger@1.0.0\") , { move | _ : :: tembra :: Declaration | { let __tembra_built = () ; :: core :: result :: Result :: Ok (__tembra_built) } }) . signature (:: core :: option :: Option :: Some (:: std :: string :: String :: from (super :: __TEMBRA_SIGNATURE_LEDGER))) . contract (\"example:book/ledger@1.0.0\" , super :: __TEMBRA_CONTRACT) . method_with (\"count\" , | _ , __tembra_context : :: tembra :: Context , () : () | async move { __tembra_context . check () ? ; :: core :: result :: Result :: Ok (Ledger :: count ()) } , __TEMBRA_CODEC_COUNT ,) }",
    ] {
        assert!(ledger.contains(expected), "{expected}\n{ledger}");
    }
    assert!(!ledger.contains(". lifetime ("), "{ledger}");
    // No type of the module enters the WIT, so there is no JSON of one to write.
    assert!(!root.contains("__TembraBoundary"), "{root}");
    assert!(!ledger.contains("__TembraBoundary"), "{ledger}");
    // One wrapper in the Orb module and one in the service's.
    assert_eq!(tokens(&module).matches(":: tembra :: __host !").count(), 2);
}

/// The ownership policy of `#[service(lifetime = host)]` and `#[service(linger_ms = n)]` goes on
/// the `Service`, as the manifest carries it for a component; a plain service sets none.
#[test]
fn a_native_service_takes_the_lifetime_of_its_attribute() {
    let host = native(
        &expanded(PACKAGE, &ledger("#[service(lifetime = host)]")),
        &["ledger"],
    );
    assert!(
        host.contains(". lifetime (:: tembra :: core :: Lifetime :: Host , 0u32)"),
        "{host}"
    );
    let lingering = native(
        &expanded(PACKAGE, &ledger("#[service(linger_ms = 2500)]")),
        &["ledger"],
    );
    assert!(
        lingering.contains(". lifetime (:: tembra :: core :: Lifetime :: Referenced , 2500u32)"),
        "{lingering}"
    );
}

/// A method's handle takes the arguments as a tuple of the author's parameter types, in order,
/// checks the context and calls the author's function, awaited when it is `async`; a function
/// without a result answers `()`. Its codec reads the arguments from a JSON array, or `null`, of as
/// many elements as parameters, each by the kind of its WIT type: serde for a scalar, a string or
/// a char, element by element for a list, `null` or the value for an option, an array for a tuple;
/// a result is written the same way, `null` for none.
#[test]
fn a_native_method_takes_a_tuple_of_arguments_and_gets_a_codec() {
    let module = expanded(
        PACKAGE,
        "mod book {
            pub mod math {
                #[service]
                pub struct Math;
                impl Math {
                    pub fn add(a: u32, b: u32) -> u32 { a + b }
                    pub async fn total(values: Vec<u32>) -> u64 { 0 }
                    pub fn count_words(text: String) -> Option<u32> { None }
                    pub fn initial(text: Option<String>) -> Option<char> { None }
                    pub fn swap(pair: (String, u32)) -> (u32, String) { (pair.1, pair.0) }
                    pub fn ping() {}
                }
            }
        }",
    );
    let native = native(&module, &["math"]);
    for expected in [
        ". method_with (\"add\" , | _ , __tembra_context : :: tembra :: Context , (a , b ,) : (u32 , u32 ,) | async move { __tembra_context . check () ? ; :: core :: result :: Result :: Ok (Math :: add (a , b)) } , __TEMBRA_CODEC_ADD ,)",
        ". method_with (\"total\" , | _ , __tembra_context : :: tembra :: Context , (values ,) : (Vec < u32 > ,) | async move { __tembra_context . check () ? ; :: core :: result :: Result :: Ok (Math :: total (values) . await) } , __TEMBRA_CODEC_TOTAL ,)",
        ". method_with (\"count-words\" ,",
        ". method_with (\"ping\" , | _ , __tembra_context : :: tembra :: Context , () : () | async move { __tembra_context . check () ? ; Math :: ping () ; :: core :: result :: Result :: Ok (()) } , __TEMBRA_CODEC_PING ,)",
        "const __TEMBRA_CODEC_ADD : :: tembra :: Codec < (u32 , u32 ,) , u32 > = :: tembra :: Codec {",
        ":: tembra :: serde_json :: Value :: Null => :: std :: vec :: Vec :: new () ,",
        "let [__tembra_0 , __tembra_1] = < [:: tembra :: serde_json :: Value ; 2usize] > :: try_from (items) . map_err (| items | :: std :: format ! (\"expected 2 arguments, got {}\" , items . len ())) ? ;",
        ":: tembra :: serde_json :: from_value :: < u32 > (__tembra_0) . map_err (| error | error . to_string ())",
        ". collect :: < :: core :: result :: Result < Vec < u32 > , :: std :: string :: String >> ()",
        "const __TEMBRA_CODEC_COUNT_WORDS : :: tembra :: Codec < (String ,) , Option < u32 > >",
        ":: core :: option :: Option :: None => { :: core :: result :: Result :: Ok (:: tembra :: serde_json :: Value :: Null) } :: core :: option :: Option :: Some (item) => :: tembra :: serde_json :: to_value (item) . map_err (| error | error . to_string ()) ,",
        "const __TEMBRA_CODEC_INITIAL : :: tembra :: Codec < (Option < String > ,) , Option < char > >",
        "match __tembra_0 { :: tembra :: serde_json :: Value :: Null => { :: core :: result :: Result :: Ok (:: core :: option :: Option :: None) } item => :: tembra :: serde_json :: from_value :: < String > (item) . map_err (| error | error . to_string ()) . map (:: core :: option :: Option :: Some) , } ?",
        "const __TEMBRA_CODEC_SWAP : :: tembra :: Codec < ((String , u32) ,) , (u32 , String) >",
        "\"expected a tuple of 2 elements, got {}\"",
        "const __TEMBRA_CODEC_PING : :: tembra :: Codec < () , () > = :: tembra :: Codec { decode : | value | {",
        "encode : | () | :: core :: result :: Result :: Ok (:: tembra :: serde_json :: Value :: Null) , } ;",
    ] {
        assert!(native.contains(expected), "{expected}\n{native}");
    }
}

/// A service of a sub-module is built by a function of its module, where its struct and its types
/// resolve as written, whatever the module's and the struct's visibility; the function is the
/// registry's of its module, through which `orb()` reaches it whatever the visibility of the
/// module, and it reaches the signature constant of the Orb module through `super::`.
#[test]
fn a_native_service_of_a_sub_module_is_built_in_its_module() {
    let module = expanded(
        PACKAGE,
        "mod book {
            pub mod pinned {
                #[service(lifetime = host)]
                pub struct Pinned;
                impl Pinned { pub fn add(amount: i64) -> i64 { amount } }
            }
            mod memo {
                #[service]
                pub struct Memo;
                impl Memo { pub fn echo(text: String) -> String { text } }
            }
        }",
    );
    let root = native(&module, &[]);
    assert!(
        root.contains(
            ". service (self :: __TembraRegistry :: < 1 > :: __tembra_service_pinned (name)) . service (self :: __TembraRegistry :: < 2 > :: __tembra_service_memo (name))"
        ),
        "{root}"
    );
    assert!(!root.contains("fn __tembra_service_"), "{root}");
    let pinned = native(&module, &["pinned"]);
    for expected in [
        "impl super :: __TembraRegistry < 1 > {",
        "pub (crate) fn __tembra_service_pinned (orb : & str) -> :: tembra :: Service < () >",
        ":: std :: string :: String :: from (super :: __TEMBRA_SIGNATURE_PINNED)",
        ". lifetime (:: tembra :: core :: Lifetime :: Host , 0u32)",
        ":: core :: result :: Result :: Ok (Pinned :: add (amount))",
        "const __TEMBRA_CODEC_ADD : :: tembra :: Codec < (i64 ,) , i64 >",
    ] {
        assert!(pinned.contains(expected), "{expected}\n{pinned}");
    }
    assert!(
        native(&module, &["memo"]).contains("pub (crate) fn __tembra_service_memo (orb : & str)"),
        "{}",
        native(&module, &["memo"])
    );
}

/// Each service gets a typed client in its module, `MathClient` for `Math`, as visible as the
/// service's struct: `new` wraps a reference to one of its objects, and each function of the
/// interface is an async method, with the function's documentation, that takes the call's
/// `&Context` first and then the function's parameters. WIT functions use canonical codecs and
/// one portable invocation, including data-only and result-less functions. A function
/// named `new` is `new_` on the client, and keeps its WIT name.
#[test]
fn a_native_service_gets_a_typed_client() {
    let module = expanded(
        PACKAGE,
        "mod book {
            pub mod math {
                #[service]
                pub struct Math;
                impl Math {
                    /// The sum of two numbers.
                    pub fn add(a: u32, b: u32) -> u32 { a + b }
                    pub async fn total(values: Vec<u32>) -> u64 { 0 }
                    pub fn count_words(text: String) -> Option<u32> { None }
                    pub fn ping() {}
                    pub fn new() -> u32 { 0 }
                }
            }
            pub mod memo {
                #[service]
                pub(crate) struct Memo;
                impl Memo { pub fn echo(context: String) -> String { context } }
            }
        }",
    );
    let math = native(&module, &["math"]);
    for expected in [
        "pub struct MathClient { pub (crate) reference : :: std :: rc :: Rc < :: tembra :: Reference > , }",
        "impl MathClient {",
        "pub fn new (reference : :: std :: rc :: Rc < :: tembra :: Reference >) -> Self { Self { reference } }",
        "# [doc = \" The sum of two numbers.\"] pub async fn add (& self , context : & :: tembra :: Context , a : u32 , b : u32) -> :: tembra :: Result < u32 > {",
        "pub async fn total (& self , context : & :: tembra :: Context , values : Vec < u32 >) -> :: tembra :: Result < u64 > {",
        "pub async fn count_words (& self , context : & :: tembra :: Context , text : String) -> :: tembra :: Result < Option < u32 > > {",
        "pub async fn ping (& self , context : & :: tembra :: Context) -> :: tembra :: Result < () > {",
        "pub async fn new_ (& self , context : & :: tembra :: Context) -> :: tembra :: Result < u32 > {",
        ". method_with (\"new\" ,",
    ] {
        assert!(math.contains(expected), "{expected}\n{math}");
    }
    assert!(!math.contains("pub async fn new ("), "{math}");
    assert!(!math.contains("MemoClient"), "{math}");
    assert!(!math.contains("self . reference . call ::"), "{math}");
    for method in ["add", "total", "count-words", "ping", "new"] {
        let expected = format!(
            ". call_portable :: < _ , :: tembra :: serde_json :: Value > (context , \"{method}\" , __tembra_arguments) . await ?"
        );
        assert!(math.contains(&expected), "{expected}\n{math}");
    }
    let memo = native(&module, &["memo"]);
    for expected in [
        "pub (crate) struct MemoClient {",
        "pub async fn echo (& self , context : & :: tembra :: Context , context : String) -> :: tembra :: Result < String > {",
    ] {
        assert!(memo.contains(expected), "{expected}\n{memo}");
    }
}

const COUNTER_WIT: &str = "package example:counters@1.0.0;
interface counter {
  add: func(amount: u32) -> u32;
}
world counting { export counter; }
";

/// A service implementing a consumed interface is registered under that interface's identity, with
/// the signature its own contract gives it.
#[test]
fn a_native_service_implementing_an_interface_is_named_by_its_identity() {
    let dir = consumed("native-implemented", COUNTER_WIT);
    let module = orb_with(
        options("example:tally@1.0.0", Some(&dir)),
        "mod tally {
            pub mod counter {
                #[service(\"example:counters/counter@1.0.0\")]
                pub struct Counter;
                impl Counter { pub fn add(amount: u32) -> u32 { amount } }
            }
        }",
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let native = native(&module, &["counter"]);
    for expected in [
        ":: std :: format ! (\"{}::{}\" , orb , \"example:counters/counter@1.0.0\")",
        ":: std :: string :: String :: from (super :: __TEMBRA_SIGNATURE_COUNTER)",
        ". method_with (\"add\" ,",
    ] {
        assert!(native.contains(expected), "{expected}\n{native}");
    }
}

/// A method may take the call's `&Context`, anywhere among its parameters and through any path to
/// `Context`: the WIT, the arguments' tuple and the codec leave it out, and the native handle
/// passes its own context there. A component's bridge, derived or implemented, never calls such a
/// method; it reads its parameters, so the host compiles it cleanly. A second `&Context` is
/// refused.
#[test]
fn a_native_method_takes_the_calls_context_outside_the_wit() {
    let module = expanded(
        PACKAGE,
        "mod book {
            pub mod ledger {
                use tembra::Context;
                #[service]
                pub struct Ledger;
                impl Ledger {
                    pub fn owner(context: &Context) -> String { String::new() }
                    pub async fn add(amount: u32, context: &::tembra::Context, label: String) -> u32 { amount }
                }
            }
        }",
    );
    let wit = wit(&module);
    for expected in [
        "owner: func() -> string;",
        "add: async func(amount: u32, label: string) -> u32;",
    ] {
        assert!(wit.contains(expected), "{expected}\n{wit}");
    }
    assert!(!wit.contains("context"), "{wit}");
    let handles = native(&module, &["ledger"]);
    for expected in [
        ". method_with (\"owner\" , | _ , __tembra_context : :: tembra :: Context , () : () | async move { __tembra_context . check () ? ; :: core :: result :: Result :: Ok (Ledger :: owner (& __tembra_context)) } , __TEMBRA_CODEC_OWNER ,)",
        ". method_with (\"add\" , | _ , __tembra_context : :: tembra :: Context , (amount , label ,) : (u32 , String ,) | async move { __tembra_context . check () ? ; :: core :: result :: Result :: Ok (Ledger :: add (amount , & __tembra_context , label) . await) } , __TEMBRA_CODEC_ADD ,)",
        "const __TEMBRA_CODEC_OWNER : :: tembra :: Codec < () , String >",
        "const __TEMBRA_CODEC_ADD : :: tembra :: Codec < (u32 , String ,) , u32 >",
    ] {
        assert!(handles.contains(expected), "{expected}\n{handles}");
    }
    let generated = tokens(&module);
    for expected in [
        "fn owner () -> String { :: core :: unreachable ! (\"`Ledger::owner` takes the call's `&Context`, which only a native host passes\") }",
        "async fn add (amount : u32 , label : String) -> u32 { let _ = amount ; let _ = label ; :: core :: unreachable ! (\"`Ledger::add` takes the call's `&Context`, which only a native host passes\") }",
    ] {
        assert!(generated.contains(expected), "{expected}\n{generated}");
    }
    let dir = consumed("native-context", COUNTER_WIT);
    let module = orb_with(
        options("example:tally@1.0.0", Some(&dir)),
        "mod tally {
            pub mod counter {
                #[service(\"example:counters/counter@1.0.0\")]
                pub struct Counter;
                impl Counter { pub fn add(context: &tembra::Context, amount: u32) -> u32 { amount } }
            }
        }",
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let implemented = native(&module, &["counter"]);
    assert!(
        implemented.contains(
            "(amount ,) : (u32 ,) | async move { __tembra_context . check () ? ; :: core :: result :: Result :: Ok (Counter :: add (& __tembra_context , amount)) }"
        ),
        "{implemented}"
    );
    let generated = tokens(&module);
    assert!(
        generated.contains(
            "fn add (amount : u32) -> u32 { let _ = amount ; :: core :: unreachable ! (\"`Counter::add` takes the call's `&Context`, which only a native host passes\") }"
        ),
        "{generated}"
    );
    assert_eq!(
        refused(
            PACKAGE,
            "mod book {
                pub mod ledger {
                    #[service]
                    pub struct Ledger;
                    impl Ledger { pub fn twice(first: &Context, second: &Context) {} }
                }
            }"
        ),
        "a method takes the call's `&Context` once"
    );
    // A module with a `Context` of its own, a record or a struct it keeps, means that one.
    for declared in [
        "pub struct Context { pub user: String }",
        "pub struct Context(String);",
    ] {
        assert_eq!(
            refused(
                PACKAGE,
                &format!(
                    "mod book {{
                        pub mod ledger {{
                            {declared}
                            #[service]
                            pub struct Ledger;
                            impl Ledger {{ pub fn greet(c: &Context) -> String {{ String::new() }} }}
                        }}
                    }}"
                )
            ),
            "`Ledger::greet` takes `&Context`, and this module declares a `Context` of its own: pass that type owned, as WIT parameters are, or rename it for the method to take the call's `&Context`",
            "{declared}"
        );
    }
}

/// A `pub fn` marked `#[local]` is a method for native callers only: the WIT leaves it out, with
/// the types only it reaches, which need no WIT spelling and stay the author's; the native side
/// registers it with `local_method`, under the name it would have in WIT and with the handle of
/// any method, and writes no codec for it; the component bridges no such function. The marker
/// goes on a `pub fn` of a service, whose other methods, local or portable, take other names, and
/// which keeps a portable one.
#[test]
fn a_local_method_is_registered_natively_and_kept_out_of_the_wit() {
    let module = expanded(
        PACKAGE,
        "mod book {
            pub struct Tape { pub entries: Vec<u32> }
            pub mod ledger {
                use super::Tape;
                #[service]
                pub struct Ledger;
                impl Ledger {
                    pub fn count() -> u32 { 0 }
                    /// Run a callback over a tape.
                    #[local]
                    pub fn apply_each(tape: Tape, operation: Rc<dyn Fn(u32) -> u32>) -> Tape { tape }
                    #[local]
                    pub async fn rewind(context: &Context, label: &'static str) {}
                }
            }
        }",
    );
    let wit = wit(&module);
    assert!(wit.contains("count: func() -> u32;"), "{wit}");
    for absent in ["apply", "callback", "rewind", "tape"] {
        assert!(!wit.contains(absent), "{absent}\n{wit}");
    }
    let handles = native(&module, &["ledger"]);
    for expected in [
        ". method_with (\"count\" ,",
        ". local_method (\"apply-each\" , | _ , __tembra_context : :: tembra :: Context , (tape , operation ,) : (Tape , Rc < dyn Fn (u32) -> u32 > ,) | async move { __tembra_context . check () ? ; :: core :: result :: Result :: Ok (Ledger :: apply_each (tape , operation)) } ,)",
        ". local_method (\"rewind\" , | _ , __tembra_context : :: tembra :: Context , (label ,) : (& 'static str ,) | async move { __tembra_context . check () ? ; Ledger :: rewind (& __tembra_context , label) . await ; :: core :: result :: Result :: Ok (()) } ,)",
    ] {
        assert!(handles.contains(expected), "{expected}\n{handles}");
    }
    for absent in ["__TEMBRA_CODEC_APPLY_EACH", "__TEMBRA_CODEC_REWIND"] {
        assert!(!handles.contains(absent), "{absent}\n{handles}");
    }
    // The client calls a local method as any other, with its documentation.
    for expected in [
        "# [doc = \" Run a callback over a tape.\"] pub async fn apply_each (& self , context : & :: tembra :: Context , tape : Tape , operation : Rc < dyn Fn (u32) -> u32 >) -> :: tembra :: Result < Tape >",
        ". call :: < (Tape , Rc < dyn Fn (u32) -> u32 > ,) , Tape > (context , \"apply-each\" , (tape , operation ,))",
        "pub async fn rewind (& self , context : & :: tembra :: Context , label : & 'static str) -> :: tembra :: Result < () >",
    ] {
        assert!(handles.contains(expected), "{expected}\n{handles}");
    }
    let generated = tokens(&module);
    for expected in [
        "pub struct Tape { pub entries : Vec < u32 > }",
        "Guest for super :: __TembraExports { fn count () -> u32 { Ledger :: count () } }",
    ] {
        assert!(generated.contains(expected), "{expected}\n{generated}");
    }
    for (module, message) in [
        (
            "mod book {
                pub mod ledger {
                    #[service]
                    pub struct Ledger;
                    impl Ledger {
                        pub fn count() -> u32 { 0 }
                        #[local]
                        fn hidden() {}
                    }
                }
            }",
            "#[local] marks a `pub fn` of a #[service] struct",
        ),
        (
            "mod book {
                pub struct Tape;
                impl Tape { #[local] pub fn rewind() {} }
                pub mod ledger {
                    #[service]
                    pub struct Ledger;
                    impl Ledger { pub fn count() -> u32 { 0 } }
                }
            }",
            "#[local] marks a function of a #[service] struct; `Tape` is not one",
        ),
        (
            "mod book {
                #[local]
                pub fn rewind() {}
                pub mod ledger {
                    #[service]
                    pub struct Ledger;
                    impl Ledger { pub fn count() -> u32 { 0 } }
                }
            }",
            "#[local] goes on a function in the impl block of a #[service] struct, not on a free function",
        ),
        // A local method's name is taken among the portable methods' and the other local ones'.
        (
            "mod book {
                pub mod ledger {
                    #[service]
                    pub struct Ledger;
                    impl Ledger {
                        pub fn get_entry(id: u32) -> String { String::new() }
                        #[local]
                        pub fn getEntry(id: u32, cache: Rc<Cache>) -> String { String::new() }
                    }
                }
            }",
            "`Ledger::get_entry` and `Ledger::getEntry` are both `get-entry` in the methods of `Ledger`, where local and portable methods share one namespace; rename one of them",
        ),
        (
            "mod book {
                pub mod ledger {
                    #[service]
                    pub struct Ledger;
                    impl Ledger {
                        pub fn count() -> u32 { 0 }
                        #[local]
                        pub fn rewind_tape() {}
                        #[local]
                        pub fn rewindTape() {}
                    }
                }
            }",
            "`Ledger::rewind_tape` and `Ledger::rewindTape` are both `rewind-tape` in the methods of `Ledger`, where local and portable methods share one namespace; rename one of them",
        ),
        // Its interface is made of the portable ones.
        (
            "mod book {
                pub mod ledger {
                    #[service]
                    pub struct Ledger;
                    impl Ledger { #[local] pub fn rewind() {} }
                }
            }",
            "a service needs at least one portable method, a pub fn without #[local], or a function marked #[create] that declares what its objects run",
        ),
        // It borrows `&self` only where a create builds the object, as a portable one does.
        (
            "mod book {
                pub mod ledger {
                    #[service]
                    pub struct Ledger;
                    impl Ledger {
                        pub fn count() -> u32 { 0 }
                        #[local]
                        pub fn rewind(&self) {}
                    }
                }
            }",
            "`Ledger::rewind` borrows `&self`, which a #[create] builds: give `Ledger` a function marked #[create], or remove self",
        ),
    ] {
        assert_eq!(refused(PACKAGE, module), message);
    }
}

/// With `context`, a native host gets a native `context` in the Orb module, in place of the
/// component's: the kernel interface's types and its functions, which read the call whose method
/// is being polled. Each method's future, local ones too, runs in the scope of its call, which a
/// sub-module's service reaches through `super::`. A module the native side does not cover keeps
/// its `context` beside the `orb()` that answers the refusal, so the author's calls to it compile.
#[test]
fn the_native_context_reads_the_call_each_method_runs_for() {
    let module = orb_with(
        Options {
            context: true,
            ..options(PACKAGE, None)
        },
        "mod book {
            pub mod ledger {
                #[service]
                pub struct Ledger;
                impl Ledger {
                    pub fn count() -> u32 { 0 }
                    #[local]
                    pub fn rewind() {}
                }
            }
            pub mod shelf {
                #[service]
                pub struct Shelf;
                impl Shelf { pub fn size() -> u32 { 0 } }
            }
        }",
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let root = native(&module, &[]);
    for expected in [
        "pub mod context { pub use super :: tembra :: guest :: context :: { Address , Level } ;",
        "pub (crate) fn __scoped < F : :: core :: future :: Future > (context : :: tembra :: Context , future : F ,) -> impl :: core :: future :: Future < Output = F :: Output > {",
        "let principal = context . principal () . unwrap_or_default () ;",
        "pub fn object () -> :: core :: result :: Result < Address , :: tembra :: ContextError > {",
        "pub fn principal () -> :: core :: result :: Result < :: std :: string :: String , :: tembra :: ContextError >",
        "current () ? . context . signal () . is_cancelled ()",
        "pub fn cancel () -> :: core :: result :: Result < () , :: tembra :: ContextError >",
        "pub fn log (level : Level , message : & str) -> :: core :: result :: Result < () , :: tembra :: ContextError >",
    ] {
        assert!(root.contains(expected), "{expected}\n{root}");
    }
    let ledger = native(&module, &["ledger"]);
    for expected in [
        ". method_with (\"count\" , | _ , __tembra_context : :: tembra :: Context , () : () | self :: super :: context :: __scoped (__tembra_context . clone () , async move { __tembra_context . check () ? ; :: core :: result :: Result :: Ok (Ledger :: count ()) }) , __TEMBRA_CODEC_COUNT ,)",
        ". local_method (\"rewind\" , | _ , __tembra_context : :: tembra :: Context , () : () | self :: super :: context :: __scoped (__tembra_context . clone () , async move { __tembra_context . check () ? ; Ledger :: rewind () ; :: core :: result :: Result :: Ok (()) }) ,)",
    ] {
        assert!(ledger.contains(expected), "{expected}\n{ledger}");
    }
    let shelf = native(&module, &["shelf"]);
    assert!(
        shelf.contains("| self :: super :: context :: __scoped (__tembra_context . clone () ,"),
        "{shelf}"
    );
    assert!(!shelf.contains("pub mod context"), "{shelf}");
    let refused = orb_with(
        Options {
            context: true,
            imports: vec![literal("wasi:random/random@0.3.0")],
            ..options(PACKAGE, None)
        },
        "mod book {
            pub mod ledger {
                #[service]
                pub struct Ledger;
                impl Ledger { pub fn count() -> u32 { 0 } }
            }
        }",
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let refused = native(&refused, &[]);
    assert!(
        refused.starts_with(&unsupported(
            "the import of wasi:random/random@0.3.0 is not supported natively yet"
        )),
        "{refused}"
    );
    assert!(refused.contains("pub mod context {"), "{refused}");
}

/// A `#[wit_resource]` struct is `Issuable` as the resource of its service's interface, and its
/// functions are portable methods its module adds to the service: the constructor issues the value
/// it builds into the call's result, whose data is its index there, a method reads its `self` from
/// the call through a `Receiver`, and a static function or a service function whose result holds
/// the resource issues what it returns, also inside a container. Such a function has no local
/// entrypoint, so the service's client calls it portably.
#[test]
fn a_wit_resource_is_issued_natively_and_read_as_self() {
    let module = expanded(
        "example:desk@1.0.0",
        &DESK.replace(
            "pub fn open(n: u32) -> Session { Session::new(n) }",
            "pub fn open(n: u32) -> Session { Session::new(n) }
            pub fn many(n: u32) -> Vec<Session> { Vec::new() }
            pub fn count() -> u32 { 0 }",
        ),
    );
    let native = native(&module, &["sessions"]);
    let issued = "< u32 as :: core :: convert :: From < :: tembra :: portable :: Slot >> :: from (__tembra_result . issue";
    let written = "-> :: core :: result :: Result < :: tembra :: serde_json :: Value , :: std :: string :: String >";
    let issuing = format!("__tembra_result : & mut :: tembra :: portable :: Payload | {written}");
    for expected in [
        "impl :: tembra :: portable :: Issuable for Session { fn nominal () -> :: tembra :: portable :: Nominal { :: tembra :: portable :: Nominal { interface : :: std :: string :: String :: from (\"example:desk/sessions@1.0.0\") , name : :: std :: string :: String :: from (\"session\") , } } }",
        "pub (crate) fn __tembra_service_sessions (orb : & str) -> :: tembra :: Service < () > { const __TEMBRA_CODEC_COUNT",
        "__tembra_resource_session (:: tembra :: Service :: new (:: std :: format ! (\"{}::{}\" , orb , \"example:desk/sessions@1.0.0\")",
        "pub (crate) fn __tembra_resource_session < E : 'static > (service : :: tembra :: Service < E >) -> :: tembra :: Service < E > { service . payload_method (\"[constructor]session\" ,",
        &format!(
            "let (n ,) : (u32 ,) = decode (__tembra_payload . value () . clone ()) . map_err (| message | {{ :: tembra :: Error :: invalid (:: tembra :: core :: Reason :: Arguments , message) }}) ? ; if __tembra_arguments . iter () . any (:: core :: option :: Option :: is_some) {{ return :: core :: result :: Result :: Err (:: tembra :: Error :: invalid (:: tembra :: core :: Reason :: Arguments , \"unused owned argument\")) ; }} __tembra_payload . into_data () ? ; let value = Session :: new (n) ; let encode = | value : Session , {issuing}"
        ),
        &format!(
            "{issued} (value)))) }} ; let mut __tembra_result = :: tembra :: portable :: Payload :: data (:: tembra :: serde_json :: Value :: Null ,) ; let written = encode (value , & mut __tembra_result) . map_err (| message | :: tembra :: Error :: invalid (:: tembra :: core :: Reason :: Result , message)) ? ; __tembra_result . map_value (| _ | :: core :: result :: Result :: Ok (written))"
        ),
        ". payload_method (\"[method]session.get\" , | _ , __tembra_context : :: tembra :: Context , mut __tembra_payload : :: tembra :: portable :: Payload | async move { __tembra_context . check () ? ; let __tembra_receiver = __tembra_payload . receiver :: < Session > () ? ;",
        &format!(
            "let value = __tembra_receiver . with (| __tembra_value | Session :: get (__tembra_value ,)) ? ; let encode = | value : u32 | {written} {{ :: tembra :: serde_json :: to_value (value)"
        ),
        &format!(
            "let value = __tembra_receiver . with (| __tembra_value | Session :: twin (__tembra_value ,)) ? ; let encode = | value : Session , {issuing}"
        ),
        ". payload_method (\"[static]session.make\" ,",
        &format!("let value = Session :: make () ; let encode = | value : Session , {issuing}"),
        ". payload_method (\"open\" , | _ , __tembra_context : :: tembra :: Context , mut __tembra_payload : :: tembra :: portable :: Payload | async move {",
        &format!("let value = Sessions :: open (n) ; let encode = | value : Session , {issuing}"),
        &format!(
            "let value = Sessions :: many (n) ; let encode = | value : Vec < Session > , {issuing}"
        ),
        &format!(
            "value . into_iter () . map (| item | :: core :: result :: Result :: < :: tembra :: serde_json :: Value , :: std :: string :: String > :: Ok (:: tembra :: serde_json :: Value :: from ({issued} (item)))))"
        ),
        ". method_with (\"count\" ,",
        "pub async fn count (& self , context : & :: tembra :: Context) -> :: tembra :: Result < u32 >",
    ] {
        assert!(native.contains(expected), "{expected}\n{native}");
    }
    // A function handing out a resource has no local entrypoint: its client calls it portably.
    for absent in [". method_with (\"open\"", "\"open\" , (n ,)"] {
        assert!(!native.contains(absent), "{absent}\n{native}");
    }
    // With the `context` option, the resource's functions and a function handing it out run in
    // the scope of their call, as a service's methods do.
    let module = orb_with(
        Options {
            context: true,
            ..options("example:desk@1.0.0", None)
        },
        DESK,
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let in_context = self::native(&module, &["sessions"]);
    let scoped = "| self :: super :: context :: __scoped (__tembra_context . clone () , async move { __tembra_context . check () ? ;";
    for function in ["open", "[constructor]session", "[method]session.get"] {
        let receiver = "mut __tembra_payload";
        let expected = format!(
            ". payload_method (\"{function}\" , | _ , __tembra_context : :: tembra :: Context , {receiver} : :: tembra :: portable :: Payload {scoped}"
        );
        assert!(in_context.contains(&expected), "{expected}\n{in_context}");
    }
}

/// A native caller's typed calls of a WIT resource: the resource's handle type, `SessionHandle`,
/// owns an `Owned` handle and has one async method per method of the resource, which takes the
/// call's context first and calls the method through the handle; the service's client gets the
/// constructor, `new_session`, and the static functions, `session_make`, and calls a function
/// handing the resource out portably. Each answers a bare resource as its handle, from the `Owned`
/// handle the call delivers, and nested ones from the `Delivered` result, each handle at the index
/// the value names.
#[test]
fn a_wit_resource_gets_a_typed_handle_and_client_calls() {
    let module = expanded(
        "example:desk@1.0.0",
        &DESK.replace(
            "pub fn open(n: u32) -> Session { Session::new(n) }",
            "pub fn open(n: u32) -> Session { Session::new(n) }
            pub fn many(n: u32) -> (Vec<Session>, u32) { (Vec::new(), n) }",
        ),
    );
    let native = native(&module, &["sessions"]);
    let arguments = "let __tembra_arguments = __tembra_encode () . map_err (| message | { :: tembra :: Error :: invalid (:: tembra :: core :: Reason :: Arguments , message) }) ? ;";
    let wrapped = "< super :: sessions :: SessionHandle as :: core :: convert :: TryFrom < :: tembra :: portable :: Owned >> :: try_from";
    for expected in [
        "pub struct SessionHandle { owned : :: tembra :: portable :: Owned , }",
        "# [doc = \" The number.\"] pub async fn get (& self , context : & :: tembra :: Context) -> :: tembra :: Result < u32 > {",
        arguments,
        "let __tembra_value = self . owned . call_portable :: < _ , :: tembra :: serde_json :: Value > (context , \"[method]session.get\" , __tembra_arguments) . await ? ;",
        "pub async fn twin (& self , context : & :: tembra :: Context) -> :: tembra :: Result < super :: sessions :: SessionHandle > {",
        &format!(
            "{wrapped} (self . owned . call_portable :: < _ , :: tembra :: portable :: Owned > (context , \"[method]session.twin\" , __tembra_arguments) . await ?)"
        ),
        // A handle of another resource type comes back as the error, still open.
        "impl :: core :: convert :: TryFrom < :: tembra :: portable :: Owned > for SessionHandle { type Error = :: tembra :: portable :: Owned ;",
        "if * owned . nominal () != < Session as :: tembra :: portable :: Issuable > :: nominal () { return :: core :: result :: Result :: Err (owned) ; }",
        "impl :: core :: convert :: From < SessionHandle > for :: tembra :: portable :: Owned {",
        "impl super :: sessions :: SessionsClient { # [doc = \" A new `Session`, from its constructor, as its handle.\"] pub async fn new_session (& self , context : & :: tembra :: Context , n : u32) -> :: tembra :: Result < super :: sessions :: SessionHandle > {",
        ":: tembra :: serde_json :: Value :: Array (:: std :: vec ! [:: tembra :: serde_json :: to_value (n) . map_err (| error | error . to_string ()) ?] ,)",
        &format!(
            "{wrapped} (self . reference . call_portable :: < _ , :: tembra :: portable :: Owned > (context , \"[constructor]session\" , __tembra_arguments) . await ?)"
        ),
        "pub async fn session_make (& self , context : & :: tembra :: Context) -> :: tembra :: Result < super :: sessions :: SessionHandle > {",
        "pub async fn open (& self , context : & :: tembra :: Context , n : u32) -> :: tembra :: Result < super :: sessions :: SessionHandle > {",
        "pub async fn many (& self , context : & :: tembra :: Context , n : u32) -> :: tembra :: Result < (:: std :: vec :: Vec < super :: sessions :: SessionHandle > , u32 ,) > {",
        "let __tembra_delivered = self . reference . call_portable :: < _ , :: tembra :: portable :: Delivered > (context , \"many\" , __tembra_arguments) . await ? ;",
        ". and_then (| index : usize | __tembra_owned . get_mut (index)) . and_then (:: core :: option :: Option :: take)",
        ". collect :: < :: core :: result :: Result < :: std :: vec :: Vec < _ > , :: std :: string :: String >> ()",
        "if __tembra_owned . iter () . any (:: core :: option :: Option :: is_some) {",
    ] {
        assert!(native.contains(expected), "{expected}\n{native}");
    }
    // A resource in a sub-module of its service's module: its handle sits there, and so do the
    // client's calls of its constructor, on the client of the service's module.
    let module = expanded(
        "example:desk@1.0.0",
        "mod desk {
            pub mod sessions {
                #[service]
                pub struct Sessions;
                impl Sessions {
                    pub fn open(n: u32) -> kinds::Session { kinds::Session::new(n) }
                }
                pub mod kinds {
                    #[wit_resource]
                    pub struct Session { n: u32 }
                    impl Session {
                        #[constructor]
                        pub fn new(n: u32) -> Session { Session { n } }
                        pub fn get(&self) -> u32 { self.n }
                    }
                }
            }
        }",
    );
    let sessions = self::native(&module, &["sessions"]);
    assert!(
        sessions.contains("pub async fn open (& self , context : & :: tembra :: Context , n : u32) -> :: tembra :: Result < super :: sessions :: kinds :: SessionHandle > {"),
        "{sessions}"
    );
    let kinds = self::native(&module, &["sessions", "kinds"]);
    for expected in [
        "pub struct SessionHandle {",
        "impl super :: super :: sessions :: SessionsClient { # [doc = \" A new `Session`, from its constructor, as its handle.\"] pub async fn new_session (& self , context : & :: tembra :: Context , n : u32) -> :: tembra :: Result < super :: super :: sessions :: kinds :: SessionHandle > {",
    ] {
        assert!(kinds.contains(expected), "{expected}\n{kinds}");
    }
}

/// The client of a service names each function of its interface, and the constructor and static
/// functions of each of its resources, `new_<resource>` and `<resource>_<function>`: two methods of
/// one name, which the compiler would refuse as one method defined twice, are refused natively,
/// naming both, a function of the service and a resource's, or the functions of two resources. A
/// component build, which has no client, takes them.
#[test]
fn the_native_client_refuses_two_methods_of_one_name() {
    // The constructor of `Kind` and the static function `kind` of `New`.
    let two = "mod desk {
        pub mod sessions {
            #[wit_resource]
            pub struct Kind { n: u32 }
            impl Kind {
                #[constructor]
                pub fn new(n: u32) -> Kind { Kind { n } }
                pub fn get(&self) -> u32 { self.n }
            }
            #[wit_resource]
            pub struct New { n: u32 }
            impl New {
                pub fn kind() -> u32 { 0 }
                pub fn get(&self) -> u32 { self.n }
            }
            #[service]
            pub struct Sessions;
            impl Sessions {
                pub fn open(n: u32) -> New { New { n } }
            }
        }
    }";
    for (module, message) in [
        (
            DESK.replace(
                "pub fn open(n: u32) -> Session { Session::new(n) }",
                "pub fn open(n: u32) -> Session { Session::new(n) }
                pub fn new_session(n: u32) -> u32 { n }",
            ),
            "the client of `Sessions` would name both the function `Sessions::new_session` and the constructor of `Session` `new_session`; rename one of them",
        ),
        (
            DESK.replace(
                "pub fn open(n: u32) -> Session { Session::new(n) }",
                "pub fn open(n: u32) -> Session { Session::new(n) }
                pub fn session_make() -> u32 { 0 }",
            ),
            "the client of `Sessions` would name both the function `Sessions::session_make` and the static function `Session::make` `session_make`; rename one of them",
        ),
        (
            two.to_owned(),
            "the client of `Sessions` would name both the constructor of `Kind` and the static function `New::kind` `new_kind`; rename one of them",
        ),
    ] {
        let module = orb_with(options("example:desk@1.0.0", None), &module)
            .unwrap_or_else(|error| panic!("{message}: {error}"));
        assert_eq!(native(&module, &[]), unsupported(message), "{message}");
        assert!(wit(&module).starts_with("package "), "{message}");
    }
}

/// A native-only service whose create builds its objects may have no method of its own; a WIT
/// resource of its interface still makes that interface one a contract plans, so the service has
/// a signature, as one with methods does.
#[test]
fn a_service_with_only_a_resource_has_a_signature() {
    let module = orb_with(
        options("example:desk@1.0.0", None),
        "mod desk {
            #[inputs]
            pub struct Inputs { pub n: u32 }
            pub mod sessions {
                use super::Inputs;
                use tembra::Declaration;
                #[wit_resource]
                pub struct Session { n: u32 }
                impl Session {
                    #[constructor]
                    pub fn new(n: u32) -> Session { Session { n } }
                    pub fn get(&self) -> u32 { self.n }
                }
                #[service]
                pub struct Sessions { n: u32 }
                impl Sessions {
                    #[create]
                    fn create(inputs: &Inputs, declaration: &Declaration) -> tembra::Result<Self> {
                        Ok(Self { n: inputs.n })
                    }
                }
            }
        }",
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let generated = tokens(&module);
    assert!(
        generated.contains("pub const __TEMBRA_SIGNATURE_SESSIONS : & str ="),
        "{generated}"
    );
    let native = native(&module, &["sessions"]);
    assert!(
        native.contains("__tembra_resource_session (:: tembra :: Service :: new (:: std :: format ! (\"{}::{}\" , orb , \"example:desk/sessions@1.0.0\") , { move | declaration : :: tembra :: Declaration | { let __tembra_built = Sessions :: create (& inputs , & declaration) ? ; :: core :: result :: Result :: Ok (__tembra_built) } }) . signature (:: core :: option :: Option :: Some (:: std :: string :: String :: from (super :: __TEMBRA_SIGNATURE_SESSIONS))) . contract (\"example:desk/sessions@1.0.0\" , super :: __TEMBRA_CONTRACT))"),
        "{native}"
    );
}

/// Owned native arguments use the same linear payload slots for functions and resource members.
#[test]
fn native_functions_consume_owned_resources() {
    for (from, to, method) in [
        (
            "pub fn open(n: u32) -> Session { Session::new(n) }",
            "pub fn open(n: u32) -> Session { Session::new(n) } pub fn close(session: Session) -> u32 { session.n }",
            "close",
        ),
        (
            "pub fn open(n: u32) -> Session { Session::new(n) }",
            "pub fn open(n: u32) -> Session { Session::new(n) } pub fn close_all(sessions: Vec<Session>) {}",
            "close-all",
        ),
        (
            "pub fn get(&self) -> u32 { self.n }",
            "pub fn get(&self) -> u32 { self.n } pub fn merge(&self, other: Session) -> u32 { self.n + other.n }",
            "[method]session.merge",
        ),
        (
            "pub fn new(n: u32) -> Session { Session { n } }",
            "pub fn new(n: u32, from: Option<Session>) -> Session { Session { n } }",
            "[constructor]session",
        ),
    ] {
        let module = expanded("example:desk@1.0.0", &DESK.replace(from, to));
        let generated = native(&module, &["sessions"]);
        assert!(
            generated.contains(&format!(". payload_method (\"{method}\"")),
            "{generated}"
        );
        assert!(
            generated.contains("__tembra_payload . receive :: < Session > (moved)"),
            "{generated}"
        );
        assert!(
            generated.contains("__tembra_input . attach_argument"),
            "{generated}"
        );
        assert!(!generated.contains("\"native\""), "{generated}");
    }
}

/// Authored resource records still require generated component handle types.
#[test]
fn the_native_side_refuses_a_resource_it_cannot_carry() {
    let source = DESK.replace(
        "pub fn open(n: u32) -> Session { Session::new(n) }",
        "pub fn open(n: u32) -> Session { Session::new(n) } pub fn lend(n: u32) -> Lease { todo!() } } pub struct Lease { pub session: Session, pub count: u32 } impl Sessions {",
    );
    let module = expanded("example:desk@1.0.0", &source);
    let message = "the field `session` of `Lease` is `Session`, a resource; a record or a variant holding a resource is component-only, since the native boundary carries a resource beside the data, as a handle, never inside the JSON of a record: to return the resource natively too, return it in a tuple beside the data, such as `-> (Session, String)`";
    assert_eq!(native(&module, &[]), unsupported(message));
    assert!(wit(&module).starts_with("package "));
}

/// An `async` method of a WIT resource borrows its `self` natively from the guard its call's
/// receiver gives, held for the whole of the method's future, so the value stays the method's
/// across its awaits; the WIT keeps the method `async`.
#[test]
fn an_async_method_of_a_wit_resource_holds_its_self_natively() {
    let module = expanded(
        "example:desk@1.0.0",
        &DESK.replace(
            "pub fn get(&self) -> u32 { self.n }",
            "pub fn get(&self) -> u32 { self.n }
            pub async fn later(&self, by: u32) -> u32 { self.n + by }",
        ),
    );
    assert!(
        wit(&module).contains("    later: async func(by: u32) -> u32;\n"),
        "{}",
        wit(&module)
    );
    let native = native(&module, &["sessions"]);
    for expected in [
        ". payload_method (\"[method]session.later\" , | _ , __tembra_context : :: tembra :: Context , mut __tembra_payload : :: tembra :: portable :: Payload | async move { __tembra_context . check () ? ; let __tembra_receiver = __tembra_payload . receiver :: < Session > () ? ;",
        "let value = { let __tembra_self = __tembra_receiver . guard () ? ; Session :: later (& * __tembra_self , by) . await } ;",
        // A synchronous method still reads its `self` only while it runs.
        "let value = __tembra_receiver . with (| __tembra_value | Session :: get (__tembra_value ,)) ? ;",
    ] {
        assert!(native.contains(expected), "{expected}\n{native}");
    }
}

/// A state natively: the service that owns it registers its contract once. Its factory runs the
/// create first, outside every call, and declares the default value when the create declared no
/// state. Each method's future, local ones too, the futures of a function issuing a WIT resource
/// and of that resource's functions, and those of every other service of the module run in the
/// scope of their call, where the state's `read` and `update` ask the call's context for the
/// handle. The component's `read` and `update`, over the bindings' import, are a component
/// build's only, and a native host gets its own in the same module, which the state's accessors
/// call in both.
#[test]
fn the_factory_of_its_service_declares_a_state_natively() {
    let module = expanded(
        PACKAGE,
        "mod book {
            #[inputs]
            pub struct Inputs { pub title: String }
            pub mod ledger {
                #[state]
                pub struct Total { pub sum: u32 }
                #[service]
                pub struct Ledger;
                impl Ledger {
                    pub fn count() -> u32 { Total::read().sum }
                    pub fn issue() -> Ticket { Ticket }
                }
                #[wit_resource]
                pub struct Ticket;
                impl Ticket {
                    #[constructor]
                    pub fn new() -> Self { Ticket }
                    pub fn sum(&self) -> u32 { Total::read().sum }
                }
            }
            pub mod shelf {
                #[service]
                pub struct Shelf;
                impl Shelf { pub fn size() -> u32 { 0 } }
            }
            pub mod notes {
                pub mod kept {
                    #[state(version = 2)]
                    pub struct Kept { pub count: u32 }
                    impl Kept {
                        #[validate]
                        fn bounded(&self) -> Result<(), String> { Ok(()) }
                    }
                }
                #[service]
                pub struct Notes { title: String }
                impl Notes {
                    #[create]
                    fn create(inputs: &super::Inputs, declaration: &Declaration) -> tembra::Result<Self> {
                        Ok(Self { title: inputs.title.clone() })
                    }
                    pub fn title(&self) -> String { self.title.clone() }
                    #[local]
                    pub fn kept() -> u32 { kept::Kept::read().count }
                }
            }
        }",
    );
    let ledger = native(&module, &["ledger"]);
    for expected in [
        "pub (crate) fn __tembra_service_ledger (orb : & str) -> :: tembra :: Service < () >",
        "let __tembra_state_contract = :: tembra :: StateContract :: new (super :: __TEMBRA_CONTRACT , \"example:book/ledger@1.0.0\" , \"example:book/state-ledger@1.0.0\" , \"example:book/state-ledger-init@1.0.0\" , 1u32 ,) ;",
        "move | declaration : :: tembra :: Declaration | { REFUSAL let __tembra_built = () ; if ! declaration . has_state () { declaration . state (< super :: ledger :: Total as :: core :: default :: Default > :: default ()) ? ; } :: core :: result :: Result :: Ok (__tembra_built) }",
        ":: core :: result :: Result :: Ok (contract) => service . state :: < super :: ledger :: Total > (contract) ,",
        ". method_with (\"count\" , move | _ , __tembra_context : :: tembra :: Context , () : () | self :: super :: __tembra_state :: scoped (:: core :: option :: Option :: Some (__tembra_context . clone ()) , async move { __tembra_context . check () ? ; :: core :: result :: Result :: Ok (Ledger :: count ()) }) , __TEMBRA_CODEC_COUNT ,)",
        ". payload_method (\"issue\" , move | _ , __tembra_context : :: tembra :: Context , mut __tembra_payload : :: tembra :: portable :: Payload | self :: super :: __tembra_state :: scoped (:: core :: option :: Option :: Some (__tembra_context . clone ()) , async move {",
        "pub (crate) fn __tembra_resource_ticket < E : 'static > (service : :: tembra :: Service < E >) -> :: tembra :: Service < E >",
        ". payload_method (\"[constructor]ticket\" , move | _ , __tembra_context : :: tembra :: Context , mut __tembra_payload : :: tembra :: portable :: Payload | self :: super :: __tembra_state :: scoped (:: core :: option :: Option :: Some (__tembra_context . clone ()) , async move {",
        ". payload_method (\"[method]ticket.sum\" , move | _ , __tembra_context : :: tembra :: Context , mut __tembra_payload : :: tembra :: portable :: Payload | self :: super :: __tembra_state :: scoped (:: core :: option :: Option :: Some (__tembra_context . clone ()) , async move {",
    ] {
        let expected = expected.replace("REFUSAL ", REFUSAL);
        assert!(ledger.contains(&expected), "{expected}\n{ledger}");
    }
    // A service without state still runs in the scope of its call: its state accessors answer
    // `Outside` there.
    let shelf = native(&module, &["shelf"]);
    for expected in [
        "pub (crate) fn __tembra_service_shelf (orb : & str) -> :: tembra :: Service < () >",
        ". method_with (\"size\" , move | _ , __tembra_context : :: tembra :: Context , () : () | self :: super :: __tembra_state :: scoped (:: core :: option :: Option :: Some (__tembra_context . clone ()) , async move { __tembra_context . check () ? ; :: core :: result :: Result :: Ok (Shelf :: size ()) }) , __TEMBRA_CODEC_SIZE ,)",
    ] {
        assert!(shelf.contains(expected), "{expected}\n{shelf}");
    }
    let notes = native(&module, &["notes"]);
    for expected in [
        "-> :: tembra :: Service < Notes >",
        "let __tembra_state_contract = :: tembra :: StateContract :: new (super :: __TEMBRA_CONTRACT , \"example:book/notes@1.0.0\" , \"example:book/state-notes@1.0.0\" , \"example:book/state-notes-init@1.0.0\" , 2u32 ,) ;",
        // The create runs first, outside every call, and may declare the state itself.
        "move | declaration : :: tembra :: Declaration | { REFUSAL let __tembra_built = self :: super :: __tembra_state :: outside (|| Notes :: create (& inputs , & declaration)) ? ; if ! declaration . has_state () { declaration . state (< super :: notes :: kept :: Kept as :: core :: default :: Default > :: default ()) ? ; } :: core :: result :: Result :: Ok (__tembra_built) }",
        ". method_with (\"title\" , move | __tembra_self : :: std :: rc :: Rc < Notes > , __tembra_context : :: tembra :: Context , () : () | self :: super :: __tembra_state :: scoped (:: core :: option :: Option :: Some (__tembra_context . clone ()) , async move { __tembra_context . check () ? ; :: core :: result :: Result :: Ok (Notes :: title (& * __tembra_self)) }) , __TEMBRA_CODEC_TITLE ,)",
        ". local_method (\"kept\" , move | _ , __tembra_context : :: tembra :: Context , () : () | self :: super :: __tembra_state :: scoped (:: core :: option :: Option :: Some (__tembra_context . clone ()) , async move { __tembra_context . check () ? ; :: core :: result :: Result :: Ok (Notes :: kept ()) }) ,)",
    ] {
        let expected = expected.replace("REFUSAL ", REFUSAL);
        assert!(notes.contains(&expected), "{expected}\n{notes}");
    }
    let generated = tokens(&module);
    assert!(
        generated.contains("pub (crate) fn __tembra_state_guest_read () -> :: core :: result :: Result < Self , :: tembra :: StateError >"),
        "{generated}"
    );
    let state = native(&module, &["__tembra_state"]);
    for expected in [
        "pub (crate) fn scoped < F : :: core :: future :: Future > (context : :: core :: option :: Option < :: tembra :: Context > , future : F ,) -> impl :: core :: future :: Future < Output = F :: Output > {",
        "pub (crate) fn outside < T > (run : impl :: core :: ops :: FnOnce () -> T) -> T {",
        "pub fn read < T : :: tembra :: WitState > () -> :: core :: result :: Result < T , :: tembra :: StateError > {",
        "pub fn update < T : :: tembra :: WitState > (change : impl :: core :: ops :: FnOnce (& mut T) ,) -> :: core :: result :: Result < () , :: tembra :: StateError > {",
        "let state = context . state :: < T > () . map_err (| _ | :: tembra :: StateError :: Outside) ? ;",
        "state . update (& context , change) . map (| _ | ()) . map_err (refused)",
    ] {
        assert!(state.contains(expected), "{expected}\n{state}");
    }
}

/// The refusal of a state contract that each factory of a stateful service returns first.
const REFUSAL: &str = "if let :: core :: option :: Option :: Some (error) = & __tembra_state_refusal { return :: core :: result :: Result :: Err (error . clone ()) ; } ";

/// The resources of the Orb's root natively: `orb_named` builds a table of them for the Orb, which
/// the Orb's create fills, declaring each with its version, its dependencies, none here, `#[open]`,
/// whose scope reaches the table, and `#[close]` before the `#[root]` runs, and which every service
/// takes, and hands the functions of its WIT resources;
/// each method's future, local ones too, and each of those functions', runs in the scope of its
/// Orb, where the resources' `with` reaches the table, in a sub-module through `super::`, once the
/// scope has found no resource the host keeps as a value of another Rust type, which the runtime
/// refuses and the call answers. The component's `with`, over its slot and the bindings' import,
/// is a component build's only, and a native host gets its own in the component's
/// `__tembra_resource`.
#[test]
fn the_orbs_create_declares_its_root_resources_natively() {
    let module = expanded(
        PACKAGE,
        "mod book {
            #[inputs]
            pub struct Inputs { pub title: String }
            #[root]
            fn shelves(inputs: &Inputs, declaration: &Declaration) -> tembra::Result<u32> { Ok(0) }
            #[resource]
            pub struct Counts { pub seen: u32 }
            impl Counts {
                #[open]
                fn open() -> Self { Counts { seen: 0 } }
                #[close]
                fn close(self) {}
            }
            pub mod ledger {
                use super::Counts;
                #[service]
                pub struct Ledger;
                impl Ledger {
                    pub fn count() -> u32 { Counts::with(|counts| counts.seen) }
                    #[local]
                    pub fn rewind() {}
                }
                #[wit_resource]
                pub struct Ticket;
                impl Ticket {
                    #[constructor]
                    pub fn new() -> Self { Ticket }
                    pub fn seen(&self) -> u32 { Counts::with(|counts| counts.seen) }
                }
            }
            pub mod banner {
                #[resource(version = 2)]
                pub struct Banner { pub text: String }
                impl Banner {
                    #[open]
                    pub fn open() -> Self { Banner { text: String::new() } }
                }
            }
            pub mod shelf {
                #[service]
                pub struct Shelf;
                impl Shelf { pub fn size() -> u32 { 0 } }
            }
        }",
    );
    let root = native(&module, &[]);
    for expected in [
        "let resources = :: std :: rc :: Rc :: new (< self :: __tembra_resource :: Resources as :: core :: default :: Default > :: default () ,) ;",
        ". create ({ let inputs = :: std :: rc :: Rc :: clone (& inputs) ; let resources = :: std :: rc :: Rc :: clone (& resources) ; move | declaration | { resources . declare (& declaration) ? ; self :: __TembraRegistry :: < 0 > :: __tembra_root (& inputs , & declaration) } })",
        ". service (self :: __TembraRegistry :: < 1 > :: __tembra_service_ledger (name , & resources)) . service (self :: __TembraRegistry :: < 3 > :: __tembra_service_shelf (name , & resources))",
    ] {
        assert!(root.contains(expected), "{expected}\n{root}");
    }
    let ledger = native(&module, &["ledger"]);
    for expected in [
        "pub (crate) fn __tembra_service_ledger (orb : & str , resources : & :: std :: rc :: Rc < self :: super :: __tembra_resource :: Resources >) -> :: tembra :: Service < () >",
        ". method_with (\"count\" , { let __tembra_resources = :: std :: rc :: Rc :: clone (resources) ; move | _ , __tembra_context : :: tembra :: Context , () : () | self :: super :: __tembra_resource :: scoped (:: std :: rc :: Rc :: clone (& __tembra_resources) , async move { __tembra_context . check () ? ; :: core :: result :: Result :: Ok (Ledger :: count ()) }) } , __TEMBRA_CODEC_COUNT ,)",
        ". local_method (\"rewind\" , { let __tembra_resources = :: std :: rc :: Rc :: clone (resources) ; move | _ , __tembra_context : :: tembra :: Context , () : () | self :: super :: __tembra_resource :: scoped (:: std :: rc :: Rc :: clone (& __tembra_resources) , async move { __tembra_context . check () ? ; Ledger :: rewind () ; :: core :: result :: Result :: Ok (()) }) } ,)",
        ", resources)",
        "pub (crate) fn __tembra_resource_ticket < E : 'static > (service : :: tembra :: Service < E > , resources : & :: std :: rc :: Rc < self :: super :: __tembra_resource :: Resources >) -> :: tembra :: Service < E >",
        ". payload_method (\"[method]ticket.seen\" , { let __tembra_resources = :: std :: rc :: Rc :: clone (resources) ; move | _ , __tembra_context : :: tembra :: Context , mut __tembra_payload : :: tembra :: portable :: Payload | self :: super :: __tembra_resource :: scoped (:: std :: rc :: Rc :: clone (& __tembra_resources) , async move {",
    ] {
        assert!(ledger.contains(expected), "{expected}\n{ledger}");
    }
    let shelf = native(&module, &["shelf"]);
    for expected in [
        "resources : & :: std :: rc :: Rc < self :: super :: __tembra_resource :: Resources >",
        "| self :: super :: __tembra_resource :: scoped (:: std :: rc :: Rc :: clone (& __tembra_resources) ,",
    ] {
        assert!(shelf.contains(expected), "{expected}\n{shelf}");
    }
    let generated = tokens(&module);
    assert!(
        generated.contains(":: tembra :: __guest ! { impl Counts { # [doc = \" Use the resource `counts` of this Orb's root, opened by the kernel at activation; the kernel confirms it is open, the value lives in this component.\"] pub fn with < R > (use_ : impl :: core :: ops :: FnOnce (& mut Self) -> R ,) -> :: core :: result :: Result < R , :: tembra :: ResourceError > { self :: tembra :: guest :: resources :: read (\"counts\") . map_err (__tembra_resource :: refused) ? ;"),
        "{generated}"
    );
    let resources = native(&module, &["__tembra_resource"]);
    for expected in [
        "pub struct Resources { counts : :: core :: cell :: OnceCell < :: tembra :: Resource < Slot < super :: Counts >> > , banner : :: core :: cell :: OnceCell < :: tembra :: Resource < Slot < super :: banner :: Banner >> > , }",
        "let dependencies = [] ; let table = :: std :: rc :: Rc :: downgrade (self) ; let closing = :: std :: rc :: Weak :: clone (& table) ; let resource = declaration . resource_async (\"counts\" , 1u32 , & dependencies , move | __tembra_context | { :: std :: boxed :: Box :: pin (in_context (__tembra_context , async move { let _entered = table . upgrade () . map (Entered :: enter) ; let slot = Slot :: new () ; slot . open (super :: Counts :: open ()) . map_err (| error | { :: tembra :: Error :: invalid (:: tembra :: core :: Reason :: Resource , error) }) ? ; :: core :: result :: Result :: Ok (slot) })) } , move | slot , __tembra_context | { :: std :: boxed :: Box :: pin (in_context (__tembra_context , async move { let _entered = closing . upgrade () . map (Entered :: enter) ; if let :: core :: option :: Option :: Some (value) = slot . close () { value . close () ; } :: core :: result :: Result :: Ok (()) })) } ,) ? ; let _ = self . counts . set (resource) ;",
        "let dependencies = [] ; let table = :: std :: rc :: Rc :: downgrade (self) ; let closing = :: std :: rc :: Weak :: clone (& table) ; let resource = declaration . resource_async (\"counts\" , 1u32 , & dependencies , move | __tembra_context | { :: std :: boxed :: Box :: pin (in_context (__tembra_context , async move { let _entered = table . upgrade () . map (Entered :: enter) ; let slot = Slot :: new () ; slot . open (super :: Counts :: open ()) . map_err (| error | { :: tembra :: Error :: invalid (:: tembra :: core :: Reason :: Resource , error) }) ? ; :: core :: result :: Result :: Ok (slot) })) } , move | slot , __tembra_context | { :: std :: boxed :: Box :: pin (in_context (__tembra_context , async move { let _entered = closing . upgrade () . map (Entered :: enter) ; if let :: core :: option :: Option :: Some (value) = slot . close () { value . close () ; } :: core :: result :: Result :: Ok (()) })) } ,) ? ; let _ = self . counts . set (resource) ; let dependencies = [] ; let table = :: std :: rc :: Rc :: downgrade (self) ; let closing = :: std :: rc :: Weak :: clone (& table) ; let resource = declaration . resource_async (\"banner\" , 2u32 , & dependencies , move | __tembra_context | { :: std :: boxed :: Box :: pin (in_context (__tembra_context , async move { let _entered = table . upgrade () . map (Entered :: enter) ; let slot = Slot :: new () ; slot . open (super :: banner :: Banner :: open ()) . map_err (| error | { :: tembra :: Error :: invalid (:: tembra :: core :: Reason :: Resource , error) }) ? ; :: core :: result :: Result :: Ok (slot) })) } , move | slot , __tembra_context | { :: std :: boxed :: Box :: pin (in_context (__tembra_context , async move { let _entered = closing . upgrade () . map (Entered :: enter) ; slot . close () ; :: core :: result :: Result :: Ok (()) })) } ,) ? ; let _ = self . banner . set (resource) ;",
        "fn typed (& self) -> :: tembra :: Result < () > { if let :: core :: option :: Option :: Some (error) = self . counts . get () . and_then (| resource | resource . value () . err ()) . filter (| error | error . reason == :: tembra :: core :: Reason :: RustType . as_str ()) { return :: core :: result :: Result :: Err (error) ; } if let :: core :: option :: Option :: Some (error) = self . banner . get () . and_then (| resource | resource . value () . err ()) . filter (| error | error . reason == :: tembra :: core :: Reason :: RustType . as_str ()) { return :: core :: result :: Result :: Err (error) ; } :: core :: result :: Result :: Ok (()) }",
        "pub (crate) fn scoped < T , F : :: core :: future :: Future < Output = :: tembra :: Result < T >> > (resources : :: std :: rc :: Rc < Resources > , future : F ,) -> impl :: core :: future :: Future < Output = :: tembra :: Result < T >> { let mut future = :: std :: boxed :: Box :: pin (future) ; async move { resources . typed () ? ; :: core :: future :: poll_fn (| cx | {",
        "impl super :: Counts {",
        "pub fn with < R > (use_ : impl :: core :: ops :: FnOnce (& mut Self) -> R ,) -> :: core :: result :: Result < R , :: tembra :: ResourceError > { let slot = current () . ok_or (:: tembra :: ResourceError :: Outside) ? . counts . get () . and_then (| resource | resource . value () . ok ()) . ok_or (:: tembra :: ResourceError :: Closed) ? ; slot . with (use_) }",
    ] {
        assert!(resources.contains(expected), "{expected}\n{resources}");
    }
}

/// An `#[open]` returning `Result<Self, E>`, or an alias of `Result` with one type argument: a
/// component's `open` answers the error's `Display` text, which the worker words as "the resource
/// `name` did not open: ..", and the native opener fails with the same words and
/// `unavailable/resource`; an `#[open]` returning `Self`, or a path to its struct, opens as before.
#[test]
fn an_open_returning_a_result_fails_with_its_error_both_ways() {
    let module = expanded(
        PACKAGE,
        "mod kiln {
            #[resource]
            pub struct Fire { pub heat: u32 }
            impl Fire {
                #[open]
                pub fn open() -> Result<Self, String> { Err(String::new()) }
            }
            #[resource]
            pub struct Wood { pub logs: u32 }
            impl Wood {
                #[open]
                pub fn open() -> super::kiln::Wood { Wood { logs: 0 } }
            }
            #[resource]
            pub struct Ash { pub grams: u32 }
            impl Ash {
                #[open]
                pub fn open() -> std::io::Result<self::Ash> { Ok(Ash { grams: 0 }) }
            }
            pub mod hearth {
                #[service]
                pub struct Hearth;
                impl Hearth { pub fn heat() -> u32 { 0 } }
            }
        }",
    );
    let generated = tokens(&module);
    for expected in [
        "\"fire\" => match Fire :: open () { :: core :: result :: Result :: Ok (value) => { __TEMBRA_RESOURCE_FIRE . open (value) } :: core :: result :: Result :: Err (error) => :: core :: result :: Result :: Err (__tembra_resource :: ToString :: to_string (& error)) , }",
        "\"wood\" => { __TEMBRA_RESOURCE_WOOD . open (Wood :: open ()) }",
        "\"ash\" => match Ash :: open () {",
    ] {
        assert!(generated.contains(expected), "{expected}\n{generated}");
    }
    let resources = native(&module, &["__tembra_resource"]);
    for expected in [
        "slot . open (match super :: Fire :: open () { :: core :: result :: Result :: Ok (value) => value , :: core :: result :: Result :: Err (error) => { return :: core :: result :: Result :: Err (:: tembra :: Error :: new (:: tembra :: core :: Code :: Unavailable , :: tembra :: core :: Reason :: Resource , :: std :: format ! (\"the resource `fire` did not open: {}\" , :: std :: string :: ToString :: to_string (& error)) ,)) ; } }) . map_err (| error | { :: tembra :: Error :: invalid (:: tembra :: core :: Reason :: Resource , error) }) ? ;",
        "slot . open (super :: Wood :: open ()) . map_err (| error | { :: tembra :: Error :: invalid (:: tembra :: core :: Reason :: Resource , error) }) ? ;",
        "slot . open (match super :: Ash :: open () {",
    ] {
        assert!(resources.contains(expected), "{expected}\n{resources}");
    }
}

/// A `#[resource]` in a service's module is a resource of each object of the service: the world
/// exports `service-resources-init`, whose `declare` lists the service's resources, after the root's
/// ones they depend on, by the service's interface, and whose `open` keeps the object's value in a
/// table under the handle it answers, which `with` reads back through the kernel; a root resource
/// keeps its slot. Natively, the service's factory declares the object's resources on its
/// declaration, after the root's and the object's earlier ones they depend on, and keeps their
/// table beside the environment, which each method's scope sets for `with`. A root resource
/// depending on a service's, a service's depending on another service's, and two resources of one
/// name are errors on the name.
#[test]
fn a_resource_in_a_service_module_belongs_to_each_object_of_the_service() {
    let dock = |mooring: &str, berth: &str| {
        format!(
            "mod dock {{
                #[resource]
                pub struct Harbor {{ pub berths: u32 }}
                impl Harbor {{
                    #[open]
                    pub fn open() -> Harbor {{ Harbor {{ berths: 0 }} }}
                }}
                pub mod ship {{
                    use super::Harbor;
                    #[service]
                    pub struct Ship;
                    impl Ship {{ pub fn berth() -> u32 {{ Mooring::with(|mooring| mooring.berth) }} }}
                    {mooring}
                    pub struct Mooring {{ pub berth: u32 }}
                    impl Mooring {{
                        #[open]
                        pub fn open() -> Result<Mooring, String> {{ Ok(Mooring {{ berth: Harbor::with(|harbor| harbor.berths) }}) }}
                        #[close]
                        pub fn close(self) {{}}
                    }}
                    #[resource(depends = [Mooring])]
                    pub struct Line;
                    impl Line {{
                        #[open]
                        pub fn open() -> Line {{ Line }}
                    }}
                }}
                pub mod tug {{
                    #[service]
                    pub struct Tug;
                    impl Tug {{ pub fn pull() -> u32 {{ 0 }} }}
                    {berth}
                    pub struct Berth;
                    impl Berth {{
                        #[open]
                        pub fn open() -> Berth {{ Berth }}
                    }}
                }}
            }}"
        )
    };
    let module = expanded(
        PACKAGE,
        &dock("#[resource(depends = [Harbor])]", "#[resource]"),
    );
    assert!(
        wit(&module).contains(
            "world dock {\n  import tembra:guest/resources@1.0.0;\n  export tembra:guest/resources-init@1.0.0;\n  export tembra:guest/service-resources-init@1.0.0;\n  export ship;\n  export tug;\n}"
        ),
        "{}",
        wit(&module)
    );
    let generated = tokens(&module);
    for expected in [
        // The root's declaration lists the harbor alone.
        "fn declare () -> __tembra_resource :: Vec < exports :: tembra :: guest :: resources_init :: Declaration > { :: core :: convert :: From :: from ([exports :: tembra :: guest :: resources_init :: Declaration { name : :: core :: convert :: From :: from (\"harbor\") , version : 1u32 , dependencies : :: core :: convert :: From :: from ([]) , }]) }",
        "\"harbor\" => { __TEMBRA_RESOURCE_HARBOR . open (Harbor :: open ()) }",
        // Each service's declaration lists its own, in dependency order.
        "fn declare (service : __tembra_resource :: String ,) -> __tembra_resource :: Vec < exports :: tembra :: guest :: service_resources_init :: Declaration > { match service . as_str () { \"example:book/ship@1.0.0\" => :: core :: convert :: From :: from ([exports :: tembra :: guest :: service_resources_init :: Declaration { name : :: core :: convert :: From :: from (\"mooring\") , version : 1u32 , dependencies : :: core :: convert :: From :: from ([:: core :: convert :: From :: from (\"harbor\")]) , } , exports :: tembra :: guest :: service_resources_init :: Declaration { name : :: core :: convert :: From :: from (\"line\") , version : 1u32 , dependencies : :: core :: convert :: From :: from ([:: core :: convert :: From :: from (\"mooring\")]) , }]) , \"example:book/tug@1.0.0\" => :: core :: convert :: From :: from ([exports :: tembra :: guest :: service_resources_init :: Declaration { name : :: core :: convert :: From :: from (\"berth\") , version : 1u32 , dependencies : :: core :: convert :: From :: from ([]) , }]) , _ => __tembra_resource :: Vec :: new () , } }",
        // An open keeps the object's value in the table and answers its handle; a fallible one
        // answers its error's text.
        "(\"example:book/ship@1.0.0\" , \"mooring\") => match ship :: Mooring :: open () { :: core :: result :: Result :: Ok (value) => __TEMBRA_RESOURCE_MOORING . open (value) , :: core :: result :: Result :: Err (error) => :: core :: result :: Result :: Err (__tembra_resource :: ToString :: to_string (& error)) , }",
        "(\"example:book/tug@1.0.0\" , \"berth\") => __TEMBRA_RESOURCE_BERTH . open (tug :: Berth :: open ()) ,",
        // A close takes the object's value out of the table by its handle.
        "(\"example:book/ship@1.0.0\" , \"mooring\") => { if let :: core :: option :: Option :: Some (value) = __TEMBRA_RESOURCE_MOORING . close (handle) { value . close () ; } }",
        "(\"example:book/ship@1.0.0\" , \"line\") => { __TEMBRA_RESOURCE_LINE . close (handle) ; }",
        "static __TEMBRA_RESOURCE_MOORING : __tembra_resource :: Table < ship :: Mooring > = __tembra_resource :: Table :: new () ;",
        // The objects' values are kept by handle, and a handle never comes back: the open fails
        // once every one was answered, rather than wrap into another object's.
        "pub struct Table < T > (:: core :: cell :: RefCell < (u32 , BTreeMap < u32 , T >) >) ;",
        "let :: core :: option :: Option :: Some (handle) = table . 0 . checked_add (1) else { return :: core :: result :: Result :: Err (",
        "static __TEMBRA_RESOURCE_HARBOR : __tembra_resource :: Slot < Harbor > = __tembra_resource :: Slot :: new () ;",
        // `with` reads the handle of the running object's value from the kernel.
        "impl ship :: Mooring { # [doc = \" Use the resource `mooring` of the `Ship` object running the current call, opened by the kernel when it created the object; the kernel names the object's value by its handle, the value lives in this component.\"] pub fn with < R > (use_ : impl :: core :: ops :: FnOnce (& mut Self) -> R ,) -> :: core :: result :: Result < R , :: tembra :: ResourceError > { let handle = self :: tembra :: guest :: resources :: read (\"mooring\") . map_err (__tembra_resource :: refused) ? ; __TEMBRA_RESOURCE_MOORING . with (handle , use_) } }",
    ] {
        assert!(generated.contains(expected), "{expected}\n{generated}");
    }
    // Natively, the factory of the service declares the object's resources on its declaration,
    // after the root's and the object's earlier ones they depend on, and keeps their table beside
    // the environment, which the scope of each method sets for `with`.
    let ship = native(&module, &["ship"]);
    for expected in [
        ") -> :: tembra :: Service < (() , :: std :: rc :: Rc < self :: super :: __tembra_resource :: ShipResources >) >",
        "let __tembra_root_resources = :: std :: rc :: Rc :: clone (resources) ; move | declaration : :: tembra :: Declaration | { let __tembra_built = () ; let __tembra_object_resources = :: std :: rc :: Rc :: new (< self :: super :: __tembra_resource :: ShipResources as :: core :: default :: Default > :: default () ,) ; __tembra_object_resources . declare (& __tembra_root_resources , & declaration) ? ; :: core :: result :: Result :: Ok ((__tembra_built , __tembra_object_resources)) }",
        "| __tembra_object : :: std :: rc :: Rc < (() , :: std :: rc :: Rc < self :: super :: __tembra_resource :: ShipResources >) > , __tembra_context : :: tembra :: Context , () : () | self :: super :: __tembra_resource :: scoped (:: std :: rc :: Rc :: clone (& __tembra_resources) , self :: super :: __tembra_resource :: ShipResources :: scoped (:: std :: rc :: Rc :: clone (& __tembra_object . 1) , async move {",
    ] {
        assert!(ship.contains(expected), "{expected}\n{ship}");
    }
    let resources = native(&module, &["__tembra_resource"]);
    for expected in [
        "pub struct Resources { harbor : :: core :: cell :: OnceCell < :: tembra :: Resource < Slot < super :: Harbor >> > , }",
        "pub struct ShipResources { mooring : :: core :: cell :: OnceCell < :: tembra :: Resource < Slot < super :: ship :: Mooring >> > , line : :: core :: cell :: OnceCell < :: tembra :: Resource < Slot < super :: ship :: Line >> > , }",
        "pub struct TugResources { berth : :: core :: cell :: OnceCell < :: tembra :: Resource < Slot < super :: tug :: Berth >> > , }",
        // The mooring depends on the root's harbor, the line on the object's mooring.
        "let dependencies = [root . harbor . get () . ok_or_else (|| :: tembra :: Error :: invalid (:: tembra :: core :: Reason :: Resource , \"a resource's dependencies are declared before it\" ,)) ? . key ()] ; let table = :: std :: rc :: Rc :: downgrade (root) ; let object = :: std :: rc :: Rc :: downgrade (self) ;",
        "let resource = declaration . resource_async (\"mooring\" , 1u32 , & dependencies , move | __tembra_context | { :: std :: boxed :: Box :: pin (in_context (__tembra_context , async move { let _entered = table . upgrade () . map (Entered :: enter) ; let _object = object . upgrade () . map (ShipEntered :: enter) ; let slot = Slot :: new () ; slot . open (match super :: ship :: Mooring :: open () { :: core :: result :: Result :: Ok (value) => value , :: core :: result :: Result :: Err (error) => { return :: core :: result :: Result :: Err (:: tembra :: Error :: new (:: tembra :: core :: Code :: Unavailable , :: tembra :: core :: Reason :: Resource , :: std :: format ! (\"the resource `mooring` did not open: {}\" , :: std :: string :: ToString :: to_string (& error)) ,)) ; } }) . map_err (| error | { :: tembra :: Error :: invalid (:: tembra :: core :: Reason :: Resource , error) }) ? ; :: core :: result :: Result :: Ok (slot) })) } , move | slot , __tembra_context | { :: std :: boxed :: Box :: pin (in_context (__tembra_context , async move { let _entered = closing . upgrade () . map (Entered :: enter) ; let _object = closing_object . upgrade () . map (ShipEntered :: enter) ; if let :: core :: option :: Option :: Some (value) = slot . close () { value . close () ; } :: core :: result :: Result :: Ok (()) })) } ,) ? ; let _ = self . mooring . set (resource) ;",
        "let dependencies = [self . mooring . get () . ok_or_else (|| :: tembra :: Error :: invalid (:: tembra :: core :: Reason :: Resource , \"a resource's dependencies are declared before it\" ,)) ? . key ()] ;",
        "impl super :: ship :: Mooring { # [doc = \" Use the resource `mooring` of the `Ship` object running the current call, which the host opened when it created the object: the closure gets the open value, which lives in the host.\"] pub fn with < R > (use_ : impl :: core :: ops :: FnOnce (& mut Self) -> R ,) -> :: core :: result :: Result < R , :: tembra :: ResourceError > { let slot = CURRENT_SHIP . try_with (| current | { current . try_borrow () . ok () . and_then (| current | current . clone ()) }) . ok () . flatten () . ok_or (:: tembra :: ResourceError :: Outside) ? . mooring . get () . and_then (| resource | resource . value () . ok ()) . ok_or (:: tembra :: ResourceError :: Closed) ? ; slot . with (use_) } }",
    ] {
        assert!(resources.contains(expected), "{expected}\n{resources}");
    }
    // Without a root resource, the world exports `service-resources-init` alone.
    let alone = expanded(
        PACKAGE,
        &dock("#[resource]", "#[resource]")
            .replace(
                "#[resource]\n                pub struct Harbor",
                "pub struct Harbor",
            )
            .replace(
                "#[open]\n                    pub fn open() -> Harbor",
                "pub fn open() -> Harbor",
            ),
    );
    assert!(
        wit(&alone).contains(
            "world dock {\n  import tembra:guest/resources@1.0.0;\n  export tembra:guest/service-resources-init@1.0.0;\n  export ship;\n  export tug;\n}"
        ),
        "{}",
        wit(&alone)
    );
    assert!(
        !tokens(&alone).contains("exports :: tembra :: guest :: resources_init :: Guest"),
        "{}",
        tokens(&alone)
    );
    let error = refused(
        PACKAGE,
        &dock("#[resource]", "#[resource(depends = [Mooring])]"),
    );
    assert_eq!(
        error,
        "`Berth` is a resource of each object of the service `Tug`, and `Mooring` one of the service `Ship`: a service resource depends on root resources and on resources of its own service, whose objects open and close together"
    );
    let error = refused(
        PACKAGE,
        &dock("#[resource]", "#[resource]").replace(
            "#[resource]\n                pub struct Harbor",
            "#[resource(depends = [Berth])]\n                pub struct Harbor",
        ),
    );
    assert_eq!(
        error,
        "`Harbor` is a resource of the root, and `Berth` one of each object of the service `Tug`: a root resource opens at activation, before any object, so it depends on root resources alone"
    );
    let error = refused(
        PACKAGE,
        &dock("#[resource]", "#[resource]")
            .replace("pub struct Berth", "pub struct Mooring")
            .replace("impl Berth", "impl Mooring")
            .replace(
                "pub fn open() -> Berth { Berth }",
                "pub fn open() -> Mooring { Mooring }",
            ),
    );
    assert_eq!(
        error,
        "`Mooring` names two resources, one of the service `Ship` and one of the service `Tug`: the kernel and `depends` name a resource by its struct's name, in kebab-case, so give each resource of the Orb a name of its own"
    );
}

/// A WASI import still leaves the module compiling and refuses native installation explicitly.
#[test]
fn the_native_side_refuses_what_it_does_not_cover_yet() {
    let message = "the import of wasi:random/random@0.3.0 is not supported natively yet";
    let configured = Options {
        imports: vec![literal("wasi:random/random@0.3.0")],
        ..options(PACKAGE, None)
    };
    let module = orb_with(configured, &ledger("#[service]")).unwrap();
    assert_eq!(native(&module, &[]), unsupported(message));
    assert!(wit(&module).starts_with("package "));
}

/// A synchronous WIT function keeps its calling convention, with an awaitable native import.
#[test]
fn synchronous_functions_are_awaitable_imports_plainly_and_by_key() {
    let dir = consumed("native-sync-import", PACE_WIT);
    for keyed in [false, true] {
        let mut configured = options(PACKAGE, Some(&dir));
        if keyed {
            configured.keyed.push(literal("example:pace/beat@1.0.0"));
        } else {
            configured.imports.push(literal("example:pace/beat@1.0.0"));
        }
        let module = orb_with(configured, &ledger("#[service]")).unwrap();
        let root = native(&module, &[]);
        assert!(root.contains("pub struct Providers"), "{root}");
        assert!(
            root.contains(if keyed {
                "pub async fn now (& self ,) -> :: core :: result :: Result < u64 , :: tembra :: ContextError >"
            } else {
                "pub async fn now () -> :: core :: result :: Result < u64 , :: tembra :: ContextError >"
            }),
            "{root}"
        );
        assert!(
            wit(&module).contains(if keyed {
                "now: func() -> u64;"
            } else {
                "import example:pace/beat@1.0.0;"
            }),
            "{}",
            wit(&module)
        );
    }
}

/// A contribution to a hook is added to the native Orb: `Providers` names the Orb that declares
/// the hook, of which the Orb requires the hook with the signature of its callback, and a function
/// in the contribution's module adds it with `contribute_portable`, after the services. Its
/// callback reads the hook's input with the codec, runs the author's function in the Orb's root,
/// with the Orb's resources and the call's context, and writes its answer: the value of a
/// waterfall's result, and the value of a bail's option, or none.
#[test]
fn a_contribution_joins_the_hook_natively() {
    let dir = consumed("native-contribution", ADMISSION_WIT);
    let module = orb_with(
        Options {
            context: true,
            ..options(PACKAGE, Some(&dir))
        },
        "mod book {
            #[resource]
            pub struct Counts(u32);
            impl Counts {
                #[open]
                fn open() -> Self { Counts(0) }
            }
            pub mod filters {
                use super::guard;
                /// Block negative values.
                #[hook(\"example:admission/guard@1.0.0\", priority = -7)]
                pub fn admit(input: guard::Admission) -> guard::Admission { input }
            }
        }",
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let root = native(&module, &[]);
    for expected in [
        "pub fn orb (providers : Providers) -> :: tembra :: Result < :: tembra :: Orb > { orb_named (\"book\" , 1u32 , providers) }",
        "pub struct Providers { # [doc = \" The Orb that declares the hook `example:admission/guard@1.0.0`, which this Orb contributes to.\"] pub guard : :: tembra :: Provider , }",
        "let requirement = entry (& mut requirements , & providers . guard) ? ; requirement . hooks . insert (:: std :: string :: String :: from (\"example:admission/guard@1.0.0\")) ;",
        "let orb = self :: __TembraRegistry :: < 1 > :: __tembra_contribution_admit (orb , & providers . guard . name , & resources) ? ; :: core :: result :: Result :: Ok (orb)",
        "impl __TembraBoundary for exports :: example :: admission :: guard :: Admission {",
    ] {
        assert!(root.contains(expected), "{expected}\n{root}");
    }
    assert!(!root.contains("__tembra_import"), "{root}");
    let filters = native(&module, &["filters"]);
    for expected in [
        "pub (crate) fn __tembra_contribution_admit (orb : :: tembra :: Orb , target : & str , resources : & :: std :: rc :: Rc < self :: super :: __tembra_resource :: Resources >) -> :: tembra :: Result < :: tembra :: Orb > { :: core :: result :: Result :: Ok (orb . contribute_portable (target , \"example:admission/guard@1.0.0\" ,",
        ", - 7i32 , { let __tembra_resources = :: std :: rc :: Rc :: clone (resources) ; move | __tembra_context : :: tembra :: Context , __tembra_input : :: tembra :: serde_json :: Value | self :: super :: context :: __scoped (__tembra_context . clone () , self :: super :: __tembra_resource :: scoped (:: std :: rc :: Rc :: clone (& __tembra_resources) , async move { __tembra_context . check () ? ;",
        "let input = read (__tembra_input) . map_err (| message | { :: tembra :: Error :: invalid (:: tembra :: core :: Reason :: Arguments , message) }) ? ; let value = admit (input) ;",
        "write (value) . map_err (| message | { :: tembra :: Error :: invalid (:: tembra :: core :: Reason :: Result , message) })",
    ] {
        assert!(filters.contains(expected), "{expected}\n{filters}");
    }
}

/// A package with an interface whose functions are all `async func`, and one with a synchronous
/// function.
const PACE_WIT: &str = "package example:pace@1.0.0;
interface clock {
  record tick { at: u64, label: string }
  /// Wait until `value` and return it.
  wait: async func(value: u64) -> u64;
  last: async func(labels: list<string>) -> option<tick>;
}
interface beat {
  now: func() -> u64;
  later: async func() -> u64;
}
";

/// An import of an interface whose functions are all `async func` is served natively: `orb(..)`
/// takes `Providers`, one `tembra::Provider` per import, from which `orb_named` builds the Orb's
/// requirements and the table of its imports, whose reference to the provider's `main` object the
/// Orb's create declares, and which each service takes. The Orb module names, in place of the
/// bindings' import module, a module of the same name, which re-exports its types and whose
/// `async` functions take their parameters owned and call the provider; a component build alone
/// re-exports the bindings' module. A type of the interface reads and writes its JSON as a type
/// of an implemented one does.
#[test]
fn an_import_of_async_functions_is_served_natively() {
    let dir = consumed("native-import", PACE_WIT);
    let module = orb_with(
        Options {
            imports: vec![literal("example:pace/clock@1.0.0")],
            ..options(PACKAGE, Some(&dir))
        },
        "mod book {
            pub mod ledger {
                use super::clock;
                #[service]
                pub struct Ledger;
                impl Ledger {
                    pub async fn count() -> u64 { clock::wait(1).await }
                    pub fn latest(tick: clock::Tick) -> clock::Tick { tick }
                }
            }
        }",
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let root = native(&module, &[]);
    for expected in [
        "pub fn orb (providers : Providers) -> :: tembra :: Result < :: tembra :: Orb > { orb_named (\"book\" , 1u32 , providers) }",
        "pub fn orb_named (name : & str , api_version : u32 , providers : Providers) -> :: tembra :: Result < :: tembra :: Orb >",
        "let imports = :: std :: rc :: Rc :: new (self :: __tembra_import :: Imports :: new (& providers)) ;",
        "for requirement in self :: __tembra_providers :: requirements (& providers) ? { orb = orb . requires (requirement) ; }",
        "move | declaration | { imports . declare (& declaration) ? ; :: core :: result :: Result :: Ok (()) }",
        ". service (self :: __TembraRegistry :: < 1 > :: __tembra_service_ledger (name , & imports))",
        "pub struct Providers { # [doc = \" The Orb answering the import of `example:pace/clock@1.0.0`, at its `main` object.\"] pub clock : :: tembra :: Provider , }",
        "let requirement = entry (& mut requirements , & providers . clock) ? ; let service = :: std :: format ! (\"{}::{}\" , providers . clock . name , \"example:pace/clock@1.0.0\") ;",
        "pub mod clock { pub use super :: example :: pace :: clock :: Tick ;",
        "# [doc = \" Wait until `value` and return it.\"] pub async fn wait (value : u64) -> :: core :: result :: Result < u64 , :: tembra :: ContextError > { let __tembra_call = super :: __tembra_import :: current () ? ;",
        "pub async fn last (labels : :: std :: vec :: Vec < :: std :: string :: String >) -> :: core :: result :: Result < :: core :: option :: Option < super :: example :: pace :: clock :: Tick > , :: tembra :: ContextError > {",
        "let __tembra_reference = __tembra_call . imports . clock . reference () ? ;",
        ". issue (__tembra_reference . issue_portable :: < _ , :: tembra :: portable :: Delivered > (& __tembra_call . context , \"last\" , __tembra_input))",
        "impl __TembraBoundary for self :: example :: pace :: clock :: Tick {",
    ] {
        assert!(root.contains(expected), "{expected}\n{root}");
    }
    let ledger = native(&module, &["ledger"]);
    for expected in [
        "pub (crate) fn __tembra_service_ledger (orb : & str , imports : & :: std :: rc :: Rc < self :: super :: __tembra_import :: Imports >) -> :: tembra :: Service < () >",
        "self :: super :: __tembra_import :: scoped (__tembra_context . clone () , :: std :: rc :: Rc :: clone (& __tembra_imports) , async move {",
        ". method_with (\"latest\" ,",
    ] {
        assert!(ledger.contains(expected), "{expected}\n{ledger}");
    }
    assert!(
        tokens(&module).contains("pub mod clock { extern crate alloc as __tembra_alloc ;"),
        "{}",
        tokens(&module)
    );
}

/// A method returning `tembra::Result<T>`, its error channel, has `T` as its WIT result, nothing
/// for `()`. Its native handle answers with the author's result, whose failure is the call's
/// error, and its codec writes `T`; the component's bridge, which a host build type-checks, takes
/// the value out, in a derived and in an implemented interface. Any other `Result` is a WIT
/// `result`, and a `Result` of one type argument, the runtime's imported by `use`, stands for no
/// `tembra::Result`: the refusal says to spell it by its path.
#[test]
fn a_tembra_result_is_the_error_channel_of_a_native_method() {
    let module = expanded(
        PACKAGE,
        "mod book {
            pub mod ledger {
                #[service]
                pub struct Ledger;
                impl Ledger {
                    pub fn divide(a: u32, b: u32) -> tembra::Result<u32> { todo!() }
                    pub async fn settle() -> ::tembra::Result<()> { todo!() }
                    pub fn quotient(a: u32, b: u32) -> Result<u32, String> { todo!() }
                }
            }
        }",
    );
    let wit = wit(&module);
    for expected in [
        "divide: func(a: u32, b: u32) -> u32;",
        "settle: async func();",
        "quotient: func(a: u32, b: u32) -> result<u32, string>;",
    ] {
        assert!(wit.contains(expected), "{expected}\n{wit}");
    }
    let native = native(&module, &["ledger"]);
    for expected in [
        "const __TEMBRA_CODEC_DIVIDE : :: tembra :: Codec < (u32 , u32 ,) , u32 >",
        "const __TEMBRA_CODEC_SETTLE : :: tembra :: Codec < () , () >",
        "| _ , __tembra_context : :: tembra :: Context , (a , b ,) : (u32 , u32 ,) | async move { __tembra_context . check () ? ; Ledger :: divide (a , b) } , __TEMBRA_CODEC_DIVIDE ,",
        "| _ , __tembra_context : :: tembra :: Context , () : () | async move { __tembra_context . check () ? ; Ledger :: settle () . await } , __TEMBRA_CODEC_SETTLE ,",
        "async move { __tembra_context . check () ? ; :: core :: result :: Result :: Ok (Ledger :: quotient (a , b)) }",
    ] {
        assert!(native.contains(expected), "{expected}\n{native}");
    }
    let generated = tokens(&module);
    for expected in [
        "fn divide (a : u32 , b : u32) -> u32 { match Ledger :: divide (a , b) { :: core :: result :: Result :: Ok (value) => value , :: core :: result :: Result :: Err (error) => :: core :: panic ! (\"{}\" , error) , } }",
        "async fn settle () { match Ledger :: settle () . await { :: core :: result :: Result :: Ok (value) => value ,",
    ] {
        assert!(generated.contains(expected), "{expected}\n{generated}");
    }
    let dir = consumed("fallible-implemented", COUNTER_WIT);
    let module = orb_with(
        options("example:tally@1.0.0", Some(&dir)),
        "mod tally {
            pub mod counter {
                #[service(\"example:counters/counter@1.0.0\")]
                pub struct Counter;
                impl Counter { pub fn add(amount: u32) -> tembra::Result<u32> { todo!() } }
            }
        }",
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let implemented = self::native(&module, &["counter"]);
    assert!(
        implemented.contains(
            "async move { __tembra_context . check () ? ; Counter :: add (amount) } , __TEMBRA_CODEC_ADD ,"
        ),
        "{implemented}"
    );
    let generated = tokens(&module);
    assert!(
        generated.contains(
            "fn add (amount : u32) -> u32 { match Counter :: add (amount) { :: core :: result :: Result :: Ok (value) => value ,"
        ),
        "{generated}"
    );
    let refused = refused(
        PACKAGE,
        "mod book {
            pub mod ledger {
                use tembra::Result;
                #[service]
                pub struct Ledger;
                impl Ledger { pub fn divide(a: u32) -> Result<u32> { todo!() } }
            }
        }",
    );
    assert!(
        refused.contains(
            "the macro reads `Result` by its name as `Result<T, E>`, so another `Result`, such as a module's own alias, cannot stand for it here; for a service method's error channel, spell the runtime's by its path, `tembra::Result<T>`"
        ),
        "{refused}"
    );
}

/// A type of an interface the module implements is the bindings' type, which reads and writes its
/// JSON through the boundary trait, implemented in the Orb module from the interface's WIT: a
/// record by the bindings' fields, keyed by the lowerCamelCase form of their WIT names, an enum by
/// the WIT names of its cases, a variant as `{tag, val}`, a flags, which the bindings generate with
/// `bitflags`, as an object of the flags set. Each is named from the module of the interface that
/// defines it, under `exports` for the implemented one and at the root for one it `use`s, which the
/// world imports; an alias of a list reads as the list. A method of a sub-module and a record of
/// the module name them as the author does, through the implemented interface's module, and a type
/// holding a resource is refused, naming what it holds.
#[test]
fn a_type_of_an_implemented_interface_gets_its_codec_from_the_wit() {
    let dir = consumed(
        "native-implemented-types",
        "package example:ledger@1.0.0;
        interface money {
          enum currency { eur, usd }
        }
        interface book {
          use money.{currency};
          flags marks { audited, disputed-once }
          record entry { label: string, amount: s64, currency: currency, marks: marks }
          variant outcome { recorded(u32), refused(string), empty }
          type entries = list<entry>;
          add: func(entry: entry) -> outcome;
          all: func() -> entries;
        }
        world keeper { export book; }",
    );
    let module = orb_with(
        options("example:keeper@1.0.0", Some(&dir)),
        "mod keeper {
            pub mod books {
                #[service(\"example:ledger/book@1.0.0\")]
                pub struct Keeper;
                impl Keeper {
                    pub fn add(entry: super::book::Entry) -> super::book::Outcome { todo!() }
                    pub fn all() -> super::book::Entries { todo!() }
                }
            }
            pub struct Order { pub entry: book::Entry, pub count: u32 }
            pub mod orders {
                use super::Order;
                #[service]
                pub struct Orders;
                impl Orders { pub fn place(order: Order) -> u32 { 0 } }
            }
        }",
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let root = native(&module, &[]);
    for expected in [
        "impl __TembraBoundary for exports :: example :: ledger :: book :: Entry {",
        "label : match object . remove (\"label\") { :: core :: option :: Option :: Some (item) => :: tembra :: serde_json :: from_value :: < :: std :: string :: String > (item)",
        "currency : match object . remove (\"currency\") { :: core :: option :: Option :: Some (item) => < self :: example :: ledger :: money :: Currency as __TembraBoundary > :: decode (item) ?",
        "let Self { label : __tembra_0 , amount : __tembra_1 , currency : __tembra_2 , marks : __tembra_3 } = self ;",
        "impl __TembraBoundary for self :: example :: ledger :: money :: Currency {",
        "\"usd\" => :: core :: result :: Result :: Ok (Self :: Usd) ,",
        "impl __TembraBoundary for exports :: example :: ledger :: book :: Marks {",
        // Through `bits` and `from_bits_retain` alone, which `wit-bindgen`'s own `bitflags!` has.
        "let mut flags = Self :: from_bits_retain (0) ;",
        "\"disputedOnce\" => Self :: DISPUTED_ONCE ,",
        ":: tembra :: serde_json :: Value :: Bool (true) => { flags = Self :: from_bits_retain (flags . bits () | flag . bits ()) ; }",
        ":: tembra :: serde_json :: Value :: Bool (false) => { flags = Self :: from_bits_retain (flags . bits () & ! flag . bits ()) ; }",
        "if self . bits () & Self :: DISPUTED_ONCE . bits () == Self :: DISPUTED_ONCE . bits () { flags . insert (:: std :: string :: String :: from (\"disputedOnce\") , :: tembra :: serde_json :: Value :: Bool (true) ,) ; }",
        "impl __TembraBoundary for exports :: example :: ledger :: book :: Outcome {",
        "(\"recorded\" , :: core :: option :: Option :: Some (item)) => :: tembra :: serde_json :: from_value :: < u32 > (item) . map_err (| error | error . to_string ()) . map (Self :: Recorded) ,",
        "(\"empty\" , :: core :: option :: Option :: None) => :: core :: result :: Result :: Ok (Self :: Empty) ,",
        // A record of the module holding one names it as the author does.
        "impl __TembraBoundary for Order {",
        "entry : match object . remove (\"entry\") { :: core :: option :: Option :: Some (item) => < exports :: example :: ledger :: book :: Entry as __TembraBoundary > :: decode (item) ?",
    ] {
        assert!(root.contains(expected), "{expected}\n{root}");
    }
    let books = native(&module, &["books"]);
    for expected in [
        "const __TEMBRA_CODEC_ADD : :: tembra :: Codec < (super :: book :: Entry ,) , super :: book :: Outcome >",
        "< super :: exports :: example :: ledger :: book :: Entry as super :: __TembraBoundary > :: decode (__tembra_0) ?",
        "< super :: exports :: example :: ledger :: book :: Outcome as super :: __TembraBoundary > :: encode (value)",
        "value . into_iter () . map (| item | < super :: exports :: example :: ledger :: book :: Entry as super :: __TembraBoundary > :: encode (item))",
    ] {
        assert!(books.contains(expected), "{expected}\n{books}");
    }
    let dir = consumed(
        "native-implemented-resource",
        "package example:ledger@1.0.0;
        interface texts {
          resource builder;
        }
        interface book {
          use texts.{builder};
          record entry { label: string, builder: builder }
          add: func(entry: entry) -> u32;
        }
        world keeper { export book; }",
    );
    let module = orb_with(
        options("example:keeper@1.0.0", Some(&dir)),
        "mod keeper {
            pub mod keeper {
                use super::book;
                #[service(\"example:ledger/book@1.0.0\")]
                pub struct Keeper;
                impl Keeper { pub fn add(entry: book::Entry) -> u32 { 0 } }
            }
        }",
    )
    .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(
        native(&module, &[]),
        unsupported(
            "`Keeper::add` takes `book::Entry`, a type of the implemented interface example:ledger/book@1.0.0 that is or holds a resource, which the native side does not cover yet"
        )
    );
}

/// A nested option is refused wherever a method reaches it, in its own types too, for both
/// targets: the boundary's JSON writes `None` and `Some(None)` alike, as `null`, which is why the
/// runtime refuses it in a signature, and the macro refuses the method as tembra-contracts' check
/// of the derived WIT says, so the native side never sees one.
#[test]
fn a_nested_option_is_refused_wherever_a_method_reaches_it() {
    for (items, function, name) in [
        (
            "",
            "pub fn add(count: Option<Option<u32>>) -> u32 { 0 }",
            "add` takes `Option<Option<u32>>",
        ),
        (
            "",
            "pub fn list() -> Vec<Option<Option<String>>> { Vec::new() }",
            "list` returns `Vec<Option<Option<String>>>",
        ),
        (
            "pub struct Entry { pub count: Option<Option<u32>> }",
            "pub fn add(entry: Entry) -> u32 { 0 }",
            "add` takes `Entry",
        ),
        (
            "pub enum Shape { Dot, Line(Option<Option<u32>>) }",
            "pub fn draw(shape: Shape) {}",
            "draw` takes `Shape",
        ),
        (
            "pub enum Shape { Dot, Line { length: (u32, Option<Option<u32>>) } }",
            "pub fn draw(shape: Shape) {}",
            "draw` takes `Shape",
        ),
    ] {
        let error = refused(
            PACKAGE,
            &format!(
                "mod book {{ pub mod ledger {{ {items} #[service] pub struct Ledger; impl Ledger {{ {function} }} }} }}"
            ),
        );
        assert!(
            error.contains(&format!(
                "`Ledger::{name}`, which the runtime refuses in a signature: nested options require a tagged option codec; use an enum of the module with a case for each in place of the option of an option"
            )),
            "{items} {function}: {error}"
        );
    }
}

/// A derived hook's callback carries its input, which the runtime checks as it checks a derived
/// function: a nested option in the input, itself or in a type it reaches, refuses the hook, and
/// the same hook with a plain option expands.
#[test]
fn a_nested_option_in_a_derived_hooks_input_is_refused() {
    let module = |at: &str| {
        format!(
            "mod book {{
                #[hook(composition = series, input = Order)]
                pub struct Ordered;
                pub struct Order {{ pub at: {at} }}
                pub mod ledger {{
                    use super::{{Order, Ordered}};
                    #[service]
                    pub struct Ledger;
                    impl Ledger {{ pub async fn order() {{ Ordered::run(Order {{ at: None }}).await }} }}
                }}
            }}"
        )
    };
    let text = wit(&expanded(PACKAGE, &module("Option<u32>")));
    assert!(text.contains("  apply: func(input: order);\n"), "{text}");
    let error = refused(PACKAGE, &module("Option<Option<u32>>"));
    assert!(
        error.contains(
            "the callback of the hook `Ordered` has a signature the runtime refuses: nested options require a tagged option codec"
        ),
        "{error}"
    );
}

/// Free JSON, `serde_json::Value` by its path, is a WIT `string` that holds its JSON text. The
/// component's bridges spell it as the bindings' string, from `alloc`, and read or write its text
/// wherever a method holds it; a record holding it stays the author's, converted to and from the
/// bindings' record of its text. The native codec reads and writes the text. A bare `Value` names
/// a type of the module, which the refusal says to write by its path.
#[test]
fn free_json_is_a_string_that_holds_its_text() {
    let module = expanded(
        PACKAGE,
        "mod book {
            pub struct Note { pub title: String, pub body: serde_json::Value }
            pub mod ledger {
                use super::Note;
                #[service]
                pub struct Ledger;
                impl Ledger {
                    pub fn annotated(document: serde_json::Value, notes: Vec<Option<::serde_json::Value>>) -> serde_json::Value { todo!() }
                    pub fn noted(note: Note) -> (Note, serde_json::Value) { todo!() }
                }
            }
        }",
    );
    let wit = wit(&module);
    for expected in [
        "record note {\n    title: string,\n    body: string,\n  }",
        "annotated: func(document: string, notes: list<option<string>>) -> string;",
        "noted: func(note: note) -> tuple<note, string>;",
    ] {
        assert!(wit.contains(expected), "{expected}\n{wit}");
    }
    let generated = tokens(&module);
    for expected in [
        "extern crate alloc as __tembra_alloc ;",
        "fn annotated (document : __tembra_alloc :: string :: String , notes : Vec < Option < __tembra_alloc :: string :: String > >) -> __tembra_alloc :: string :: String {",
        "match serde_json :: from_str :: < serde_json :: Value > (& document) { :: core :: result :: Result :: Ok (json) => json , :: core :: result :: Result :: Err (error) => :: core :: panic ! (\"{}\" , error) , }",
        "notes . into_iter () . map (| item | item . map (| item | match :: serde_json :: from_str :: < :: serde_json :: Value > (& item) {",
        "match serde_json :: to_string (& Ledger :: annotated (",
        "{ :: core :: result :: Result :: Ok (text) => text , :: core :: result :: Result :: Err (error) => :: core :: panic ! (\"{}\" , error) , }",
        "fn noted (note : super :: exports :: example :: book :: ledger :: Note) -> (super :: exports :: example :: book :: ledger :: Note , __tembra_alloc :: string :: String ,) {",
        "body : match serde_json :: to_string (& value . body) {",
        "body : match serde_json :: from_str :: < serde_json :: Value > (& value . body) {",
    ] {
        assert!(generated.contains(expected), "{expected}\n{generated}");
    }
    let native = [native(&module, &[]), native(&module, &["ledger"])].join(" ");
    for expected in [
        ":: tembra :: serde_json :: Value :: String (text) => { :: tembra :: serde_json :: from_str :: < serde_json :: Value > (& text) . map_err (| error | :: std :: format ! (\"expected JSON text: {}\" , error)) }",
        "\"expected JSON text as a string\"",
        ":: tembra :: serde_json :: to_string (& value) . map (:: tembra :: serde_json :: Value :: String) . map_err (| error | error . to_string ())",
        "impl __TembraBoundary for Note {",
        "body : match object . remove (\"body\") {",
    ] {
        assert!(native.contains(expected), "{expected}\n{native}");
    }
    let error = refused(
        PACKAGE,
        "mod book {
            pub mod ledger {
                use serde_json::Value;
                #[service]
                pub struct Ledger;
                impl Ledger { pub fn read(document: Value) {} }
            }
        }",
    );
    let message = "`Value` is declared outside the Orb module, or in a module the macro does not read: a contract type is declared inside the Orb module, or is a consumed interface's type, named through its module, `greeting::Entry`, or a `use` of it; for free JSON, write it by its path, `serde_json::Value`";
    assert!(error.contains(message), "{message}\n{error}");
}

/// A newtype, a tuple struct of one field, is spelled in the WIT as its field's type wherever a
/// type that enters the WIT names it, and stays the author's struct. In a component, each newtype
/// implements a hidden trait next to it, whose type is the bindings' type of its field: a bridge
/// spells the newtype as that type, reads it into the newtype through `From` of the field's type,
/// by a second hidden trait whose diagnostic names a newtype only `TryFrom` makes, and writes the
/// field back; a host build, whose bridges never run, reads it through `TryFrom`. A record holding
/// a newtype stays the author's, converted field by field. The native codec reads the field's JSON
/// into the newtype through `TryFrom`, whose refusal fails the call, and writes the field.
#[test]
fn a_newtype_is_spelled_as_its_field() {
    let module = expanded(
        PACKAGE,
        "mod book {
            pub mod ids {
                pub struct Code(String);
                impl TryFrom<String> for Code {
                    type Error = String;
                    fn try_from(code: String) -> Result<Self, String> { Ok(Self(code)) }
                }
            }
            pub struct Entry { pub code: ids::Code, pub amount: Amount }
            pub struct Amount(u64);
            impl From<u64> for Amount { fn from(amount: u64) -> Self { Self(amount) } }
            pub struct Tagged(Entry);
            impl From<Entry> for Tagged { fn from(entry: Entry) -> Self { Self(entry) } }
            pub struct Total(Amount);
            impl From<Amount> for Total { fn from(amount: Amount) -> Self { Self(amount) } }
            pub mod documents {
                pub struct Document(serde_json::Value);
                impl From<serde_json::Value> for Document {
                    fn from(value: serde_json::Value) -> Self { Self(value) }
                }
            }
            pub mod ledger {
                use super::{Amount, documents, Entry, ids, Tagged, Total};
                #[service]
                pub struct Ledger;
                impl Ledger {
                    pub fn add(entry: Entry, codes: Vec<ids::Code>) -> Option<Amount> { todo!() }
                    pub fn tagged(tag: Tagged) -> (ids::Code, u32) { todo!() }
                    pub fn total(document: documents::Document) -> Total { todo!() }
                }
            }
        }",
    );
    let wit = wit(&module);
    for expected in [
        "record entry {\n    code: string,\n    amount: u64,\n  }",
        "add: func(entry: entry, codes: list<string>) -> option<u64>;",
        "tagged: func(tag: entry) -> tuple<string, u32>;",
        "total: func(document: string) -> u64;",
    ] {
        assert!(wit.contains(expected), "{expected}\n{wit}");
    }
    let generated = tokens(&module);
    for expected in [
        "# [allow (dead_code)] trait __TembraNewtype : :: core :: marker :: Sized {",
        // A component reads a newtype through `From`, by a trait whose diagnostic names one that
        // implements no `From`.
        "# [diagnostic :: on_unimplemented (message = \"`{Self}` is native only: a component reads it from its field through `From<{Field}>`, which `{Self}` does not implement\" , label = \"a newtype a component takes, which only `TryFrom` makes\" , note = \"a component has no error channel for an argument refused before its method runs, only a trap, which would retire its revision for every caller until a reload: implement `From<{Field}>` for `{Self}`, or take it natively only, where a value its `TryFrom` refuses fails that call alone\")] # [allow (dead_code)] trait __TembraFromField < Field > : :: core :: marker :: Sized {",
        "impl < Field , Newtype : :: core :: convert :: From < Field > > __TembraFromField < Field > for Newtype { fn __tembra_from_field (field : Field) -> Self { :: core :: convert :: From :: from (field) } }",
        // Each newtype in its own module, where its field and the field's type are the author's:
        // through `From` in a component, through `TryFrom` in a host build.
        "impl super :: __TembraNewtype for Code { type Bindings = String ; fn __tembra_from_bindings (value : Self :: Bindings) -> Self { # [cfg (target_arch = \"wasm32\")] { < Self as super :: __TembraFromField < String > > :: __tembra_from_field (:: core :: convert :: Into :: into (value)) } # [cfg (not (target_arch = \"wasm32\"))] { match < Self as :: core :: convert :: TryFrom < String > > :: try_from (:: core :: convert :: Into :: into (value)) { :: core :: result :: Result :: Ok (value) => value , :: core :: result :: Result :: Err (error) => :: core :: panic ! (\"{}\" , error) , } } } fn __tembra_into_bindings (self) -> Self :: Bindings { :: core :: convert :: Into :: into (self . 0) } }",
        "impl __TembraNewtype for Amount { type Bindings = u64 ;",
        // A newtype of a type the macro converts holds the bindings' type, from an interface
        // that names it, a newtype of a newtype that one's, and a newtype of free JSON a string,
        // from the `alloc` of its module.
        "impl __TembraNewtype for Tagged { type Bindings = exports :: example :: book :: ledger :: Entry ;",
        "impl __TembraNewtype for Total { type Bindings = < Amount as __TembraNewtype > :: Bindings ; fn __tembra_from_bindings (value : Self :: Bindings) -> Self { # [cfg (target_arch = \"wasm32\")] { < Self as __TembraFromField < Amount > > :: __tembra_from_field (< Amount as __TembraNewtype > :: __tembra_from_bindings (value)) }",
        "impl super :: __TembraNewtype for Document { type Bindings = __tembra_alloc :: string :: String ;",
        // The bridges spell a newtype as the bindings' type of its field and convert it.
        "fn add (entry : super :: exports :: example :: book :: ledger :: Entry , codes : Vec < < ids :: Code as super :: __TembraNewtype > :: Bindings >) -> Option < < Amount as super :: __TembraNewtype > :: Bindings > {",
        "codes . into_iter () . map (| item | < ids :: Code as super :: __TembraNewtype > :: __tembra_from_bindings (item)) . collect ()",
        "fn tagged (tag : < Tagged as super :: __TembraNewtype > :: Bindings) -> (< ids :: Code as super :: __TembraNewtype > :: Bindings , u32 ,) {",
        // A record holding a newtype stays the author's, converted field by field.
        "code : < ids :: Code as __TembraNewtype > :: __tembra_into_bindings (value . code)",
        "code : < ids :: Code as __TembraNewtype > :: __tembra_from_bindings (value . code)",
    ] {
        assert!(generated.contains(expected), "{expected}\n{generated}");
    }
    let root = native(&module, &[]);
    for expected in [
        "impl __TembraBoundary for Amount { fn decode (value : :: tembra :: serde_json :: Value ,) -> :: core :: result :: Result < Self , :: std :: string :: String > { < Self as :: core :: convert :: TryFrom < u64 >> :: try_from (:: tembra :: serde_json :: from_value :: < u64 > (value) . map_err (| error | error . to_string ()) ?) . map_err (| error | :: std :: string :: ToString :: to_string (& error)) }",
        "impl __TembraBoundary for Tagged {",
        "< Self as :: core :: convert :: TryFrom < Entry >> :: try_from (< Entry as __TembraBoundary > :: decode (value) ?)",
        "< Entry as __TembraBoundary > :: encode (self . 0)",
        "< ids :: Code as __TembraBoundary > :: decode (item)",
    ] {
        assert!(root.contains(expected), "{expected}\n{root}");
    }
    let ids = native(&module, &["ids"]);
    assert!(
        ids.contains("impl super :: __TembraBoundary for Code {"),
        "{ids}"
    );
    let documents = items(&module)
        .iter()
        .find_map(|item| match item {
            Item::Mod(inner) if inner.ident == "documents" => {
                Some(quote::quote!(#inner).to_string())
            }
            _ => None,
        })
        .expect("the module `documents`");
    assert!(
        documents.contains("extern crate alloc as __tembra_alloc ;"),
        "{documents}"
    );
    // A tuple struct no type that enters the WIT names, or of a name another type takes, stays
    // ordinary Rust, with no conversion of its own.
    let module = expanded(
        PACKAGE,
        "mod book {
            struct Dropped(core::cell::Cell<u32>);
            pub mod ledger {
                #[service]
                pub struct Ledger;
                impl Ledger { pub fn count() -> u32 { 0 } }
            }
        }",
    );
    assert!(!tokens(&module).contains("__TembraNewtype"));
    let module = expanded(
        PACKAGE,
        "mod book {
            pub mod a { pub struct Code(pub String); }
            pub mod b { pub struct Code { pub text: String } }
            pub use b::Code;
            pub mod ledger {
                use super::Code;
                #[service]
                pub struct Ledger;
                impl Ledger { pub fn add(code: Code) {} }
            }
        }",
    );
    let wit = self::wit(&module);
    assert!(
        wit.contains("record code {\n    text: string,\n  }\n  add: func(code: code);"),
        "{wit}"
    );
    assert!(!tokens(&module).contains("__TembraNewtype"));
}

/// What a newtype cannot be is refused: a newtype holding a resource, which the conversions do
/// not carry, and a newtype holding itself, which WIT cannot spell.
#[test]
fn what_a_newtype_cannot_be_is_refused() {
    let resource = "#[wit_resource]
        pub struct Ticket;
        impl Ticket { #[constructor] pub fn new() -> Self { Ticket } }";
    for (items, function, message) in [
        (
            "pub struct Held(Ticket);",
            "pub fn issue() -> Held { todo!() }",
            "the newtype `Held` holds the resource `Ticket`",
        ),
        (
            "pub struct Chain(Vec<Link>); pub struct Link(Chain);",
            "pub fn chain() -> Chain { todo!() }",
            "`Chain` holds itself through its field, which WIT cannot spell",
        ),
    ] {
        let error = refused(
            PACKAGE,
            &format!(
                "mod book {{ pub mod ledger {{ {resource} {items} #[service] pub struct Ledger; impl Ledger {{ {function} }} }} }}"
            ),
        );
        assert!(error.contains(message), "{message}\n{error}");
    }
}

/// Free JSON and a newtype cross beside a resource, each converted while the resource is wrapped
/// into its handle type, and into a derived hook's input: the input's WIT spells a newtype as its
/// field, and `run` converts a record holding both, or a newtype alone, to the import's copy, which
/// the import takes by reference, as it holds a string. A newtype reaches each side of the hook's
/// bindings through a trait of its own, `__TembraNewtype` the export, `__TembraImportNewtype` the
/// import, implemented next to it, which spells its field there.
#[test]
fn free_json_and_a_newtype_cross_beside_a_resource_and_into_a_derived_hook() {
    let module = expanded(
        PACKAGE,
        "mod book {
            pub struct Code(String);
            pub struct Event { pub data: serde_json::Value, pub code: Code }
            #[hook(composition = bail, input = Event)]
            pub struct Audit;
            #[hook(composition = waterfall, input = Code)]
            pub struct Coded;
            pub mod ledger {
                use super::Code;
                #[wit_resource]
                pub struct Ticket;
                impl Ticket { #[constructor] pub fn new() -> Self { Ticket } }
                #[service]
                pub struct Ledger;
                impl Ledger {
                    pub fn issue() -> (Ticket, Code) { todo!() }
                    pub fn noted() -> (Ticket, serde_json::Value) { todo!() }
                }
            }
        }",
    );
    let wit = self::wit(&module);
    for expected in [
        "record event {\n    data: string,\n    code: string,\n  }",
        "interface coded {\n  apply: func(input: string) -> string;\n}",
        "issue: func() -> tuple<ticket, string>;\n  noted: func() -> tuple<ticket, string>;",
    ] {
        assert!(wit.contains(expected), "{expected}\n{wit}");
    }
    let generated = tokens(&module);
    let ledger = "super :: exports :: example :: book :: ledger";
    let import = "self :: example :: book :: audit";
    let into = ":: core :: convert :: Into :: into";
    for expected in [
        format!("fn issue () -> ({ledger} :: Ticket , < Code as super :: __TembraNewtype > :: Bindings ,) {{ {{ let (item0 , item1 ,) = Ledger :: issue () ; ({ledger} :: Ticket :: new (item0) , < Code as super :: __TembraNewtype > :: __tembra_into_bindings (item1) ,) }} }}"),
        format!("fn noted () -> ({ledger} :: Ticket , __tembra_alloc :: string :: String ,) {{ {{ let (item0 , item1 ,) = Ledger :: noted () ; ({ledger} :: Ticket :: new (item0) , match serde_json :: to_string (& item1) {{"),
        format!("impl :: core :: convert :: From < Event > for {import} :: Event {{ fn from (value : Event) -> Self {{ Self {{ data : match serde_json :: to_string (& value . data) {{"),
        "code : < Code as __TembraNewtype > :: __tembra_into_bindings (value . code) } } }".to_owned(),
        "code : < Code as __TembraImportNewtype > :: __tembra_into_import (value . code) } } }".to_owned(),
        "impl __TembraImportNewtype for Code { type Import = String ;".to_owned(),
        "fn __tembra_into_import (self) -> Self :: Import { :: core :: convert :: Into :: into (self . 0) } }".to_owned(),
        "fn apply (_input : exports :: example :: book :: audit :: Event) -> :: core :: option :: Option < exports :: example :: book :: audit :: Event > {".to_owned(),
        format!("let input : {import} :: Event = {into} (input) ;"),
        format!("let answer = {import} :: apply (& input) ; answer . map (| item | {into} (item))"),
        "fn apply (_input : < Code as __TembraNewtype > :: Bindings) -> < Code as __TembraNewtype > :: Bindings {".to_owned(),
        "let input : < Code as __TembraImportNewtype > :: Import = < Code as __TembraImportNewtype > :: __tembra_into_import (input) ;".to_owned(),
        "let answer = self :: example :: book :: coded :: apply (& input) ; < Code as __TembraImportNewtype > :: __tembra_from_import (answer)".to_owned(),
    ] {
        assert!(generated.contains(&expected), "{expected}\n{generated}");
    }
}

/// Each codec is declared inside the function registering its service, so two services whose
/// names and methods meet in one name, `Ledger::count_words` and `LedgerCount::words`, each keep
/// their own: the module's functions and constants are only `orb()`, `orb_named`, the manifest's
/// constant and the registrations, functions of the registry of the module.
#[test]
fn a_codec_is_declared_inside_the_registration_of_its_service() {
    let module = expanded(
        PACKAGE,
        "mod book {
            pub mod ledger {
                #[service]
                pub struct Ledger;
                impl Ledger { pub fn count_words(text: String) -> u32 { 0 } }
            }
            pub mod ledger_count {
                #[service]
                pub struct LedgerCount;
                impl LedgerCount { pub fn words(text: String) -> u64 { 0 } }
            }
        }",
    );
    let native = [
        native(&module, &[]),
        native(&module, &["ledger"]),
        native(&module, &["ledger_count"]),
    ]
    .join(" ");
    let items = syn::parse_str::<syn::File>(&native).unwrap().items;
    let names: Vec<String> = items
        .iter()
        .flat_map(|item| match item {
            Item::Fn(function) => vec![function.sig.ident.to_string()],
            Item::Const(constant) => vec![constant.ident.to_string()],
            Item::Impl(implementation)
                if quote::ToTokens::to_token_stream(&implementation.self_ty)
                    .to_string()
                    .starts_with("super :: __TembraRegistry <") =>
            {
                implementation
                    .items
                    .iter()
                    .filter_map(|item| match item {
                        syn::ImplItem::Fn(function) => Some(function.sig.ident.to_string()),
                        _ => None,
                    })
                    .collect()
            }
            _ => Vec::new(),
        })
        .collect();
    assert_eq!(
        names,
        [
            "_",
            "orb",
            "orb_named",
            "__tembra_service_ledger",
            "__tembra_service_ledger_count"
        ]
    );
    for expected in [
        "fn __tembra_service_ledger (orb : & str) -> :: tembra :: Service < () > { const __TEMBRA_CODEC_COUNT_WORDS : :: tembra :: Codec < (String ,) , u32 >",
        "fn __tembra_service_ledger_count (orb : & str) -> :: tembra :: Service < () > { const __TEMBRA_CODEC_WORDS : :: tembra :: Codec < (String ,) , u64 >",
    ] {
        assert!(native.contains(expected), "{expected}\n{native}");
    }
}

/// Each type of the module that enters the WIT reads and writes its JSON through a hidden trait of
/// the Orb module, implemented in the type's own module: a record by the bindings' fields, keyed
/// by the lowerCamelCase form of their WIT names; an enum by the WIT names of its cases; a variant
/// as `{tag, val}`; the author's enum with a case with named fields by its own cases and fields. A
/// method's codec reads and writes them through the trait, as the author names them, and a `Result`
/// as `{tag, val}`.
#[test]
fn each_type_of_the_module_gets_its_json() {
    let module = expanded(
        PACKAGE,
        "mod book {
            pub mod shapes {
                pub struct Point { pub x: i64, pub line_width: f32 }
                pub enum Heading { North, SouthWest }
            }
            pub enum Mark { Dot, Cross(shapes::Point), Label { text: String, at: shapes::Point } }
            pub struct Pen { pub filled: bool, pub dashed_line: bool }
            pub enum Glyph { Blank, Stroke(Pen) }
            pub mod ledger {
                use super::{Glyph, Mark, shapes};
                #[service]
                pub struct Ledger;
                impl Ledger {
                    pub fn place(mark: Mark, heading: shapes::Heading) -> Result<shapes::Point, String> { todo!() }
                    pub fn draw(glyph: Glyph) -> Result<(), ()> { todo!() }
                }
            }
        }",
    );
    let root = native(&module, &[]);
    let shapes = native(&module, &["shapes"]);
    for expected in [
        "# [allow (dead_code)] trait __TembraBoundary : :: core :: marker :: Sized { # [doc = r\" Read a value from its JSON, or refuse it with a message.\"] fn decode (value : :: tembra :: serde_json :: Value ,) -> :: core :: result :: Result < Self , :: std :: string :: String > ;",
        // The author's enum, the macro converts, by its own cases and fields.
        "impl __TembraBoundary for Mark {",
        "(\"cross\" , :: core :: option :: Option :: Some (item)) => < shapes :: Point as __TembraBoundary > :: decode (item) . map (Self :: Cross) ,",
        "(\"label\" , :: core :: option :: Option :: Some (item)) => match item { :: tembra :: serde_json :: Value :: Object (mut object) => { let record = Self :: Label { text : match object . remove (\"text\") {",
        "(\"dot\" , :: core :: option :: Option :: None) => :: core :: result :: Result :: Ok (Self :: Dot) ,",
        "Self :: Label { text : __tembra_0 , at : __tembra_1 } =>",
        // A struct of `bool` fields is a record, by the bindings' fields.
        "impl __TembraBoundary for Pen {",
        "dashed_line : match object . remove (\"dashedLine\") {",
        // The bindings' variant, by the bindings' cases.
        "impl __TembraBoundary for Glyph {",
        "Self :: Stroke (item) =>",
        "< Pen as __TembraBoundary > :: encode (item) ?",
    ] {
        assert!(root.contains(expected), "{expected}\n{root}");
    }
    let ledger = native(&module, &["ledger"]);
    for expected in [
        // The methods' codecs, in the service's module, through the trait, as the method names
        // the types.
        "< Mark as super :: __TembraBoundary > :: decode (__tembra_0) ?",
        "< shapes :: Heading as super :: __TembraBoundary > :: decode (__tembra_1) ?",
        ":: core :: result :: Result :: Ok (item) => :: core :: result :: Result :: < :: tembra :: serde_json :: Value , :: std :: string :: String > :: Ok (:: tembra :: serde_json :: Value :: Object (:: core :: iter :: FromIterator :: from_iter ([(:: std :: string :: String :: from (\"tag\") , :: tembra :: serde_json :: Value :: String (:: std :: string :: String :: from (\"ok\")) ,) , (:: std :: string :: String :: from (\"val\") , < shapes :: Point as super :: __TembraBoundary > :: encode (item) ?) ,])))",
        ":: core :: result :: Result :: Err (()) => :: core :: result :: Result :: < :: tembra :: serde_json :: Value , :: std :: string :: String > :: Ok (:: tembra :: serde_json :: Value :: Object (:: core :: iter :: FromIterator :: from_iter ([(:: std :: string :: String :: from (\"tag\") , :: tembra :: serde_json :: Value :: String (:: std :: string :: String :: from (\"err\")) ,) ,])))",
    ] {
        assert!(ledger.contains(expected), "{expected}\n{ledger}");
    }
    for expected in [
        // The bindings' record, by the bindings' fields and lowerCamelCase keys.
        "impl super :: __TembraBoundary for Point {",
        "line_width : match object . remove (\"lineWidth\") { :: core :: option :: Option :: Some (item) =>",
        "\"expected a finite f32 other than -0, got {}\"",
        "\"expected an integer, got -0\"",
        "let Self { x : __tembra_0 , line_width : __tembra_1 } = self ;",
        // The bindings' enum, by the WIT names of its cases.
        "impl super :: __TembraBoundary for Heading {",
        "\"south-west\" => :: core :: result :: Result :: Ok (Self :: SouthWest) ,",
        "Self :: SouthWest => \"south-west\" ,",
    ] {
        assert!(shapes.contains(expected), "{expected}\n{shapes}");
    }
}

/// Floats cross as the boundary carries them: a finite number other than `-0`, which an `f32`
/// reads only when it narrows to such a number too, and writes as the `f64` it widens to; the
/// codec never lets serde write `null` for a number it cannot write.
#[test]
fn a_float_crosses_only_when_finite_and_no_negative_zero() {
    let module = expanded(
        PACKAGE,
        "mod book {
            pub mod ledger {
                #[service]
                pub struct Ledger;
                impl Ledger { pub fn ratio(a: f32, b: f64) -> f32 { 0.0 } }
            }
        }",
    );
    let native = native(&module, &["ledger"]);
    for expected in [
        "match __tembra_0 { :: tembra :: serde_json :: Value :: Number (number) => match number . as_f64 () { :: core :: option :: Option :: Some (wide) if (wide . is_finite () && ! (wide == 0.0 && wide . is_sign_negative ())) => { let narrow = wide as f32 ; if (narrow . is_finite () && ! (narrow == 0.0 && narrow . is_sign_negative ())) { :: core :: result :: Result :: Ok (narrow) } else { :: core :: result :: Result :: Err (:: std :: format ! (\"expected a finite f32 other than -0, got {}\" , number)) } }",
        "item => :: tembra :: serde_json :: from_value :: < f32 > (item) . map_err (| error | error . to_string ()) ,",
        ":: core :: option :: Option :: Some (wide) if (wide . is_finite () && ! (wide == 0.0 && wide . is_sign_negative ())) => :: core :: result :: Result :: Ok (wide) , _ => :: core :: result :: Result :: Err (:: std :: format ! (\"expected a finite f64 other than -0, got {}\" , number)) ,",
        "encode : | value | { { let wide = :: core :: convert :: Into :: < f64 > :: into (value) ; match :: tembra :: serde_json :: Number :: from_f64 (wide) { :: core :: option :: Option :: Some (number) if (wide . is_finite () && ! (wide == 0.0 && wide . is_sign_negative ())) => { :: core :: result :: Result :: Ok (:: tembra :: serde_json :: Value :: Number (number)) } _ => :: core :: result :: Result :: Err (:: std :: format ! (\"cannot write {}: the boundary carries finite numbers other than -0\" , wide)) , } } }",
    ] {
        assert!(native.contains(expected), "{expected}\n{native}");
    }
    assert!(!native.contains("to_value"), "{native}");
}

/// A struct marked `#[inputs]` is the argument of `orb(..)`, and of `orb_named(..)` after the name
/// and the API version: the author's struct, as written but for the marker, whatever its fields
/// hold, and no type of the WIT. In a sub-module, the Orb module names it by its path.
#[test]
fn the_inputs_are_the_argument_of_orb() {
    let service = "pub mod ledger { #[service] pub struct Ledger; impl Ledger { pub fn count() -> u32 { 0 } } }";
    let module = expanded(
        PACKAGE,
        &format!(
            "mod book {{
                use std::rc::Rc;
                #[inputs]
                pub struct Inputs {{ pub label: String, pub scale: Rc<dyn Fn(u32) -> u32> }}
                {service}
            }}"
        ),
    );
    let root = native(&module, &[]);
    for expected in [
        "pub fn orb (inputs : Inputs) -> :: tembra :: Result < :: tembra :: Orb > { orb_named (\"book\" , 1u32 , inputs) }",
        "pub fn orb_named (name : & str , api_version : u32 , inputs : Inputs) -> :: tembra :: Result < :: tembra :: Orb >",
    ] {
        assert!(root.contains(expected), "{expected}\n{root}");
    }
    let tokens = tokens(&module);
    assert!(
        tokens.contains(
            "pub struct Inputs { pub label : String , pub scale : Rc < dyn Fn (u32) -> u32 > }"
        ),
        "{tokens}"
    );
    assert!(!tokens.contains("inputs ]"), "{tokens}");
    assert!(!wit(&module).contains("record"), "{}", wit(&module));
    let module = expanded(
        PACKAGE,
        &format!(
            "mod book {{ pub mod host {{ #[inputs] pub struct Lent {{ pub label: String }} }} {service} }}"
        ),
    );
    let root = native(&module, &[]);
    assert!(
        root.contains("pub fn orb (inputs : host :: Lent)"),
        "{root}"
    );
}

/// An Orb has one `#[inputs]` struct, without options or generic parameters, which the Orb
/// module can name.
#[test]
fn inputs_are_refused_when_ill_formed() {
    let service = "pub mod ledger { #[service] pub struct Ledger; impl Ledger { pub fn count() -> u32 { 0 } } }";
    for (items, message) in [
        (
            "#[inputs] pub struct Lent { pub a: u32 } #[inputs] pub struct Borrowed { pub b: u32 }",
            "`Lent` and `Borrowed` are both marked #[inputs]; an Orb has one, the argument of `orb(..)`",
        ),
        (
            "#[inputs(shared)] pub struct Lent { pub a: u32 }",
            "#[inputs] takes no options",
        ),
        (
            "#[inputs] pub struct Lent<T> { pub a: T }",
            "`Lent` is the argument of `orb(..)`: it takes no generic parameter",
        ),
    ] {
        let error = refused(PACKAGE, &format!("mod book {{ {items} {service} }}"));
        assert_eq!(error, message, "{items}");
    }
}

/// A service with a function marked `#[create]` is built by it, once per object: `orb(..)` shares
/// the inputs as one `Rc`, the registration takes them, and the factory calls the create with them
/// and the object's `Declaration`. What it returns is the service's environment: a method
/// borrowing `&self` is called on it, through the service's type, so that no method of the `Rc`
/// holding it is called in its place, any other as before; a service without a create takes no
/// inputs. The receiver stays out of the WIT, and the component has no bridge for such a service,
/// whose objects only the native side builds.
#[test]
fn a_service_with_a_create_is_built_by_it() {
    let module = expanded(
        PACKAGE,
        "mod book {
            #[inputs]
            pub struct Inputs { pub base: u32 }
            pub mod ledger {
                use super::Inputs;
                #[service]
                pub struct Ledger { base: u32 }
                impl Ledger {
                    #[create]
                    fn create(inputs: &Inputs, declaration: &Declaration) -> tembra::Result<Self> {
                        Ok(Self { base: inputs.base })
                    }
                    pub fn count(&self) -> u32 { self.base }
                    pub async fn total(&self, extra: u32) -> u32 { self.base + extra }
                    pub fn zero() -> u32 { 0 }
                }
            }
            pub mod plain {
                #[service]
                pub struct Plain;
                impl Plain { pub fn one() -> u32 { 1 } }
            }
        }",
    );
    let root = native(&module, &[]);
    for expected in [
        "pub fn orb (inputs : Inputs) -> :: tembra :: Result < :: tembra :: Orb > { orb_named (\"book\" , 1u32 , inputs) }",
        "pub fn orb_named (name : & str , api_version : u32 , inputs : Inputs) -> :: tembra :: Result < :: tembra :: Orb > { let inputs = :: std :: rc :: Rc :: new (inputs) ; :: core :: result :: Result :: Ok (:: tembra :: Orb :: new (name , api_version) . service (self :: __TembraRegistry :: < 1 > :: __tembra_service_ledger (name , & inputs)) . service (self :: __TembraRegistry :: < 2 > :: __tembra_service_plain (name))) }",
    ] {
        assert!(root.contains(expected), "{expected}\n{root}");
    }
    let ledger = native(&module, &["ledger"]);
    for expected in [
        "pub (crate) fn __tembra_service_ledger (orb : & str , inputs : & :: std :: rc :: Rc < super :: Inputs >) -> :: tembra :: Service < Ledger > { const __TEMBRA_CODEC_COUNT :",
        "} ; let inputs = :: std :: rc :: Rc :: clone (inputs) ; :: tembra :: Service :: new (:: std :: format ! (\"{}::{}\" , orb , \"example:book/ledger@1.0.0\") , { move | declaration : :: tembra :: Declaration | { let __tembra_built = Ledger :: create (& inputs , & declaration) ? ; :: core :: result :: Result :: Ok (__tembra_built) } })",
        ". method_with (\"count\" , | __tembra_self : :: std :: rc :: Rc < Ledger > , __tembra_context : :: tembra :: Context , () : () | async move { __tembra_context . check () ? ; :: core :: result :: Result :: Ok (Ledger :: count (& * __tembra_self)) } , __TEMBRA_CODEC_COUNT ,)",
        ":: core :: result :: Result :: Ok (Ledger :: total (& * __tembra_self , extra) . await)",
        ". method_with (\"zero\" , | _ , __tembra_context : :: tembra :: Context , () : () | async move { __tembra_context . check () ? ; :: core :: result :: Result :: Ok (Ledger :: zero ()) } , __TEMBRA_CODEC_ZERO ,)",
    ] {
        assert!(ledger.contains(expected), "{expected}\n{ledger}");
    }
    let plain = native(&module, &["plain"]);
    for expected in [
        "pub (crate) fn __tembra_service_plain (orb : & str) -> :: tembra :: Service < () > { const __TEMBRA_CODEC_ONE :",
        "} ; :: tembra :: Service :: new (:: std :: format ! (\"{}::{}\" , orb , \"example:book/plain@1.0.0\") , { move | _ : :: tembra :: Declaration | { let __tembra_built = () ; :: core :: result :: Result :: Ok (__tembra_built) } })",
    ] {
        assert!(plain.contains(expected), "{expected}\n{plain}");
    }
    let derived = wit(&module);
    assert!(
        derived.contains("interface ledger {\n  count: func() -> u32;\n  total: async func(extra: u32) -> u32;\n  zero: func() -> u32;\n}"),
        "{derived}"
    );
    let tokens = tokens(&module);
    assert!(
        tokens.contains("impl super :: exports :: example :: book :: plain :: Guest for super :: __TembraExports"),
        "{tokens}"
    );
    assert!(!tokens.contains(":: ledger :: Guest for"), "{tokens}");
    // A service of a sub-module takes the inputs by their path from its module; a create that is
    // `pub` is no method.
    let module = expanded(
        PACKAGE,
        "mod book {
            #[inputs]
            pub struct Inputs { pub base: u32 }
            pub mod shelf {
                #[service]
                pub struct Shelf { base: u32 }
                impl Shelf {
                    #[create]
                    pub fn create(inputs: &super::Inputs, declaration: &Declaration) -> tembra::Result<Self> {
                        Ok(Self { base: inputs.base })
                    }
                    pub fn count(&self) -> u32 { self.base }
                }
            }
        }",
    );
    let derived = wit(&module);
    assert!(
        derived.contains("interface shelf {\n  count: func() -> u32;\n}"),
        "{derived}"
    );
    let root = native(&module, &[]);
    assert!(
        root.contains(
            ". service (self :: __TembraRegistry :: < 1 > :: __tembra_service_shelf (name , & inputs))"
        ),
        "{root}"
    );
    let shelf = native(&module, &["shelf"]);
    assert!(
        shelf.contains(
            "pub (crate) fn __tembra_service_shelf (orb : & str , inputs : & :: std :: rc :: Rc < super :: Inputs >) -> :: tembra :: Service < Shelf >"
        ),
        "{shelf}"
    );
}

/// A `#[create]` is a function of a `#[service]` struct's impl block, one per service, that takes
/// the Orb's inputs and the object's `Declaration` by reference and returns the service; the Orb
/// has `#[inputs]`. A service with fields needs one, and so does a method borrowing `&self`, the
/// only way a method borrows the service.
#[test]
fn a_create_is_refused_when_ill_formed() {
    let inputs = "#[inputs] pub struct Inputs { pub base: u32 }";
    let create = "#[create] fn create(inputs: &Inputs, declaration: &Declaration) -> tembra::Result<Self> { todo!() }";
    for (items, message) in [
        (
            format!(
                "pub mod ledger {{ #[service] pub struct Ledger; impl Ledger {{ {create} pub fn count() -> u32 {{ 0 }} }} }}"
            ),
            "`Ledger::create` is marked #[create], which takes the Orb's inputs: mark the struct `orb(..)` takes #[inputs]",
        ),
        (
            format!(
                "{inputs} pub mod ledger {{ #[service] pub struct Ledger; impl Ledger {{ #[create] fn create(inputs: Inputs, declaration: &Declaration) -> tembra::Result<Self> {{ todo!() }} pub fn count() -> u32 {{ 0 }} }} }}"
            ),
            "#[create] marks `fn(&Inputs, &Declaration) -> tembra::Result<Self>` of a #[service] struct",
        ),
        (
            format!(
                "{inputs} pub mod ledger {{ #[service] pub struct Ledger; impl Ledger {{ #[create] fn create(&self, declaration: &Declaration) -> tembra::Result<Self> {{ todo!() }} pub fn count() -> u32 {{ 0 }} }} }}"
            ),
            "#[create] marks `fn(&Inputs, &Declaration) -> tembra::Result<Self>` of a #[service] struct",
        ),
        (
            format!(
                "{inputs} pub mod ledger {{ #[service] pub struct Ledger; impl Ledger {{ {create} {} pub fn count() -> u32 {{ 0 }} }} }}",
                create.replace("fn create", "fn build")
            ),
            "`Ledger` has two functions marked #[create]",
        ),
        (
            format!(
                "{inputs} pub struct Other; impl Other {{ {create} }} pub mod ledger {{ #[service] pub struct Ledger; impl Ledger {{ pub fn count() -> u32 {{ 0 }} }} }}"
            ),
            "#[create] marks a function of a #[service] struct; `Other` is not one",
        ),
        (
            format!(
                "{inputs} pub mod ledger {{ #[service] pub struct Ledger {{ base: u32 }} impl Ledger {{ pub fn count() -> u32 {{ 0 }} }} }}"
            ),
            "`Ledger` has fields, which a #[create] builds: give it a function marked #[create], `fn(&Inputs, &Declaration) -> tembra::Result<Self>`, or make it a unit struct",
        ),
        (
            format!(
                "{inputs} pub mod ledger {{ #[service] pub struct Ledger; impl Ledger {{ pub fn count(&self) -> u32 {{ 0 }} }} }}"
            ),
            "`Ledger::count` borrows `&self`, which a #[create] builds: give `Ledger` a function marked #[create], or remove self",
        ),
        (
            format!(
                "{inputs} pub mod ledger {{ #[service] pub struct Ledger; impl Ledger {{ {create} pub fn count(&mut self) -> u32 {{ 0 }} }} }}"
            ),
            "a method borrows `&self`; change the service through Cell or RefCell",
        ),
    ] {
        let error = refused(PACKAGE, &format!("mod book {{ {items} }}"));
        assert_eq!(error, message, "{items}");
    }
}

/// `#[service(key = main)]` and `#[service(principal = "..")]` guard the address of the service's
/// objects: the native factory refuses another key, or another principal, as forbidden with the
/// reason `key` or `principal`, before it builds the object, with its create when it has one. The
/// guards are no part of the WIT or of the manifest.
#[test]
fn an_address_guard_refuses_another_key_or_principal() {
    let key = "if address . key != [\"main\"] { return :: core :: result :: Result :: Err (:: tembra :: Error :: new (:: tembra :: Code :: Forbidden , \"key\" , \"the objects of example:book/ledger@1.0.0 use the key main\")) ; }";
    let principal = "if address . principal != \"host\" { return :: core :: result :: Result :: Err (:: tembra :: Error :: new (:: tembra :: Code :: Forbidden , \"principal\" , \"the objects of example:book/ledger@1.0.0 belong to the principal host\")) ; }";
    let module = expanded(PACKAGE, &ledger("#[service(key = main)]"));
    let generated = native(&module, &["ledger"]);
    assert!(
        generated.contains(&format!(
            ":: tembra :: Service :: new (:: std :: format ! (\"{{}}::{{}}\" , orb , \"example:book/ledger@1.0.0\") , {{ move | declaration : :: tembra :: Declaration | {{ let address = declaration . address () ? ; {key} let __tembra_built = () ; :: core :: result :: Result :: Ok (__tembra_built) }} }})"
        )),
        "{generated}"
    );
    assert!(!generated.contains("address . principal"), "{generated}");
    assert_eq!(wit(&module), wit(&expanded(PACKAGE, &ledger("#[service]"))));
    assert_eq!(manifest(&module), None);
    let module = expanded(PACKAGE, &ledger("#[service(principal = \"host\")]"));
    let generated = native(&module, &["ledger"]);
    assert!(
        generated.contains(&format!(
            "| declaration : :: tembra :: Declaration | {{ let address = declaration . address () ? ; {principal} let __tembra_built = () ; :: core :: result :: Result :: Ok (__tembra_built) }}"
        )),
        "{generated}"
    );
    assert!(!generated.contains("address . key"), "{generated}");
    // Both, with the ownership policy, and before a create.
    let module = expanded(
        PACKAGE,
        "mod book {
            #[inputs]
            pub struct Inputs { pub base: u32 }
            pub mod ledger {
                use super::Inputs;
                #[service(key = main, principal = \"host\", lifetime = host)]
                pub struct Ledger { base: u32 }
                impl Ledger {
                    #[create]
                    fn create(inputs: &Inputs, declaration: &Declaration) -> tembra::Result<Self> {
                        Ok(Self { base: inputs.base })
                    }
                    pub fn count(&self) -> u32 { self.base }
                }
            }
        }",
    );
    let generated = native(&module, &["ledger"]);
    for expected in [
        format!(
            "move | declaration : :: tembra :: Declaration | {{ let address = declaration . address () ? ; {key} {principal} let __tembra_built = Ledger :: create (& inputs , & declaration) ? ; :: core :: result :: Result :: Ok (__tembra_built) }}"
        ),
        ". lifetime (:: tembra :: core :: Lifetime :: Host , 0u32)".to_owned(),
    ] {
        assert!(generated.contains(&expected), "{expected}\n{generated}");
    }
    let error = refused(PACKAGE, &ledger("#[service(key = owner)]"));
    assert_eq!(
        error,
        "the key guard is `key = main`: an object's key is then [\"main\"]"
    );
}

/// The host creates a host-lifetime object as `main` for the principal `host` when it installs the
/// Orb, so a guard naming another principal would refuse it there: the macro refuses the
/// combination, in either order, and keeps the guard of the principal `host`.
#[test]
fn a_host_lifetime_guards_no_other_principal() {
    let message = "host-lifetime objects belong to the principal host: the host creates them for itself when it installs the Orb, and `principal = \"alice\"` would refuse them";
    for attribute in [
        "#[service(lifetime = host, principal = \"alice\")]",
        "#[service(principal = \"alice\", key = main, lifetime = host)]",
    ] {
        assert_eq!(refused(PACKAGE, &ledger(attribute)), message, "{attribute}");
    }
    let module = expanded(
        PACKAGE,
        &ledger("#[service(lifetime = host, principal = \"host\")]"),
    );
    let generated = native(&module, &["ledger"]);
    assert!(
        generated.contains("if address . principal != \"host\""),
        "{generated}"
    );
}

/// The function marked `#[root]` is the Orb's create: `orb(..)` shares the inputs as one `Rc` and
/// hands `Orb::create` a closure calling the root with them and the Orb's `Declaration`. The root
/// stays the author's function, as written but for the marker, and its value no type of the WIT.
/// The Orb module calls it through a function of the registry of the root's module, written there,
/// which repeats the root's parameters and result and calls it as written, so that a root in a
/// sub-module the Orb module cannot see runs all the same.
#[test]
fn the_root_is_the_create_of_the_orb() {
    let service = "pub mod ledger { #[service] pub struct Ledger; impl Ledger { pub fn count() -> u32 { 0 } } }";
    let module = expanded(
        PACKAGE,
        &format!(
            "mod book {{
                #[inputs]
                pub struct Inputs {{ pub base: u32 }}
                pub struct Shared {{ pub base: u32 }}
                #[root]
                fn shared(inputs: &Inputs, declaration: &Declaration) -> tembra::Result<Shared> {{
                    Ok(Shared {{ base: inputs.base }})
                }}
                {service}
            }}"
        ),
    );
    let root = native(&module, &[]);
    assert!(
        root.contains(
            "pub fn orb_named (name : & str , api_version : u32 , inputs : Inputs) -> :: tembra :: Result < :: tembra :: Orb > { let inputs = :: std :: rc :: Rc :: new (inputs) ; :: core :: result :: Result :: Ok (:: tembra :: Orb :: new (name , api_version) . create ({ let inputs = :: std :: rc :: Rc :: clone (& inputs) ; move | declaration | self :: __TembraRegistry :: < 0 > :: __tembra_root (& inputs , & declaration) }) . service (self :: __TembraRegistry :: < 1 > :: __tembra_service_ledger (name))) }"
        ),
        "{root}"
    );
    let tokens = tokens(&module);
    assert!(
        tokens.contains(
            "fn shared (inputs : & Inputs , declaration : & Declaration) -> tembra :: Result < Shared > { Ok (Shared { base : inputs . base }) }"
        ),
        "{tokens}"
    );
    assert!(!tokens.contains("root ]"), "{tokens}");
    assert_eq!(
        wit(&module),
        wit(&expanded(PACKAGE, &format!("mod book {{ {service} }}")))
    );
    let module = expanded(
        PACKAGE,
        &format!(
            "mod book {{
                #[inputs]
                pub struct Inputs {{ pub base: u32 }}
                pub mod shared {{
                    #[root]
                    pub(super) fn open(inputs: &super::Inputs, declaration: &Declaration) -> tembra::Result<u32> {{
                        Ok(inputs.base)
                    }}
                }}
                {service}
            }}"
        ),
    );
    let root = native(&module, &[]);
    assert!(
        root.contains(
            ". create ({ let inputs = :: std :: rc :: Rc :: clone (& inputs) ; move | declaration | self :: __TembraRegistry :: < 1 > :: __tembra_root (& inputs , & declaration) })"
        ),
        "{root}"
    );
    let shared = native(&module, &["shared"]);
    assert!(
        shared.contains(
            "impl super :: __TembraRegistry < 1 > { # [doc = \" The Orb's root, `open`, which `orb_named` calls through the registry of its module.\"] pub (crate) fn __tembra_root (__tembra_inputs : & super :: Inputs , __tembra_declaration : & Declaration ,) -> tembra :: Result < u32 > { self :: open (__tembra_inputs , __tembra_declaration) } }"
        ),
        "{shared}"
    );
}

/// A `#[root]` is a free function of the module, the Orb's one, without options, that takes the
/// Orb's inputs and its `Declaration` by reference and returns the root's value; the Orb has
/// `#[inputs]`, and the Orb module can call it.
#[test]
fn a_root_is_refused_when_ill_formed() {
    let inputs = "#[inputs] pub struct Inputs { pub base: u32 }";
    let root = "#[root] fn shared(inputs: &Inputs, declaration: &Declaration) -> tembra::Result<u32> { todo!() }";
    let shape = "#[root] marks `fn(&Inputs, &Declaration) -> tembra::Result<T>`, a free function of the module";
    for (items, message) in [
        (
            root.to_owned(),
            "`shared` is marked #[root], which takes the Orb's inputs: mark the struct `orb(..)` takes #[inputs]",
        ),
        (
            format!("{inputs} {root} {}", root.replace("fn shared", "fn other")),
            "`shared` and `other` are both marked #[root]; an Orb has one, its create",
        ),
        (
            format!("{inputs} {}", root.replace("#[root]", "#[root(shared)]")),
            "#[root] takes no options",
        ),
        (
            format!("{inputs} {}", root.replace("fn shared", "async fn shared")),
            shape,
        ),
        (
            format!(
                "{inputs} {}",
                root.replace("inputs: &Inputs", "inputs: Inputs")
            ),
            shape,
        ),
        (
            format!("{inputs} {}", root.replace("inputs: &Inputs, ", "")),
            shape,
        ),
        (
            format!(
                "{inputs} {}",
                root.replace(" -> tembra::Result<u32> { todo!() }", " {}")
            ),
            shape,
        ),
        (
            format!("{inputs} pub struct Shared; impl Shared {{ {root} }}"),
            "#[root] goes on a free function of the module, not in an impl block",
        ),
        (
            format!("{inputs} pub struct Shared; impl Clone for Shared {{ {root} }}"),
            "#[root] goes on a free function of the module, not in an impl block",
        ),
    ] {
        let error = refused(
            PACKAGE,
            &format!(
                "mod book {{ {items} pub mod ledger {{ #[service] pub struct Ledger; impl Ledger {{ pub fn count() -> u32 {{ 0 }} }} }} }}"
            ),
        );
        assert_eq!(error, message, "{items}");
    }
}

/// A module with every marker that makes a module native only.
const NATIVE_ONLY: &str = "mod book {
    #[inputs]
    pub struct Inputs { pub base: u32 }
    #[root]
    fn shared(inputs: &Inputs, declaration: &Declaration) -> tembra::Result<u32> { Ok(0) }
    pub mod ledger {
        use super::Inputs;
        #[service(key = main, principal = \"host\")]
        pub struct Ledger { base: u32 }
        impl Ledger {
            #[create]
            fn create(inputs: &Inputs, declaration: &Declaration) -> tembra::Result<Self> {
                Ok(Self { base: inputs.base })
            }
            pub fn count(&self) -> u32 { self.base }
            pub fn owner(context: &Context) -> String { String::new() }
            pub fn divide(a: u32, b: u32) -> tembra::Result<u32> { Ok(a / b) }
            #[local]
            pub fn rewind(&self) {}
        }
    }
}";

/// The analysis lists what makes a module native only, each marker as the guide names it: those
/// the scan finds, in its order, then those of the services' methods, in the order written; a
/// module a component could serve has none.
#[test]
fn the_analysis_lists_what_makes_a_module_native_only() {
    let markers = |module: &str| {
        let module: ItemMod = syn::parse_str(module).unwrap();
        let analysis = super::analyze(options(PACKAGE, None), module)
            .unwrap_or_else(|error| panic!("{error}"));
        analysis
            .native_only
            .iter()
            .map(|marker| marker.name.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        markers(NATIVE_ONLY),
        [
            "#[inputs]",
            "#[root]",
            "key = main",
            "principal = \"host\"",
            "#[create]",
            "&Context",
            "tembra::Result",
            "#[local]"
        ]
    );
    assert!(markers(&ledger("#[service]")).is_empty());
}

/// A component build refuses a native-only module: under the wasm32 gate, each marker that makes
/// it native only is a compile error at the marker, which names it, and a module with several
/// markers gets one for each, all reported at once. A module a component serves gets none.
#[test]
fn a_component_build_refuses_each_marker_of_a_native_only_module() {
    let refusal = |marker: &str| {
        let message = format!(
            "`{marker}` makes this module native only, which a component build refuses: leave it out of a component, or compile the module for native targets only, under `#[cfg(not(target_arch = \"wasm32\"))]`"
        );
        quote::quote!(#[cfg(target_arch = "wasm32")] ::core::compile_error!(#message);).to_string()
    };
    let inputs = "#[inputs] pub struct Inputs { pub base: u32 }";
    let count = "pub mod ledger { #[service] pub struct Ledger; impl Ledger { pub fn count() -> u32 { 0 } } }";
    let create = "pub mod ledger {
        use super::Inputs;
        #[service] pub struct Ledger { base: u32 }
        impl Ledger {
            #[create]
            fn create(inputs: &Inputs, declaration: &Declaration) -> tembra::Result<Self> {
                Ok(Self { base: inputs.base })
            }
            pub fn count(&self) -> u32 { self.base }
        }
    }";
    let root = "#[root] fn shared(inputs: &Inputs, declaration: &Declaration) -> tembra::Result<u32> { Ok(0) }";
    let method = |method: &str| count.replace("pub fn count() -> u32 { 0 }", method);
    for (items, markers) in [
        (format!("{inputs} {count}"), &["#[inputs]"][..]),
        (format!("{inputs} {create}"), &["#[inputs]", "#[create]"]),
        (
            format!("{inputs} {root} {count}"),
            &["#[inputs]", "#[root]"],
        ),
        (
            count.replace("#[service]", "#[service(key = main)]"),
            &["key = main"],
        ),
        (
            count.replace("#[service]", "#[service(principal = \"host\")]"),
            &["principal = \"host\""],
        ),
        (
            method("pub fn owner(context: &Context) -> String { String::new() }"),
            &["&Context"],
        ),
        (
            method("pub fn divide(a: u32, b: u32) -> tembra::Result<u32> { Ok(a / b) }"),
            &["tembra::Result"],
        ),
        (
            method("pub fn count() -> u32 { 0 } #[local] pub fn rewind() {}"),
            &["#[local]"],
        ),
    ] {
        let generated = tokens(&expanded(PACKAGE, &format!("mod book {{ {items} }}")));
        assert_eq!(
            generated.matches("compile_error").count(),
            markers.len(),
            "{items}\n{generated}"
        );
        for marker in markers {
            assert!(
                generated.contains(&refusal(marker)),
                "{marker}\n{generated}"
            );
        }
    }
    let generated = tokens(&expanded(PACKAGE, NATIVE_ONLY));
    let markers = [
        "#[inputs]",
        "#[root]",
        "key = main",
        "principal = \"host\"",
        "#[create]",
        "&Context",
        "tembra::Result",
        "#[local]",
    ];
    assert_eq!(
        generated.matches("compile_error").count(),
        markers.len(),
        "{generated}"
    );
    for marker in markers {
        assert!(
            generated.contains(&refusal(marker)),
            "{marker}\n{generated}"
        );
    }
    let generated = tokens(&expanded(PACKAGE, &ledger("#[service]")));
    assert!(!generated.contains("compile_error"), "{generated}");
}

/// A native-only module may export nothing when what it runs is its root or its root resources:
/// the WIT is then an empty world, and `orb(..)` an Orb of no service whose create is the root, or
/// declares the resources. A module that is not native only, or has nothing to run, still exports
/// something.
#[test]
fn a_native_only_module_may_only_run_its_root() {
    const WORKER: &str = "example:worker@1.0.0";
    let inputs = "#[inputs] pub struct Inputs { pub label: String }";
    let counts = "#[resource] pub struct Counts { pub seen: u32 } impl Counts { #[open] pub fn open() -> Counts { Counts { seen: 0 } } }";
    let module = expanded(
        WORKER,
        &format!(
            "mod worker {{
                {inputs}
                #[root]
                fn start(inputs: &Inputs, declaration: &Declaration) -> tembra::Result<()> {{ Ok(()) }}
            }}"
        ),
    );
    let derived = wit(&module);
    assert!(derived.contains("world worker {\n}"), "{derived}");
    assert!(!derived.contains("interface"), "{derived}");
    let root = native(&module, &[]);
    assert!(
        root.contains(
            ":: core :: result :: Result :: Ok (:: tembra :: Orb :: new (name , api_version) . create ({ let inputs = :: std :: rc :: Rc :: clone (& inputs) ; move | declaration | self :: __TembraRegistry :: < 0 > :: __tembra_root (& inputs , & declaration) })) }"
        ),
        "{root}"
    );
    let module = expanded(WORKER, &format!("mod worker {{ {inputs} {counts} }}"));
    let derived = wit(&module);
    assert!(
        derived.contains("world worker {\n  import tembra:guest/resources@1.0.0;\n  export tembra:guest/resources-init@1.0.0;\n}"),
        "{derived}"
    );
    let root = native(&module, &[]);
    assert!(
        root.contains(
            ":: core :: result :: Result :: Ok (:: tembra :: Orb :: new (name , api_version) . create ({ let resources = :: std :: rc :: Rc :: clone (& resources) ; move | declaration | resources . declare (& declaration) })) }"
        ),
        "{root}"
    );
    assert_eq!(
        refused(WORKER, &format!("mod worker {{ {counts} }}")),
        "nothing to export: mark a unit struct with #[service] and give it an impl block of pub fn, or mark a hook with #[hook]"
    );
    assert_eq!(
        refused(WORKER, &format!("mod worker {{ {inputs} }}")),
        "nothing to export or run: mark a unit struct with #[service] and give it an impl block of pub fn, mark a hook with #[hook], or give the Orb a function marked #[root] or a #[resource]"
    );
}

/// A service of a native-only module may have no method when its create builds its objects, which
/// then only run what the create declares while they are referenced. Its interface is empty in the
/// WIT, and a contract plans no service for an empty interface, so the service has no signature:
/// its registration is a factory, without a signature or a method. A component's service, or one
/// without a create, still has a method.
#[test]
fn a_native_only_service_may_have_no_method() {
    let porter = "pub mod porter {
        use super::Inputs;
        #[service] pub struct Porter;
        impl Porter {
            #[create]
            fn create(inputs: &Inputs, declaration: &Declaration) -> tembra::Result<Self> { Ok(Self) }
        }
    }";
    let module = expanded(
        PACKAGE,
        &format!("mod book {{ #[inputs] pub struct Inputs {{ pub base: u32 }} {porter} }}"),
    );
    let derived = wit(&module);
    assert!(derived.contains("interface porter {\n}"), "{derived}");
    assert!(derived.contains("  export porter;\n"), "{derived}");
    let porter = native(&module, &["porter"]);
    assert!(
        porter.contains(
            ":: tembra :: Service :: new (:: std :: format ! (\"{}::{}\" , orb , \"example:book/porter@1.0.0\") , { move | declaration : :: tembra :: Declaration | { let __tembra_built = Porter :: create (& inputs , & declaration) ? ; :: core :: result :: Result :: Ok (__tembra_built) } }) }"
        ),
        "{porter}"
    );
    assert!(!porter.contains("method_with"), "{porter}");
    assert!(
        !tokens(&module).contains("SIGNATURE"),
        "{}",
        tokens(&module)
    );
    assert_eq!(
        refused(
            PACKAGE,
            "mod book { pub mod ledger { #[service] pub struct Ledger; impl Ledger {} } }"
        ),
        "a service needs at least one pub fn in an impl block"
    );
    // Without a create, its objects would run nothing.
    assert_eq!(
        refused(
            PACKAGE,
            "mod book { #[inputs] pub struct Inputs { pub base: u32 } pub mod ledger { #[service] pub struct Ledger; impl Ledger {} } }"
        ),
        "a service needs at least one pub fn in an impl block, or a function marked #[create] that declares what its objects run"
    );
}

/// The contract an Orb crate carries, written as `cargo tembra build` writes it: only when the
/// macro is given the crate's directory, which `primary_crate_dir` takes from Cargo's variables
/// as `expansion` reads them, so a dependency's is never written and the token tests write nothing.
#[test]
fn the_contract_is_written_into_the_crate_compiled_for_itself_alone() {
    let dir =
        std::env::temp_dir().join(format!("tembra-orb-macro-contract-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let module = || syn::parse_str::<ItemMod>(COUNTER).unwrap();
    let manifest_dir = ("CARGO_MANIFEST_DIR", dir.as_os_str());
    // A dependency: Cargo sets no CARGO_PRIMARY_PACKAGE, and nothing is written.
    let dependency = primary_crate_dir(variables(&[manifest_dir]));
    assert_eq!(dependency, None);
    expand(
        options("example:counter@1.0.0", None),
        module(),
        Ok(Metadata::named("counter")),
        dependency.as_deref(),
    )
    .unwrap();
    assert!(std::fs::read_dir(&dir).unwrap().next().is_none());
    // The crate compiled for itself: Cargo sets CARGO_PRIMARY_PACKAGE to 1.
    let primary = primary_crate_dir(variables(&[
        ("CARGO_PRIMARY_PACKAGE", OsStr::new("1")),
        manifest_dir,
    ]));
    assert_eq!(primary.as_deref(), Some(dir.as_path()));
    let expanded: ItemMod = syn::parse2(
        expand(
            options("example:counter@1.0.0", None),
            module(),
            Ok(Metadata::named("counter")),
            primary.as_deref(),
        )
        .unwrap(),
    )
    .unwrap();
    let contract = dir.join("contract");
    assert_eq!(
        std::fs::read_to_string(contract.join("tally.wit")).unwrap(),
        wit(&expanded)
    );
    // Structural state interfaces belong to this package and need no legacy guest dependency.
    assert!(!contract.join("deps").exists());
    tembra_contracts::Contract::from_dir(&contract, Some("tally")).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

/// Cargo's variables, as `expansion` reads them, from the ones set.
fn variables<'a>(set: &'a [(&str, &OsStr)]) -> impl Fn(&str) -> Option<OsString> + 'a {
    move |name| {
        set.iter()
            .find(|(variable, _)| *variable == name)
            .map(|(_, value)| value.to_os_string())
    }
}

/// Cargo compiles every target of the crate for itself, but only the library's Orb modules are
/// the crate's: those of an integration test or a bench, for which Cargo also sets
/// `CARGO_TARGET_TMPDIR`, and of a binary or an example built as one, for which it sets
/// `CARGO_BIN_NAME`, write nothing into its `contract/`, where they would add their worlds and
/// remove the library's contract of a package they reuse. The variables are those Cargo sets.
#[test]
fn only_the_library_target_writes_the_contract() {
    let dir = Path::new("/ledger");
    let primary = [
        ("CARGO_PRIMARY_PACKAGE", OsStr::new("1")),
        ("CARGO_MANIFEST_DIR", dir.as_os_str()),
    ];
    let library = [
        primary.as_slice(),
        &[("CARGO_CRATE_NAME", OsStr::new("ledger"))],
    ]
    .concat();
    assert_eq!(primary_crate_dir(variables(&library)).as_deref(), Some(dir));
    let tmpdir = ("CARGO_TARGET_TMPDIR", OsStr::new("/ledger/target/tmp"));
    for (target, set) in [
        (
            "an integration test",
            vec![("CARGO_CRATE_NAME", OsStr::new("t")), tmpdir],
        ),
        (
            "a bench",
            vec![("CARGO_CRATE_NAME", OsStr::new("speed")), tmpdir],
        ),
        (
            "a binary",
            vec![
                ("CARGO_CRATE_NAME", OsStr::new("ledger")),
                ("CARGO_BIN_NAME", OsStr::new("ledger")),
            ],
        ),
        (
            "an example built as a binary",
            vec![
                ("CARGO_CRATE_NAME", OsStr::new("host")),
                ("CARGO_BIN_NAME", OsStr::new("host")),
            ],
        ),
    ] {
        let set = [primary.as_slice(), &set].concat();
        assert_eq!(primary_crate_dir(variables(&set)), None, "{target}");
    }
}

/// A module that reads its consumed directory from every place the expansion reads it: an
/// implemented interface and an imported one, a hook it contributes to, an interface imported by
/// key, a type of an import in a derived signature, a local WIT state, and a WASI import,
/// which nests the bundled packages.
/// The derived WIT is resolved as a contract once, which reads the directory as `cargo tembra
/// build` reads it, for the checks of the signatures, of the roles and of the consumed copies of
/// the bundled packages, for the signature of each service, and for what the native side requires
/// of the providers of the imports, the keyed one too, and of the hook contributed to.
#[test]
fn an_expansion_reads_the_consumed_directory_and_the_bundled_packages_once() {
    let dir = consumed(
        "once",
        "package example:ledger@1.0.0;

interface book {
  record entry { label: string, amount: s64 }
  add: func(entry: entry) -> u32;
}

interface guard {
  record admission { value: s32, blocked: bool }
  apply: func(input: admission) -> admission;
}

interface reports {
  record report { total: s64 }
  latest: func() -> report;
}

interface counter {
  add: func(amount: u32) -> u32;
}
",
    );
    let options = Options {
        imports: vec![
            literal("example:ledger/reports@1.0.0"),
            literal("wasi:random/random@0.3.0"),
        ],
        keyed: vec![literal("example:ledger/counter@1.0.0")],
        ..options("example:keeper@1.0.0", Some(&dir))
    };
    let directories = super::wit::DIRECTORY_PARSES.get();
    let bundled = super::wasi::BUNDLED_PARSES.get();
    let resolutions = super::CONTRACT_RESOLUTIONS.get();
    let module = expanded_with(
        options,
        "mod keeper {
            pub mod keeper {
                use super::{book, reports};
                #[state]
                pub struct Kept { pub total: i64, pub last: Option<i64> }
                #[service(\"example:ledger/book@1.0.0\")]
                pub struct Keeper;
                impl Keeper { pub fn add(entry: book::Entry) -> u32 { 0 } }
            }
            #[hook(\"example:ledger/guard@1.0.0\", priority = 1)]
            pub fn admit(input: guard::Admission) -> guard::Admission { input }
            pub mod report {
                use super::{counter_ref, random, reports};
                #[service]
                pub struct Report;
                impl Report {
                    pub fn latest() -> reports::Report { reports::latest() }
                    pub async fn bump(key: String) -> Result<u32, String> {
                        Ok(counter_ref::get(vec![key]).await?.add(1))
                    }
                    pub fn draw(length: u64) -> Vec<u8> { random::get_random_bytes(length) }
                }
            }
        }",
    );
    let text = wit(&module);
    for expected in [
        "  use example:ledger/reports@1.0.0.{report};\n",
        "  import example:ledger/reports@1.0.0;\n",
        "  import wasi:random/random@0.3.0;\n",
        "  import counter-ref;\n",
        "  import example:ledger/guard@1.0.0;\n  export example:ledger/guard@1.0.0;\n",
        "  export example:ledger/book@1.0.0;\n",
    ] {
        assert!(text.contains(expected), "{expected}\n{text}");
    }
    let generated = tokens(&module);
    assert!(!generated.contains(":: serde :: Serialize"), "{generated}");
    assert_eq!(
        (
            super::wit::DIRECTORY_PARSES.get() - directories,
            super::wasi::BUNDLED_PARSES.get() - bundled,
            super::CONTRACT_RESOLUTIONS.get() - resolutions,
        ),
        (1, 1, 1),
        "the consumed directory and the bundled WASI packages are read once each, and the contract resolved once"
    );
}

/// The native side reads what it requires of the providers of the imports, the keyed one too, and
/// of the hook contributed to from the one contract the expansion resolves.
#[test]
fn the_native_providers_read_the_one_contract() {
    let dir = consumed(
        "providers",
        "package example:ledger@1.0.0;

interface guard {
  record admission { value: s32, blocked: bool }
  apply: func(input: admission) -> admission;
}

interface reports {
  latest: async func() -> s64;
}

interface counter {
  add: async func(amount: u32) -> u32;
}
",
    );
    let options = Options {
        imports: vec![literal("example:ledger/reports@1.0.0")],
        keyed: vec![literal("example:ledger/counter@1.0.0")],
        ..options("example:keeper@1.0.0", Some(&dir))
    };
    let resolutions = super::CONTRACT_RESOLUTIONS.get();
    let module = expanded_with(
        options,
        "mod keeper {
            #[hook(\"example:ledger/guard@1.0.0\", priority = 1)]
            pub fn admit(input: guard::Admission) -> guard::Admission { input }
            pub mod report {
                #[service]
                pub struct Report;
                impl Report { pub fn count() -> u32 { 0 } }
            }
        }",
    );
    assert_eq!(
        super::CONTRACT_RESOLUTIONS.get() - resolutions,
        1,
        "the contract is resolved once"
    );
    let native = native(&module, &[]);
    for expected in [
        "__tembra_contribution_admit (orb",
        "\"example:ledger/counter@1.0.0\"",
        "\"example:ledger/reports@1.0.0\"",
    ] {
        assert!(native.contains(expected), "{expected}\n{native}");
    }
}

/// A module whose expansion reads the bundled WASI packages in every place that reads them: a WASI
/// import, which nests the packages it needs in the inline WIT, beside a local WIT state.
/// A test build counts a parse wherever the expansion reads the bundled packages.
#[test]
fn every_reader_of_the_bundled_packages_takes_them_parsed_once() {
    let options = Options {
        imports: vec![literal("wasi:clocks/system-clock@0.3.0")],
        ..options("example:watch@1.0.0", None)
    };
    let bundled = super::wasi::BUNDLED_PARSES.get();
    let module = expanded_with(
        options,
        "mod watch {
            pub mod clock {
                use super::system_clock;
                #[state]
                pub struct Seen { pub last: Option<i64> }
                #[service]
                pub struct Clock;
                impl Clock {
                    pub fn seconds() -> i64 { system_clock::now().seconds }
                }
            }
        }",
    );
    let generated = tokens(&module);
    assert!(!generated.contains(":: serde :: Serialize"), "{generated}");
    assert_eq!(
        super::wasi::BUNDLED_PARSES.get() - bundled,
        1,
        "the bundled WASI packages are parsed once"
    );
}

/// Canonical roots reject a package identity with two different defining owners.
#[test]
fn canonical_package_roots_refuse_duplicate_package_identities() {
    let first = consumed(
        "canonical-first",
        "package example:duplicate@1.0.0; interface types { type name = string; }",
    );
    let second = consumed(
        "canonical-second",
        "package example:duplicate@1.0.0; interface types { type name = u32; }",
    );
    let problem = refused_with(
        Options {
            wit_roots: vec![first.display().to_string(), second.display().to_string()],
            ..options("example:consumer@1.0.0", None)
        },
        "mod consumer { pub mod api { #[service] pub struct Api; impl Api { pub fn count() -> u32 { 1 } } } }",
    );
    assert!(
        problem.contains("WIT package example:duplicate@1.0.0 is defined by both"),
        "{problem}"
    );
}

/// Cycles are resolved by the official WIT dependency resolver, before generating either target.
#[test]
fn canonical_package_roots_refuse_dependency_cycles() {
    let first = consumed(
        "canonical-cycle-first",
        "package example:first@1.0.0; interface types { use example:second/types@1.0.0.{second}; type first = second; }",
    );
    let second = consumed(
        "canonical-cycle-second",
        "package example:second@1.0.0; interface types { use example:first/types@1.0.0.{first}; type second = first; }",
    );
    let problem = refused_with(
        Options {
            wit_roots: vec![first.display().to_string(), second.display().to_string()],
            ..options("example:consumer@1.0.0", None)
        },
        "mod consumer { pub mod api { #[service] pub struct Api; impl Api { pub fn count() -> u32 { 1 } } } }",
    );
    assert!(problem.contains("cycle"), "{problem}");
}

/// A missing package is not acquired or replaced by a local schema copy.
#[test]
fn canonical_package_roots_refuse_missing_dependencies() {
    let first = consumed(
        "canonical-missing",
        "package example:first@1.0.0; interface types { use example:absent/types@1.0.0.{second}; type first = second; }",
    );
    let problem = refused_with(
        Options {
            wit_roots: vec![first.display().to_string()],
            ..options("example:consumer@1.0.0", None)
        },
        "mod consumer { pub mod api { #[service] pub struct Api; impl Api { pub fn count() -> u32 { 1 } } } }",
    );
    assert!(problem.contains("example:absent@1.0.0"), "{problem}");
}

/// Context and transport error authoring on resources retain the service's native-only rule.
#[test]
fn resource_context_and_transport_results_are_explicitly_native_only() {
    let module = expanded(
        PACKAGE,
        "mod book { pub mod sessions {
            #[wit_resource] pub struct Session;
            impl Session {
                pub fn read(&self, context: &tembra::Context) -> String { todo!() }
                pub async fn next(&self) -> tembra::Result<Result<Option<String>, String>> { todo!() }
            }
            #[service] pub struct Sessions;
            impl Sessions { pub fn open() -> Session { Session } }
        } }",
    );
    let contract = wit(&module);
    assert!(contract.contains("read: func() -> string;"), "{contract}");
    assert!(
        contract.contains("next: async func() -> result<option<string>, string>;"),
        "{contract}"
    );
    let generated = tokens(&module);
    for marker in ["&Context", "tembra::Result"] {
        let message = format!(
            "`{marker}` makes this module native only, which a component build refuses: leave it out of a component, or compile the module for native targets only, under `#[cfg(not(target_arch = \"wasm32\"))]`"
        );
        let refused =
            quote::quote!(#[cfg(target_arch = "wasm32")] ::core::compile_error!(#message);)
                .to_string();
        assert!(generated.contains(&refused), "{generated}");
    }
}

/// State-only values derive their field and patch schema without author serialization traits.
#[test]
fn wit_state_has_explicit_optional_and_sparse_list_changes() {
    let module = expanded(
        "example:wit-state@1.0.0",
        "mod wit_state {
            pub mod counter {
                #[state] #[derive(Default)]
                pub struct Count { pub note: Option<u64>, pub entries: Vec<u64> }
                #[service] pub struct Counter;
                impl Counter { pub fn count() -> u32 { Count::read().entries.len() as u32 } }
            }
        }",
    );
    let text = wit(&module);
    for expected in [
        "variant note-change { keep, set(option<u64>) }",
        "record entries-entry { index: u32, value: u64 }",
        "variant entries-change { keep, replace(list<u64>), update(list<entries-entry>) }",
        "record cursor { owner: u64, revision: u64 }",
        "variant commit { stored(cursor), retained(snapshot) }",
        "record failure { code: string, reason: string, message: string }",
        "variant refusal { outside, cancelled, unavailable(failure) }",
        "current: func() -> result<cursor, refusal>;",
        "read: func() -> result<snapshot, refusal>;",
        "apply: func(expected: cursor, change: patch) -> result<commit, refusal>;",
        "variant initial-refusal { value(string), rule(string) }",
        "initial: func() -> result<count, initial-refusal>;",
    ] {
        assert!(text.contains(expected), "{expected}\n{text}");
    }
    let roles: serde_json::Value = serde_json::from_str(&manifest(&module).unwrap()).unwrap();
    let state = &roles["states"]["example:wit-state/counter@1.0.0"];
    assert_eq!(state["binding"], "example:wit-state/state-counter@1.0.0");
    assert_eq!(state["init"], "example:wit-state/state-counter-init@1.0.0");
    assert_eq!(state["version"], 1);
    let generated = tokens(&module);
    for obsolete in ["DeserializeOwned", ":: serde :: Serialize", "storable"] {
        assert!(!generated.contains(obsolete), "{obsolete}\n{generated}");
    }
}

/// Serde field renames and flattening remain author attributes and do not alter WIT state.
#[test]
fn serde_attributes_do_not_define_the_state_schema() {
    let module = expanded(
        "example:wit-state@1.0.0",
        "mod wit_state {
            #[derive(Default)] pub struct Detail { pub serial_number: u64 }
            pub mod counter {
                use super::Detail;
                #[state] #[derive(Default)]
                pub struct Count {
                    #[serde(rename = \"unrelated\")] pub total_amount: u64,
                    #[serde(flatten)] pub detail: Detail,
                }
                #[service] pub struct Counter;
                impl Counter { pub fn count() -> u64 { Count::read().total_amount } }
            }
        }",
    );
    let text = wit(&module);
    assert!(text.contains("total-amount: u64"), "{text}");
    assert!(text.contains("detail: detail"), "{text}");
    assert!(text.contains("serial-number: u64"), "{text}");
    assert!(!text.contains("unrelated"), "{text}");
    let generated = tokens(&module);
    assert!(generated.contains("serde (flatten)"), "{generated}");
    assert!(
        generated.contains("String :: from (\"totalAmount\")"),
        "{generated}"
    );
}

/// Unsupported or recursive state shapes fail while the macro derives their contract.
#[test]
fn wit_state_refuses_unrepresentable_shapes() {
    for (field, message) in [
        ("Vec<Count>", "WIT state cannot contain recursive types"),
        (
            "Option<Option<u64>>",
            "WIT state cannot contain nested options",
        ),
        (
            "std::collections::BTreeMap<String, u64>",
            "a state cannot hold a `BTreeMap`",
        ),
        ("serde_json::Value", "a state cannot hold free JSON"),
        ("u128", "a state cannot hold a `u128`"),
        ("usize", "a state cannot hold a `usize`"),
        ("Box<u64>", "a state cannot hold a `Box`"),
    ] {
        let error = refused(
            "example:wit-state@1.0.0",
            &format!(
                "mod wit_state {{ pub mod counter {{
                #[state] pub struct Count {{ pub value: {field} }}
                #[service] pub struct Counter;
                impl Counter {{ pub fn count() -> u32 {{ 0 }} }}
            }} }}"
            ),
        );
        assert!(error.contains(message), "{field}: {error}");
    }
}

/// WIT result values preserve their tags, optional payloads and empty result sides.
#[test]
fn wit_state_supports_result_payloads_and_unit_sides() {
    for (field, expected) in [
        (
            "Result<Option<u64>, String>",
            "outcome: result<option<u64>, string>",
        ),
        ("Result<(), String>", "outcome: result<_, string>"),
        ("Result<u64, ()>", "outcome: result"),
        ("Result<(), ()>", "outcome: result"),
    ] {
        let module = expanded(
            "example:wit-state@1.0.0",
            &format!(
                "mod wit_state {{
            pub mod counter {{
                #[state] pub struct State {{ pub outcome: {field} }}
                #[service] pub struct Counter;
                impl Counter {{ pub fn count() -> u32 {{ 0 }} }}
            }}
        }}"
            ),
        );
        let text = wit(&module);
        assert!(text.contains(expected), "{field}: {expected}\n{text}");
        let generated = tokens(&module);
        assert!(
            generated.contains("unknown state result case or invalid payload"),
            "{field}\n{generated}"
        );
        assert!(!generated.contains("DeserializeOwned"), "{generated}");
    }
}

/// Author validators see the canonical value once, after structural normalization.
#[test]
fn wit_state_validates_after_structural_encoding() {
    let module = expanded("example:counter@1.0.0", COUNTER);
    let generated = tokens(&module);
    let initial = generated
        .split("fn initial ()")
        .nth(1)
        .expect("typed initializer");
    let encoded = initial
        .find("__tembra_state_to_mirror")
        .expect("encode initial state");
    let canonical = initial
        .find("__tembra_state_from_mirror")
        .expect("decode canonical initial state");
    let validated = initial
        .find("__tembra_state_guest_validate")
        .expect("validate canonical initial state");
    assert!(encoded < canonical && canonical < validated, "{initial}");

    let guest = generated
        .split("pub (crate) fn __tembra_state_guest_update")
        .nth(1)
        .expect("typed guest update");
    let encoded = guest
        .find(
            "value . __tembra_state_to_mirror () . map_err (| message | :: tembra :: StateError :: Refused {",
        )
        .expect("encode candidate");
    let validated = guest.find("Self :: __tembra_state_from_mirror (proposed . clone ()) . __tembra_state_guest_validate () . map_err (| message | :: tembra :: StateError :: Refused {").expect("validate canonical candidate");
    let applied = guest.find("bindings :: apply").expect("apply typed patch");
    assert!(encoded < validated && validated < applied, "{guest}");
    assert_eq!(
        guest[..applied]
            .matches("__tembra_state_guest_validate")
            .count(),
        1,
        "{guest}"
    );
    assert!(
        !guest[..applied].contains("value . __tembra_state_guest_validate"),
        "{guest}"
    );

    let native = native(&module, &["__tembra_state"]);
    let update = native.split("pub fn update").nth(1).expect("native update");
    assert!(
        update.contains("state . update (& context , change) . map (| _ | ()) . map_err (refused)")
    );
    assert!(!update.contains("encode"), "{update}");
    assert!(native.contains(":: tembra :: StateError :: from_parts"));
    assert!(guest.contains("reason : \"state\" . into ()"));
    assert!(guest.contains("reason : \"state_validation\" . into ()"));
}

/// A schema-only state does not copy a full candidate to run an absent business rule.
#[test]
fn wit_state_without_a_rule_omits_validation_copies() {
    let module = expanded(
        "example:counter@1.0.0",
        "mod notebook {pub mod counter {#[state] pub struct Kept {pub rows: Vec<u64>} #[service] pub struct Counter; impl Counter {pub fn count()->u32 {0}}}}",
    );
    let generated = tokens(&module);
    assert!(generated.contains("fn validate (& self , _ : & :: tembra :: StateContract) -> :: tembra :: Result < () > { :: core :: result :: Result :: Ok (()) }"),"{generated}");
    let initial = generated
        .split("fn initial ()")
        .nth(1)
        .expect("initializer")
        .split("fn validate")
        .next()
        .unwrap();
    assert!(!initial.contains("__tembra_state_from_mirror"), "{initial}");
    let guest = generated
        .split("pub (crate) fn __tembra_state_guest_update")
        .nth(1)
        .expect("guest update");
    let before_apply = guest.split("bindings :: apply").next().unwrap();
    assert!(
        !before_apply.contains("Self :: __tembra_state_from_mirror (proposed . clone ())"),
        "{before_apply}"
    );
    assert!(
        !before_apply.contains("__tembra_state_guest_validate"),
        "{before_apply}"
    );
}

/// A root record returned by its service has one WIT definition and one TypeScript declaration.
#[test]
fn the_client_uses_the_service_type_for_its_root_state() {
    let source = resolved(&expanded(
        "example:git@1.0.0",
        "mod git {
            pub mod checkout {
                pub enum WatchStatus { Starting, Watching, Unavailable }
                #[state]
                pub struct Notice { pub revision: u64, pub status: WatchStatus }
                #[service] pub struct Checkout;
                impl Checkout { pub fn last_notice() -> Notice { todo!() } }
            }
        }",
    ));
    for expected in [
        "interface state-checkout {\n  use checkout-types.{notice, watch-status};",
        "record snapshot { cursor: cursor, value: notice }",
        "variant status-change { keep, set(watch-status) }",
        "initial: func() -> result<notice, initial-refusal>;",
    ] {
        assert!(source.contains(expected), "{expected}\n{source}");
    }
    assert_eq!(source.matches("record notice {").count(), 1);
    assert_eq!(source.matches("enum watch-status {").count(), 1);
    let out = std::env::temp_dir().join(format!("tembra-root-state-client-{}", std::process::id()));
    let contract = tembra_contracts::Contract::from_source("git.wit", &source, None).unwrap();
    let files = contract.write_typescript_clients(&out, "git.wit").unwrap();
    let [client] = files.as_slice() else {
        panic!("{files:?}")
    };
    let client = std::fs::read_to_string(client).unwrap();
    let declarations: Vec<_> = client
        .lines()
        .filter(|line| line.starts_with("export type "))
        .collect();
    assert_eq!(
        declarations,
        [
            "export type Notice = { revision: bigint; status: WatchStatus };",
            r#"export type WatchStatus = "starting" | "watching" | "unavailable";"#,
        ]
    );
    assert!(client.contains("readonly reference: StatefulReference<Notice>;"));
    assert!(client.contains("lastNotice(context?: Context): Promise<Notice>;"));
    std::fs::remove_dir_all(out).unwrap();
}
