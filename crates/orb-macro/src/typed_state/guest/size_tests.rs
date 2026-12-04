//! Check allocation traversal from the same structural state graphs used by the emitter.
use super::code;
use quote::quote;

/// Resolve a state-only fixture and parse its generated size helpers as ordinary Rust items.
fn generated(fields: &str, definitions: &str) -> String {
    let source = format!(
        "mod size_fixture {{
            pub mod api {{
                {definitions}
                #[state] pub struct State {{ {fields} }}
                #[service] pub struct Api;
                impl Api {{ pub fn count() -> u32 {{ 0 }} }}
            }}
        }}"
    );
    let options = crate::options(quote! { package = "example:size@1.0.0" }).unwrap();
    let analysis = crate::analyze(options, syn::parse_str(&source).unwrap()).unwrap();
    let tokens = code(&analysis.state_schemas[0]);
    syn::parse2::<syn::File>(tokens.clone()).expect("generated size helpers are Rust items");
    tokens.to_string()
}

#[test]
fn a_static_snapshot_counts_its_inline_storage_without_a_traversal() {
    let emitted = generated("pub count: u64, pub position: (u32, bool)", "");
    assert!(emitted.contains("size_of :: < bindings :: Snapshot >"));
    assert!(!emitted.contains("fn __tembra_state_heap_"), "{emitted}");
    assert!(!emitted.contains("capacity"), "{emitted}");
    assert!(!emitted.contains("for item in"), "{emitted}");
}

#[test]
fn lists_of_static_values_count_capacity_in_constant_time() {
    let emitted = generated(
        "pub numbers: Vec<u64>,
         pub records: Vec<Record>,
         pub cases: Vec<Choice>,
         pub tuples: Vec<(u64, bool)>,
         pub optional: Vec<Option<u64>>,
         pub results: Vec<Result<u64, bool>>",
        "pub struct Record { pub point: Point, pub ready: bool }
         pub struct Point { pub x: u64, pub y: u64 }
         pub enum Choice { Empty, Value(u64), Named { pub_id: u64, ready: bool } }",
    );
    assert_eq!(emitted.matches(". capacity ()").count(), 6, "{emitted}");
    assert_eq!(emitted.matches("saturating_mul").count(), 6, "{emitted}");
    assert!(!emitted.contains("for item in"), "{emitted}");
    assert!(!emitted.contains(". iter ()"), "{emitted}");
    assert!(
        emitted.contains("size_of :: < bindings :: StateType1 >"),
        "{emitted}"
    );
    assert!(
        emitted.contains(":: core :: option :: Option < :: core :: primitive :: u64 >"),
        "{emitted}"
    );
}

#[test]
fn dynamic_list_elements_add_only_their_initialized_child_allocations() {
    let emitted = generated("pub labels: Vec<String>, pub rows: Vec<Vec<u64>>", "");
    assert_eq!(emitted.matches("for item in").count(), 2, "{emitted}");
    assert!(
        emitted.contains("size_of :: < alloc :: string :: String >"),
        "{emitted}"
    );
    assert!(
        emitted.contains("size_of :: < alloc :: vec :: Vec < :: core :: primitive :: u64 > >"),
        "{emitted}"
    );
    assert!(
        emitted.contains("bytes = bytes . saturating_add"),
        "{emitted}"
    );
    assert!(!emitted.contains(". len ()"), "{emitted}");
}

#[test]
fn variants_options_results_and_named_payloads_follow_their_active_heap() {
    let emitted = generated(
        "pub phase: Phase, pub extra: Option<(String, Result<Vec<Entry>, ()>)>",
        "pub struct Entry { pub snake_case: String, pub r#type: Option<String> }
         pub enum Phase {
             Empty,
             Text(String),
             Named { detail: Entry, rows: Vec<Vec<u64>> },
             Static { code: u64 },
         }",
    );
    for expected in [
        "bindings :: StateType1 :: Empty => 0usize",
        "bindings :: StateType1 :: Text (item)",
        "bindings :: StateType1 :: Named (item)",
        "bindings :: StateType1 :: Static (_) => 0usize",
        "__tembra_state_heap_2",
        "snake_case",
        "type_",
        ":: core :: option :: Option :: Some (item)",
        ":: core :: result :: Result :: Ok (item)",
        ":: core :: result :: Result :: Err (_) => 0usize",
    ] {
        assert!(emitted.contains(expected), "{expected}\n{emitted}");
    }
    for forbidden in [
        "Clone",
        "Serialize",
        "std ::",
        "bindings :: current",
        "bindings :: read",
    ] {
        assert!(!emitted.contains(forbidden), "{forbidden}\n{emitted}");
    }
}

#[test]
fn empty_result_sides_and_static_named_payloads_need_no_heap_walk() {
    let emitted = generated(
        "pub result: Result<(), ()>, pub cases: Vec<Choice>",
        "pub enum Choice { Empty, Unit(Result<(), ()>), Point { x: u64, y: u64 } }",
    );
    assert!(!emitted.contains("for item in"), "{emitted}");
    assert!(!emitted.contains("match value"), "{emitted}");
    assert_eq!(
        emitted.matches("fn __tembra_state_heap_").count(),
        1,
        "{emitted}"
    );
    assert!(emitted.contains("saturating_mul"), "{emitted}");
}
