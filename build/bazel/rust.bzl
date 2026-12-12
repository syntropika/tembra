"""Declare native Rust targets from Cargo workspace metadata."""

load("@rules_rs//rs:cargo_build_script.bzl", "cargo_build_script")
load("@rules_rust//rust:defs.bzl", "rust_library", "rust_proc_macro", "rust_shared_library", "rust_test")
load("@rules_rust//rust:rust_doc_test.bzl", "rust_doc_test")

def _deps(cargo, kind):
    return cargo[kind] + select(cargo[kind + "_by_platform"] | {"//conditions:default": []})

def _aliases(cargo, *kinds):
    deps = {}
    for kind in kinds:
        for dep in cargo[kind]:
            deps[dep] = True
        for platform_deps in cargo[kind + "_by_platform"].values():
            for dep in platform_deps:
                deps[dep] = True
    return {dep: alias for dep, alias in cargo["aliases"].items() if dep in deps}

def _node_dep(dep):
    return dep + ":node" if dep.startswith("//crates/") else dep

def _node_deps(cargo, kind):
    return [_node_dep(dep) for dep in cargo[kind]] + select({
        platform: [_node_dep(dep) for dep in deps]
        for platform, deps in (cargo[kind + "_by_platform"] | {"//conditions:default": []}).items()
    })

def tembra_node_library(cargo, build_script_srcs = [], addon = False):
    """Compile the addon graph using its Cargo production features.

    Args:
        cargo: Workspace package metadata from the addon graph.
        build_script_srcs: Rust modules included by build.rs.
        addon: Whether to link the Node shared library.
    """
    common = {
        "crate_features": _deps(cargo, "crate_features"),
        "edition": cargo["edition"],
        "tags": ["manual"],
    }
    library_options = {}
    if addon:
        # Node loads the copied Linux addon outside the Bazel runfiles tree.
        library_options["cc_runtime_linkage"] = select({
            "@platforms//os:linux": "static",
            "//conditions:default": "dynamic",
        })
    build_deps = []
    if build_script_srcs or addon:
        cargo_build_script(
            name = "node_build_script",
            pkg_name = cargo["package_name"],
            srcs = ["build.rs"] + build_script_srcs,
            crate_root = "build.rs",
            deps = _node_deps(cargo, "build_deps"),
            aliases = {_node_dep(dep): name for dep, name in _aliases(cargo, "build_deps").items()},
            use_default_shell_env = False,
            **common
        )
        build_deps = [":node_build_script"]

    library = rust_shared_library if addon else rust_library
    library(
        name = "node",
        crate_name = cargo["crate_name"],
        crate_root = "src/lib.rs",
        srcs = native.glob(["src/**/*.rs"]),
        deps = _node_deps(cargo, "deps") + build_deps,
        aliases = {_node_dep(dep): name for dep, name in _aliases(cargo, "deps").items()},
        compile_data = [] if addon else [":package_files"],
        lint_config = cargo.get("lint_config"),
        rustc_env = {"CARGO_PKG_NAME": cargo["package_name"]},
        visibility = ["//crates:__subpackages__"],
        **(common | library_options)
    )

def tembra_rust_library(
        cargo,
        all_crate_deps,
        proc_macro = False,
        doctests = False,
        cargo_tests = [],
        build_script_srcs = [],
        extra_compile_data = [],
        extra_test_data = [],
        unit_test_data = [],
        test_compile_data = {},
        test_feature_variants = {}):
    """Build a package and run the tests that can use declared inputs."""
    name = native.package_name().split("/")[-1]
    srcs = native.glob(["src/**/*.rs"])
    package_files = native.glob([
        "Cargo.toml",
        "*.wasm",
        "consumed/**/*.wit",
        "src/**/*.crt",
        "src/**/*.key",
        "src/**/*.wasm",
        "wit/**/*.wit",
    ], allow_empty = True) + extra_compile_data
    native.filegroup(name = "package_files", srcs = package_files, visibility = ["//visibility:public"])
    common = {
        "crate_features": _deps(cargo, "crate_features"),
        "edition": cargo["edition"],
    }
    rustc_env = {"CARGO_PKG_NAME": cargo["package_name"]}

    # This path works in both the compile sandbox and the test's runfiles tree.
    test_rustc_env = rustc_env | {"CARGO_MANIFEST_DIR": native.package_name()}
    build_deps = []
    if build_script_srcs:
        cargo_build_script(
            name = "build_script",
            pkg_name = cargo["package_name"],
            srcs = ["build.rs"] + build_script_srcs,
            crate_root = "build.rs",
            deps = _deps(cargo, "build_deps"),
            aliases = _aliases(cargo, "build_deps"),
            use_default_shell_env = False,
            **common
        )
        build_deps = [":build_script"]

    library = rust_proc_macro if proc_macro else rust_library
    library_attrs = common | {
        "crate_name": cargo["crate_name"],
        "crate_root": "src/lib.rs",
        "srcs": srcs,
        "deps": _deps(cargo, "deps") + build_deps,
        "aliases": _aliases(cargo, "deps"),
        "compile_data": package_files,
        "lint_config": cargo.get("lint_config"),
        "rustc_env": rustc_env,
    }
    library(name = name, visibility = ["//visibility:public"], **library_attrs)

    test_data = package_files + native.glob([
        "test-wit/**/*.wit",
        "tests/**/*.json",
        "tests/**/*.orb",
        "tests/**/*.wat",
        "tests/**/*.wasm",
        "tests/**/*.wit",
    ], allow_empty = True) + extra_test_data
    unit_attrs = {
        "deps": all_crate_deps(normal_dev = True),
        "aliases": _aliases(cargo, "deps", "dev_deps"),
        "compile_data": test_data + unit_test_data + test_compile_data.get("unit_test", []),
        "data": test_data + unit_test_data,
        "rustc_env": test_rustc_env,
        "timeout": "long",
    }
    rust_test(name = "unit_test", crate = ":" + name, **unit_attrs)
    if doctests:
        rust_doc_test(
            name = "doc_test",
            crate = ":" + name,
            deps = all_crate_deps(normal_dev = True),
            proc_macro_deps = all_crate_deps(normal_dev = True),
        )
    integration_root = "tests/bazel/integration.rs"
    grouped = bool(native.glob([integration_root], allow_empty = True))
    support = native.glob(
        ["tests/**/*.rs"],
        exclude = ["tests/*.rs", integration_root],
        allow_empty = True,
    )
    integration_sources = native.glob(
        ["tests/*.rs"],
        exclude = ["tests/" + test + ".rs" for test in cargo_tests],
        allow_empty = True,
    )
    integration_attrs = common | {
        "deps": [":" + name] + all_crate_deps(normal = True, normal_dev = True) + build_deps,
        "aliases": _aliases(cargo, "deps", "dev_deps"),
        "data": test_data,
        "rustc_env": test_rustc_env,
        "timeout": "long",
    }
    if grouped:
        grouped_attrs = integration_attrs | {
            "crate_root": integration_root,
            "srcs": [integration_root] + integration_sources + support,
            "compile_data": test_data + [
                item
                for source in integration_sources
                for item in test_compile_data.get(source.removeprefix("tests/").removesuffix(".rs"), [])
            ],
        }
        rust_test(name = "integration_test", **grouped_attrs)
        for variant, features in test_feature_variants.items():
            variant_library = name + "_" + variant
            library(name = variant_library, **(library_attrs | {"crate_features": features}))
            rust_test(name = "unit_" + variant + "_test", crate = ":" + variant_library, **unit_attrs)
            rust_test(
                name = "integration_" + variant + "_test",
                **(grouped_attrs | {
                    "crate_features": features,
                    "deps": [":" + variant_library] + all_crate_deps(normal = True, normal_dev = True) + build_deps,
                })
            )
    for source in integration_sources:
        test = source.removeprefix("tests/").removesuffix(".rs")
        rust_test(
            name = "test_" + test,
            crate_root = source,
            srcs = [source] + support,
            compile_data = test_data + test_compile_data.get(test, []),
            tags = ["manual"] if grouped else [],
            **integration_attrs
        )
