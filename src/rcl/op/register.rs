// SPDX-License-Identifier: Apache-2.0

use crate::error::{ApiFamily, Error, Result};
use crate::model::{Register, RegisterWidth};
use crate::rcl::status::status_error;
use crate::wire::{Reader, RequestFormat, Writer};

use super::{
    COMMAND_DEVICE, OPTION_REGISTER_READ, OPTION_REGISTER_WRITE, RclClient, ensure_success,
    object_length,
};

impl RclClient {
    /// Reads a register object by name.
    ///
    /// This is [`Self::read_register_on`] without a core selector; the
    /// default core (PowerView's focus) is used.
    pub async fn read_register(&mut self, name: &str) -> Result<Register> {
        self.read_register_on(name, None).await
    }

    /// Reads a register object by name on an optional target core.
    ///
    /// There is no official width lookup, so widths are tried in the order
    /// R64, R32, R128, R256, R512 and the first decodable success wins. If all
    /// five attempts fail, the first error is returned. An optional `core`
    /// is written as the `CO` tag of every request.
    pub async fn read_register_on(&mut self, name: &str, core: Option<u16>) -> Result<Register> {
        checked_register_name(name)?;
        let widths = [
            RegisterWidth::R64,
            RegisterWidth::R32,
            RegisterWidth::R128,
            RegisterWidth::R256,
            RegisterWidth::R512,
        ];
        let mut first_error = None;

        for width in widths {
            let mut writer = Writer::new();
            Register::encode_read(name, width, core, &mut writer)?;
            let payload = writer.into_inner();
            let length = object_length(&payload)?;

            let response = self
                .transact(
                    COMMAND_DEVICE,
                    OPTION_REGISTER_READ,
                    payload,
                    RequestFormat::CompactLen(length),
                )
                .await?;
            if response.status != 0 {
                if first_error.is_none() {
                    first_error = Some(status_error(ApiFamily::Register, &response));
                }
                continue;
            }

            match Register::decode(&mut Reader::new(&response.payload)) {
                Ok(register) => return Ok(register),
                Err(error) => {
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                }
            }
        }

        Err(first_error
            .unwrap_or_else(|| Error::Register(format!("register '{name}' could not be read"))))
    }

    /// Writes a register object by name.
    ///
    /// This is [`Self::write_register_on`] without a core selector; the
    /// default core (PowerView's focus) is used.
    pub async fn write_register(&mut self, name: &str, value: &[u8]) -> Result<()> {
        self.write_register_on(name, None, value).await
    }

    /// Writes a register object by name on an optional target core.
    ///
    /// The width comes from the value length: 4 bytes = R32, 8 = R64,
    /// 16 = R128, 32 = R256, 64 = R512. The payload is the register parameter
    /// block (including the optional `CO` tag) followed by the raw value
    /// bytes.
    pub async fn write_register_on(
        &mut self,
        name: &str,
        core: Option<u16>,
        value: &[u8],
    ) -> Result<()> {
        let width = match value.len() {
            4 => RegisterWidth::R32,
            8 => RegisterWidth::R64,
            16 => RegisterWidth::R128,
            32 => RegisterWidth::R256,
            64 => RegisterWidth::R512,
            other => {
                return Err(Error::InvalidArgument(format!(
                    "register value must be 4, 8, 16, 32, or 64 bytes, got {other}"
                )));
            }
        };
        checked_register_name(name)?;

        let mut writer = Writer::new();
        Register::encode_read(name, width, core, &mut writer)?;
        writer.bytes(value);
        let payload = writer.into_inner();
        let length = object_length(&payload)?;

        let response = self
            .transact(
                COMMAND_DEVICE,
                OPTION_REGISTER_WRITE,
                payload,
                RequestFormat::CompactLen(length),
            )
            .await?;
        ensure_success(ApiFamily::Register, response)?;
        Ok(())
    }
}

/// The official `T32_MAX_REGNAME` limit for register names (t32.h: 15).
const T32_MAX_REGNAME: usize = 15;

/// Validates a register name against the official `T32_MAX_REGNAME` bound.
///
/// The official C API rejects longer names up front (`strlen > 15` →
/// `T32_COM_PARA_FAIL`); mirror that so the wire stays within the register
/// object's name buffer.
fn checked_register_name(name: &str) -> Result<()> {
    if name.len() > T32_MAX_REGNAME {
        return Err(Error::InvalidArgument(format!(
            "register name is too long ({} bytes; the official limit is {T32_MAX_REGNAME})",
            name.len()
        )));
    }
    Ok(())
}
