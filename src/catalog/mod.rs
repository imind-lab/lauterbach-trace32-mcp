// SPDX-License-Identifier: Apache-2.0

//! Single ordered source of tool metadata.
//!
//! Each category module declares its tools as [`ToolSpec`] values: the frozen
//! public declaration (name, description, argument properties and required
//! list) plus the execution-policy class and handler. [`all`] concatenates the
//! categories in dispatch order; the schema projection, the handler registry
//! and the policy classification all derive from this catalog so the 62-tool
//! surface cannot drift between them.

pub mod breakpoint;
pub mod composite;
pub mod connection;
pub mod control;
pub mod execution;
pub mod lua;
pub mod manage;
pub mod memory;
pub mod practice;
pub mod register;
pub mod skills;
pub mod snoop;
pub mod symbol;
pub mod trace;
pub mod translate;
pub mod variable;
pub mod window;

use std::sync::OnceLock;

use serde_json::Value;

pub use crate::tools::ToolHandler;
use crate::tools::policy::PolicyClass;

/// One tool's complete metadata: its public declaration and its runtime
/// classification and handler.
pub struct ToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub properties: Value,
    pub required: &'static [&'static str],
    pub policy: PolicyClass,
    pub handler: ToolHandler,
}

impl ToolSpec {
    pub fn new(
        name: &'static str,
        description: &'static str,
        properties: Value,
        required: &'static [&'static str],
        policy: PolicyClass,
        handler: ToolHandler,
    ) -> Self {
        Self {
            name,
            description,
            properties,
            required,
            policy,
            handler,
        }
    }
}

static CATALOG: OnceLock<Vec<ToolSpec>> = OnceLock::new();

/// Every tool exposed by the server, in dispatch order.
///
/// Categories appear in the order frozen by `docs/baseline/contract.json` and
/// `tools/list`: connection, execution, memory, register, breakpoint,
/// variable, symbol, practice, skills, control, manage, composite, trace,
/// window, snoop, lua, translate. Each category preserves its declaration
/// order.
pub fn all() -> &'static [ToolSpec] {
    CATALOG
        .get_or_init(|| {
            let mut specs = Vec::with_capacity(62);
            specs.extend(connection::specs());
            specs.extend(execution::specs());
            specs.extend(memory::specs());
            specs.extend(register::specs());
            specs.extend(breakpoint::specs());
            specs.extend(variable::specs());
            specs.extend(symbol::specs());
            specs.extend(practice::specs());
            specs.extend(skills::specs());
            specs.extend(control::specs());
            specs.extend(manage::specs());
            specs.extend(composite::specs());
            specs.extend(trace::specs());
            specs.extend(window::specs());
            specs.extend(snoop::specs());
            specs.extend(lua::specs());
            specs.extend(translate::specs());
            specs
        })
        .as_slice()
}

/// The policy class of a tool. Unknown names default to [`PolicyClass::Read`]
/// (defensive; dispatch never sees one, since the catalog is closed).
pub fn class_of(name: &str) -> PolicyClass {
    all()
        .iter()
        .find(|spec| spec.name == name)
        .map(|spec| spec.policy)
        .unwrap_or(PolicyClass::Read)
}
