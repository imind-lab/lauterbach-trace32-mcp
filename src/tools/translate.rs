// SPDX-License-Identifier: Apache-2.0

//! Address translation tools: `address_translate`.
//!
//! The tool asks TRACE32 to translate an address between the physical,
//! logical and linear address spaces (`0x74/0x37`, id `0` = MMU
//! translation). The request reuses the [`Address`] model for both the input
//! address and the translated result, so the result carries the access class
//! TRACE32 reports for the destination space.

use serde_json::{Value, json};

use crate::error::Error;
use crate::model::Address;
use crate::tools::args::Args;
use crate::tools::{ToolContext, ToolDef, ToolFuture, ToolOutput};

/// Map a `translation` name to its official numeric value.
///
/// Code: `physical` 0x1, `logical` 0x2, `linear` 0x3 (t32.h
/// `T32_AddrTranslatePhysical` style constants).
pub fn translation_code(name: &str) -> Option<u16> {
    match name {
        "physical" => Some(0x1),
        "logical" => Some(0x2),
        "linear" => Some(0x3),
        _ => None,
    }
}

/// Translate an address between physical, logical and linear space.
pub fn address_translate(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let mut slot = context.client.lock().await;
        let client = slot.as_mut().ok_or(Error::NotConnected)?;

        let args = Args::new(arguments);
        let address_text = args.required_s("address_translate", "address")?;
        let input = Address::parse(&address_text)?;

        let translation = args.required_s("address_translate", "translation")?;
        let Some(code) = translation_code(&translation) else {
            return Err(Error::InvalidArgument(
                "address_translate 'translation' must be one of physical, logical, linear"
                    .to_owned(),
            ));
        };

        let output = client.address_translate(&input, code).await?;
        let mut output_object = serde_json::Map::new();
        output_object.insert("address".to_owned(), Value::from(output.display()));
        if let Some(access) = &output.access
            && !access.is_empty()
        {
            output_object.insert("access_class".to_owned(), Value::from(access.clone()));
        }
        Ok(ToolOutput::Json(json!({
            "input": input.display(),
            "translation": translation,
            "output": Value::Object(output_object),
        })))
    })
}

/// The address translation tools.
pub fn tools() -> Vec<ToolDef> {
    vec![ToolDef {
        name: "address_translate",
        handler: address_translate,
    }]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translation_codes_follow_the_official_table() {
        assert_eq!(translation_code("physical"), Some(0x1));
        assert_eq!(translation_code("logical"), Some(0x2));
        assert_eq!(translation_code("linear"), Some(0x3));
        assert_eq!(translation_code("virtual"), None);
        assert_eq!(translation_code(""), None);
    }
}
