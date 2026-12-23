// SPDX-License-Identifier: Apache-2.0

//! Contract tests for the execution policy classification and gating.
//!
//! The policy/class tables and the frozen `strict` whitelist are defined in
//! `docs/tool-spec.md` §执行策略; the behavior basis is the official t32mcp
//! execution policy (see `docs/official-t32mcp-review.md` P0-1).

use std::collections::BTreeSet;

use lauterbach_trace32_mcp::tools;
use lauterbach_trace32_mcp::tools::policy::{
    ExecutionPolicy, PolicyClass, STRICT_WHITELIST, class_of, tool_allowed,
};

const CONTROL_TOOLS: &[&str] = &[
    "go",
    "break_",
    "step",
    "step_asm",
    "step_hll",
    "step_over",
    "go_up",
    "go_return",
    "reset_cpu",
    "run_until",
    "manage_instances",
];

const WRITE_TOOLS: &[&str] = &[
    "write_memory",
    "write_memory_typed",
    "write_register",
    "write_variable",
    "set_breakpoint",
    "delete_breakpoint",
    "set_breakpoint_at_symbol",
    "set_practice_macro",
    "load_per_file",
];

const PRACTICE_TOOLS: &[&str] = &[
    "run_command",
    "run_practice_script",
    "stop_practice_script",
    "evaluate_function",
    "evaluate_expression",
    "run_lua_script",
    "run_skill_script",
    // Its `command` argument is an arbitrary PRACTICE command, so a policy
    // promising no PRACTICE execution must deny the tool.
    "get_window_content",
    // Same reason: the snoop workflow drives SNOOPer PRACTICE commands and
    // opens the list window through the same channel.
    "snoop_pc",
];

fn all_registry_names() -> Vec<String> {
    tools::registry()
        .iter()
        .map(|definition| definition.name.to_owned())
        .collect()
}

#[test]
fn policy_names_and_parsing() {
    assert_eq!(ExecutionPolicy::Unrestricted.name(), "unrestricted");
    assert_eq!(ExecutionPolicy::Readonly.name(), "readonly");
    assert_eq!(ExecutionPolicy::Strict.name(), "strict");

    assert_eq!(
        ExecutionPolicy::parse("unrestricted").expect("parse"),
        ExecutionPolicy::Unrestricted
    );
    assert_eq!(
        ExecutionPolicy::parse("readonly").expect("parse"),
        ExecutionPolicy::Readonly
    );
    assert_eq!(
        ExecutionPolicy::parse("strict").expect("parse"),
        ExecutionPolicy::Strict
    );
    // Case-insensitive like the protocol value.
    assert_eq!(
        ExecutionPolicy::parse("STRICT").expect("parse"),
        ExecutionPolicy::Strict
    );
    for bad in ["bogus", "", "UNLIMITED", "read-only"] {
        assert!(
            ExecutionPolicy::parse(bad).is_err(),
            "{bad} must be rejected"
        );
    }
}

#[test]
fn every_registry_tool_is_classified_and_unrestricted_allows_all() {
    let names = all_registry_names();
    assert_eq!(names.len(), 62);

    for name in &names {
        let class = class_of(name);
        assert!(
            matches!(
                class,
                PolicyClass::Control
                    | PolicyClass::Write
                    | PolicyClass::Practice
                    | PolicyClass::Read
            ),
            "{name} must be classified"
        );
        assert!(
            tool_allowed(ExecutionPolicy::Unrestricted, name),
            "{name} must be allowed under unrestricted"
        );
    }

    // The three non-Read tables cover exactly 29 tools, all distinct.
    let mut union: BTreeSet<&str> = BTreeSet::new();
    for name in CONTROL_TOOLS
        .iter()
        .chain(WRITE_TOOLS)
        .chain(PRACTICE_TOOLS)
    {
        assert!(union.insert(name), "duplicate classification entry {name}");
    }
    assert_eq!(union.len(), 29);
}

#[test]
fn classification_tables_match_the_spec() {
    for name in CONTROL_TOOLS {
        assert_eq!(class_of(name), PolicyClass::Control, "{name}");
        assert_eq!(PolicyClass::Control.name(), "Control");
    }
    for name in WRITE_TOOLS {
        assert_eq!(class_of(name), PolicyClass::Write, "{name}");
    }
    for name in PRACTICE_TOOLS {
        assert_eq!(class_of(name), PolicyClass::Practice, "{name}");
    }
    // Everything not in the three tables is a Read-class tool.
    let union: BTreeSet<&str> = CONTROL_TOOLS
        .iter()
        .chain(WRITE_TOOLS)
        .chain(PRACTICE_TOOLS)
        .copied()
        .collect();
    for name in all_registry_names() {
        if !union.contains(name.as_str()) {
            assert_eq!(class_of(&name), PolicyClass::Read, "{name}");
        }
    }
    // An unknown name defaults to Read (defensive; dispatch never sees one).
    assert_eq!(class_of("no_such_tool"), PolicyClass::Read);

    // `manage_instances` manages connections and is Control-class, but it is
    // deliberately excluded from the strict whitelist.
    assert_eq!(class_of("manage_instances"), PolicyClass::Control);
    assert!(!STRICT_WHITELIST.contains(&"manage_instances"));
    assert!(!tool_allowed(ExecutionPolicy::Readonly, "manage_instances"));
    assert!(!tool_allowed(ExecutionPolicy::Strict, "manage_instances"));
    assert!(tool_allowed(
        ExecutionPolicy::Unrestricted,
        "manage_instances"
    ));
}

#[test]
fn readonly_allows_exactly_the_read_class() {
    let union: BTreeSet<&str> = CONTROL_TOOLS
        .iter()
        .chain(WRITE_TOOLS)
        .chain(PRACTICE_TOOLS)
        .copied()
        .collect();

    for name in all_registry_names() {
        let expected = !union.contains(name.as_str());
        assert_eq!(
            tool_allowed(ExecutionPolicy::Readonly, &name),
            expected,
            "{name} under readonly"
        );
    }
    // Spot-check the frozen boundary.
    assert!(tool_allowed(ExecutionPolicy::Readonly, "read_memory"));
    assert!(tool_allowed(ExecutionPolicy::Readonly, "get_state"));
    assert!(!tool_allowed(ExecutionPolicy::Readonly, "write_memory"));
    assert!(!tool_allowed(ExecutionPolicy::Readonly, "go"));
    assert!(!tool_allowed(
        ExecutionPolicy::Readonly,
        "run_practice_script"
    ));
    // The skill runner is Practice-class, so readonly denies it exactly like
    // the other PRACTICE tools.
    assert!(!tool_allowed(ExecutionPolicy::Readonly, "run_skill_script"));
}

#[test]
fn strict_whitelist_is_frozen_and_only_the_skill_runner_is_not_read() {
    // The whitelist order is frozen by docs/tool-spec.md.
    assert_eq!(
        STRICT_WHITELIST,
        &[
            "connect",
            "disconnect",
            "ping",
            "get_state",
            "get_message",
            "get_system_info",
            "get_trace_state",
            "read_trace",
            "get_practice_state",
            "list_trace32_docs",
            "search_trace32_docs",
            "address_translate",
            "list_per_files",
            "per_read_register",
            "run_skill_script",
        ]
    );

    for name in STRICT_WHITELIST {
        if *name == "run_skill_script" {
            // The single Practice-class entry: its handler owns the strict
            // header gate (the policy itself cannot inspect script files).
            assert_eq!(class_of(name), PolicyClass::Practice, "{name}");
        } else {
            assert_eq!(class_of(name), PolicyClass::Read, "{name} must be Read");
        }
        assert!(
            tool_allowed(ExecutionPolicy::Strict, name),
            "{name} must be allowed under strict"
        );
    }

    // Strict allows exactly the whitelist: a Read tool outside the list is
    // still denied.
    for name in all_registry_names() {
        let expected = STRICT_WHITELIST.contains(&name.as_str());
        assert_eq!(
            tool_allowed(ExecutionPolicy::Strict, &name),
            expected,
            "{name} under strict"
        );
    }
    assert!(!tool_allowed(ExecutionPolicy::Strict, "read_memory"));
    assert!(!tool_allowed(ExecutionPolicy::Strict, "get_context"));
}

#[test]
fn policy_parse_error_message_names_the_choices() {
    let error = ExecutionPolicy::parse("bogus").expect_err("bogus");
    assert!(error.contains("bogus"), "{error}");
    assert!(error.contains("unrestricted"), "{error}");
    assert!(error.contains("readonly"), "{error}");
    assert!(error.contains("strict"), "{error}");
    // The message quotes the value as the operator wrote it, not lowercased.
    let error = ExecutionPolicy::parse("Bogus").expect_err("Bogus");
    assert!(error.contains("'Bogus'"), "{error}");
}
