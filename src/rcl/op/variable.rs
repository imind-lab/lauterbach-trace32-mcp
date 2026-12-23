// SPDX-License-Identifier: Apache-2.0

use serde_json::Value;

use crate::error::{ApiFamily, Result};

use super::practice::{decode_function_result, practice_success, text_request};
use super::{
    COMMAND_EXECUTE_PRACTICE, PRACTICE_EXECUTE_COMMAND, PRACTICE_EXECUTE_FUNCTION, RclClient,
};

impl RclClient {
    /// Reads a variable through `Var.VALUE(<name>)` (`0x72/0x05`).
    ///
    /// Status errors use the `Variable` family rather than `Function`.
    pub async fn read_variable(&mut self, name: &str) -> Result<Value> {
        let expression = format!("Var.VALUE({name})");
        let (payload, format) = text_request(&expression);
        let response = self
            .transact(
                COMMAND_EXECUTE_PRACTICE,
                PRACTICE_EXECUTE_FUNCTION,
                payload,
                format,
            )
            .await?;
        let response = practice_success(ApiFamily::Variable, response)?;
        decode_function_result(ApiFamily::Variable, &response.payload)
    }

    /// Writes a variable through `Var.Assign <name>=<value>` (`0x72/0x04`).
    ///
    /// Status errors use the `Variable` family rather than `Command`.
    pub async fn write_variable(&mut self, name: &str, value: &str) -> Result<()> {
        let command = format!("Var.Assign {name}={value}");
        let (payload, format) = text_request(&command);
        let response = self
            .transact(
                COMMAND_EXECUTE_PRACTICE,
                PRACTICE_EXECUTE_COMMAND,
                payload,
                format,
            )
            .await?;
        practice_success(ApiFamily::Variable, response)?;
        Ok(())
    }
}
