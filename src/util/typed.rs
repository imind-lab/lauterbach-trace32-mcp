// SPDX-License-Identifier: Apache-2.0

//! Typed conversion between raw target bytes and JSON values.
//!
//! The memory tools exchange values with MCP clients as JSON, while the
//! target stores raw bytes. This module owns the width table, byte-order
//! handling, and range checks for every supported `dtype`.
//!
//! The helper contract is deliberately narrow: dtypes are `int8`/`uint8`,
//! `int16`/`uint16`, `int32`/`uint32`, `int64`/`uint64`, `float`, and
//! `double`; byte orders are exactly `little` and `big`. A short read yields
//! JSON `null` (TRACE32 returned fewer bytes than the type needs), extra
//! trailing bytes are ignored, and non-finite floats also become `null`
//! because JSON has no representation for NaN or infinities.

use serde_json::{Number, Value};

use crate::error::{Error, Result};

#[derive(Debug, Clone, Copy)]
enum Dtype {
    Int8,
    Uint8,
    Int16,
    Uint16,
    Int32,
    Uint32,
    Int64,
    Uint64,
    Float,
    Double,
}

impl Dtype {
    fn parse(name: &str) -> Result<Self> {
        match name {
            "int8" => Ok(Self::Int8),
            "uint8" => Ok(Self::Uint8),
            "int16" => Ok(Self::Int16),
            "uint16" => Ok(Self::Uint16),
            "int32" => Ok(Self::Int32),
            "uint32" => Ok(Self::Uint32),
            "int64" => Ok(Self::Int64),
            "uint64" => Ok(Self::Uint64),
            "float" => Ok(Self::Float),
            "double" => Ok(Self::Double),
            _ => Err(Error::InvalidArgument(format!(
                "unsupported data type '{name}'"
            ))),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Int8 => "int8",
            Self::Uint8 => "uint8",
            Self::Int16 => "int16",
            Self::Uint16 => "uint16",
            Self::Int32 => "int32",
            Self::Uint32 => "uint32",
            Self::Int64 => "int64",
            Self::Uint64 => "uint64",
            Self::Float => "float",
            Self::Double => "double",
        }
    }

    fn width(self) -> usize {
        match self {
            Self::Int8 | Self::Uint8 => 1,
            Self::Int16 | Self::Uint16 => 2,
            Self::Int32 | Self::Uint32 | Self::Float => 4,
            Self::Int64 | Self::Uint64 | Self::Double => 8,
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Order {
    Little,
    Big,
}

impl Order {
    fn parse(name: &str) -> Result<Self> {
        match name {
            "little" => Ok(Self::Little),
            "big" => Ok(Self::Big),
            _ => Err(Error::InvalidArgument(format!(
                "invalid byteorder '{name}' (expected 'little' or 'big')"
            ))),
        }
    }

    fn u16(self, data: &[u8]) -> u16 {
        let bytes = first_bytes::<2>(data);
        match self {
            Self::Little => u16::from_le_bytes(bytes),
            Self::Big => u16::from_be_bytes(bytes),
        }
    }

    fn u32(self, data: &[u8]) -> u32 {
        let bytes = first_bytes::<4>(data);
        match self {
            Self::Little => u32::from_le_bytes(bytes),
            Self::Big => u32::from_be_bytes(bytes),
        }
    }

    fn u64(self, data: &[u8]) -> u64 {
        let bytes = first_bytes::<8>(data);
        match self {
            Self::Little => u64::from_le_bytes(bytes),
            Self::Big => u64::from_be_bytes(bytes),
        }
    }

    fn put_u16(self, value: u16) -> [u8; 2] {
        match self {
            Self::Little => value.to_le_bytes(),
            Self::Big => value.to_be_bytes(),
        }
    }

    fn put_u32(self, value: u32) -> [u8; 4] {
        match self {
            Self::Little => value.to_le_bytes(),
            Self::Big => value.to_be_bytes(),
        }
    }

    fn put_u64(self, value: u64) -> [u8; 8] {
        match self {
            Self::Little => value.to_le_bytes(),
            Self::Big => value.to_be_bytes(),
        }
    }
}

/// Copy the first `N` bytes of `data` into a fixed-size buffer. Callers check
/// that at least `N` bytes are available; zero-filling is only a panic-free
/// safety net.
fn first_bytes<const N: usize>(data: &[u8]) -> [u8; N] {
    let mut buffer = [0u8; N];
    let length = N.min(data.len());
    buffer[..length].copy_from_slice(&data[..length]);
    buffer
}

/// Return the byte width of a `dtype`.
///
/// The same ten frozen names are accepted as by [`decode_typed`] and
/// [`encode_typed`]; an unknown name produces the frozen
/// `unsupported data type '<type>'` argument error.
pub fn dtype_width(dtype: &str) -> Result<usize> {
    Ok(Dtype::parse(dtype)?.width())
}

/// Decode raw bytes into a JSON value according to `dtype` and byte order.
///
/// If `data` is shorter than the type width, the read is treated as
/// incomplete and the result is `null`. Bytes beyond the type width are
/// ignored.
pub fn decode_typed(dtype: &str, data: &[u8], order: &str) -> Result<Value> {
    let dtype = Dtype::parse(dtype)?;
    let order = Order::parse(order)?;
    let width = dtype.width();
    if data.len() < width {
        return Ok(Value::Null);
    }

    Ok(match dtype {
        Dtype::Uint8 => Value::from(data[0]),
        Dtype::Int8 => Value::from(data[0] as i8),
        Dtype::Uint16 => Value::from(order.u16(data)),
        Dtype::Int16 => Value::from(order.u16(data) as i16),
        Dtype::Uint32 => Value::from(order.u32(data)),
        Dtype::Int32 => Value::from(order.u32(data) as i32),
        Dtype::Uint64 => Value::from(order.u64(data)),
        Dtype::Int64 => Value::from(order.u64(data) as i64),
        Dtype::Float => float_json(f64::from(f32::from_bits(order.u32(data)))),
        Dtype::Double => float_json(f64::from_bits(order.u64(data))),
    })
}

/// Encode a JSON value into raw bytes according to `dtype` and byte order.
///
/// Integer dtypes accept only JSON numbers; integral values written as floats
/// (`5.0`) are accepted, while fractional values, strings, booleans, and null
/// are rejected. Float dtypes accept only JSON numbers, and a non-finite
/// number (NaN or an infinity) is rejected instead of being written as IEEE
/// bit patterns. Every value is range-checked before conversion.
pub fn encode_typed(dtype: &str, value: &Value, order: &str) -> Result<Vec<u8>> {
    let dtype = Dtype::parse(dtype)?;
    let order = Order::parse(order)?;

    let bytes = match dtype {
        Dtype::Uint8 => {
            let number = integer(value, dtype, 0, i128::from(u8::MAX))?;
            vec![number as u8]
        }
        Dtype::Int8 => {
            let number = integer(value, dtype, i128::from(i8::MIN), i128::from(i8::MAX))?;
            vec![number as i8 as u8]
        }
        Dtype::Uint16 => {
            let number = integer(value, dtype, 0, i128::from(u16::MAX))?;
            order.put_u16(number as u16).to_vec()
        }
        Dtype::Int16 => {
            let number = integer(value, dtype, i128::from(i16::MIN), i128::from(i16::MAX))?;
            order.put_u16(number as i16 as u16).to_vec()
        }
        Dtype::Uint32 => {
            let number = integer(value, dtype, 0, i128::from(u32::MAX))?;
            order.put_u32(number as u32).to_vec()
        }
        Dtype::Int32 => {
            let number = integer(value, dtype, i128::from(i32::MIN), i128::from(i32::MAX))?;
            order.put_u32(number as i32 as u32).to_vec()
        }
        Dtype::Uint64 => {
            let number = integer(value, dtype, 0, i128::from(u64::MAX))?;
            order.put_u64(number as u64).to_vec()
        }
        Dtype::Int64 => {
            let number = integer(value, dtype, i128::from(i64::MIN), i128::from(i64::MAX))?;
            order.put_u64(number as i64 as u64).to_vec()
        }
        Dtype::Float => {
            let number = float_number(value)?;
            encode_f64(number, dtype, order)?
        }
        Dtype::Double => {
            let number = float_number(value)?;
            encode_f64(number, dtype, order)?
        }
    };

    Ok(bytes)
}

/// The shared float-encoding path used by [`encode_typed`] and the test-only
/// [`encode_f64_typed`]: reject a non-finite value, range-check the `float`
/// width, then write IEEE bits in the requested byte order.
fn encode_f64(value: f64, dtype: Dtype, order: Order) -> Result<Vec<u8>> {
    check_finite(value, dtype)?;
    match dtype {
        Dtype::Float => {
            check_f32_range(value)?;
            Ok(order.put_u32((value as f32).to_bits()).to_vec())
        }
        Dtype::Double => Ok(order.put_u64(value.to_bits()).to_vec()),
        _ => unreachable!("the float encoder is only called with the float dtypes"),
    }
}

/// Test-only entry point: run the exact float-encoding path of
/// [`encode_typed`] (`check_finite`, then the `float` range check, then the
/// bit conversion) on an `f64` supplied directly, without going through a
/// JSON `Value`.
///
/// This exists because serde_json without `arbitrary_precision` cannot build
/// a `Value::Number` carrying infinity or NaN: it rejects overflowing numbers
/// at parse and maps every non-finite `f64` to `Value::Null`, so no public
/// caller can currently hand a non-finite value to [`encode_typed`]. The
/// guard is still the defense against callers that construct values outside
/// the JSON text layer (a future `arbitrary_precision` build, or any
/// non-JSON-text producer), and this helper keeps that defense exercised by
/// a test that genuinely fails when the guard is removed.
#[cfg(test)]
fn encode_f64_typed(value: f64, dtype: &str, order: &str) -> Result<Vec<u8>> {
    encode_f64(value, Dtype::parse(dtype)?, Order::parse(order)?)
}

fn integer(value: &Value, dtype: Dtype, minimum: i128, maximum: i128) -> Result<i128> {
    let number = match value {
        Value::Number(number) => {
            if let Some(number) = number.as_i64() {
                i128::from(number)
            } else if let Some(number) = number.as_u64() {
                i128::from(number)
            } else if let Some(number) = number.as_f64() {
                if number.is_finite()
                    && number.fract() == 0.0
                    && number >= i128::MIN as f64
                    && number <= i128::MAX as f64
                {
                    number as i128
                } else {
                    return Err(not_an_integer(value));
                }
            } else {
                return Err(not_an_integer(value));
            }
        }
        _ => return Err(not_an_integer(value)),
    };

    if number < minimum || number > maximum {
        return Err(Error::InvalidArgument(format!(
            "value {number} out of range for '{}' ({minimum}..={maximum})",
            dtype.name()
        )));
    }
    Ok(number)
}

fn not_an_integer(value: &Value) -> Error {
    Error::InvalidArgument(format!("value {value} is not an integer"))
}

fn float_number(value: &Value) -> Result<f64> {
    match value {
        Value::Number(number) => number
            .as_f64()
            .ok_or_else(|| Error::InvalidArgument("expected a float".to_owned())),
        _ => Err(Error::InvalidArgument("expected a float".to_owned())),
    }
}

/// Reject a non-finite float before it is written to target memory.
///
/// JSON has no representation for NaN or the infinities, so a non-finite
/// `f64` can only reach this path through a caller that built the value
/// outside the JSON text layer. Encoding it would store IEEE bit patterns
/// (0x7f800000 / 0xff800000 for `float`, 0x7ff8000000000000 for `double`) that
/// no reader can interpret back, so it is an argument error instead.
fn check_finite(value: f64, dtype: Dtype) -> Result<()> {
    if value.is_finite() {
        return Ok(());
    }
    Err(Error::InvalidArgument(format!(
        "value {value} is not a finite number and cannot be encoded as '{}'",
        dtype.name()
    )))
}

fn check_f32_range(value: f64) -> Result<()> {
    if value.is_finite() && (value > f64::from(f32::MAX) || value < f64::from(f32::MIN)) {
        return Err(Error::InvalidArgument(
            "value out of range for 'float' (±3.4028235e38)".to_owned(),
        ));
    }
    Ok(())
}

fn float_json(value: f64) -> Value {
    Number::from_f64(value).map_or(Value::Null, Value::Number)
}

#[cfg(test)]
mod tests {
    use super::{Dtype, Error, Order, encode_f64, encode_f64_typed};

    /// The guard under test: the shared float-encoding path must reject every
    /// non-finite `f64` before any bit conversion. Removing the `check_finite`
    /// guard makes these tests fail (the value would be written as IEEE bit
    /// patterns `0x7f800000` / `0xff800000` / `0x7ff8000000000000`). They are
    /// the only tests that can fail that way, because serde_json without
    /// `arbitrary_precision` cannot build a `Value::Number` carrying NaN or
    /// an infinity, so the public `encode_typed` path is unreachable with a
    /// non-finite value in this dependency configuration.
    #[test]
    fn encode_f64_typed_rejects_non_finite_values() {
        for (dtype, name) in [(Dtype::Float, "float"), (Dtype::Double, "double")] {
            for order in [Order::Little, Order::Big] {
                for value in [f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
                    let result = encode_f64(value, dtype, order);
                    match result {
                        Err(Error::InvalidArgument(message)) => {
                            assert_eq!(
                                message,
                                format!(
                                    "value {value} is not a finite number and cannot be encoded as '{name}'"
                                )
                            );
                        }
                        Ok(bytes) => {
                            panic!(
                                "encoded non-finite {value} as {bytes:x?} ({dtype:?}, {order:?})"
                            )
                        }
                        Err(other) => panic!("expected InvalidArgument, got {other:?}"),
                    }
                }
            }
        }
    }

    /// The `#[cfg(test)]` helper must run the same path as `encode_typed`:
    /// both float dtypes in both byte orders reject every non-finite `f64`
    /// with the frozen message, and finite values still encode unchanged
    /// (including the frozen finite-`float` range message).
    #[test]
    fn encode_f64_typed_helper_matches_the_public_path() {
        for dtype in ["float", "double"] {
            for order in ["little", "big"] {
                for value in [f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
                    let result = encode_f64_typed(value, dtype, order);
                    match result {
                        Err(Error::InvalidArgument(message)) => {
                            assert!(message.contains("not a finite number"), "message={message}")
                        }
                        Ok(bytes) => {
                            panic!("encoded non-finite {value} as {bytes:x?} ({dtype}, {order})")
                        }
                        Err(other) => panic!("expected InvalidArgument, got {other:?}"),
                    }
                }
            }
        }

        assert_eq!(
            encode_f64_typed(1.5, "float", "little").unwrap(),
            1.5f32.to_le_bytes().to_vec()
        );
        assert_eq!(
            encode_f64_typed(-2.25, "double", "big").unwrap(),
            (-2.25f64).to_be_bytes().to_vec()
        );
        let message = match encode_f64_typed(1e40, "float", "little") {
            Err(Error::InvalidArgument(message)) => message,
            other => panic!("expected InvalidArgument, got {other:?}"),
        };
        assert_eq!(message, "value out of range for 'float' (±3.4028235e38)");
    }
}
