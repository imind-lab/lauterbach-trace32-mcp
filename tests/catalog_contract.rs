// SPDX-License-Identifier: Apache-2.0

//! Contract tests for the single ordered tool catalog.

use std::collections::BTreeSet;

use lauterbach_trace32_mcp::tools::policy::{PolicyClass, STRICT_WHITELIST, class_of};
use lauterbach_trace32_mcp::{catalog, schema, tools};

#[test]
fn catalog_is_the_single_ordered_source_for_schema_registry_and_policy() {
    let specs = catalog::all();
    assert_eq!(specs.len(), 62, "catalog must describe exactly 62 tools");

    let mut seen = BTreeSet::new();
    for spec in specs {
        assert!(seen.insert(spec.name), "duplicate tool {}", spec.name);
        assert_eq!(
            spec.policy,
            class_of(spec.name),
            "policy class mismatch for {}",
            spec.name
        );
        assert_eq!(
            catalog::class_of(spec.name),
            spec.policy,
            "catalog::class_of mismatch for {}",
            spec.name
        );
    }

    let catalog_names: Vec<String> = specs.iter().map(|spec| spec.name.to_owned()).collect();
    let schema_names: Vec<String> = schema::all()
        .iter()
        .map(|tool| tool.name.to_string())
        .collect();
    assert_eq!(
        catalog_names, schema_names,
        "catalog order must match schema::all order"
    );

    let registry_names: Vec<String> = tools::registry()
        .iter()
        .map(|definition| definition.name.to_owned())
        .collect();
    assert_eq!(
        catalog_names, registry_names,
        "registry must derive from catalog in order"
    );

    for (spec, definition) in specs.iter().zip(tools::registry()) {
        assert!(
            std::ptr::fn_addr_eq(spec.handler, definition.handler),
            "registry handler mismatch for {}",
            spec.name
        );
    }

    for name in STRICT_WHITELIST {
        assert!(
            catalog::all().iter().any(|spec| spec.name == *name),
            "strict whitelist tool {name} must exist in catalog"
        );
    }

    assert_eq!(catalog::class_of("__unknown_tool__"), PolicyClass::Read);
}
