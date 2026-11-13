//! Bounded AES_ENCRYPT/AES_DECRYPT with per-session block mode selection.
// SQL/key folding/padding semantics adapted from MatrixOne
// f964de9bf3494da9afed7e001f0b44ba23b6f8eb, func_binary.go::generateAESKey/
// pkcs7Padding/pkcs7Unpadding/AESEncrypt/AESDecrypt.
// Copyright 2021 - 2022 Matrix Origin, Apache-2.0 (see LICENSE and NOTICE).
use crate::{context::EvalContext, string_functions, types::*};
use aes::cipher::{BlockDecryptMut, BlockEncryptMut, KeyInit, KeyIvInit};
use sqlparser::ast::Expr;
use std::sync::atomic::AtomicBool;

pub(crate) const DEFAULT_MODE: &str = "aes-128-ecb";

fn blocks(
    value: &mut [u8],
    cancel: &AtomicBool,
    mut apply: impl FnMut(&mut [u8; 16]),
) -> Result<()> {
    for group in value.chunks_mut(65536) {
        check_cancel(cancel)?;
        for block in group.chunks_exact_mut(16) {
            apply(block.try_into().expect("full AES block"));
        }
    }
    check_cancel(cancel)
}

pub(crate) fn evaluate<'a>(
    name: &str,
    values: &[&'a Expr],
    kinds: &[Kind],
    context: EvalContext<'_>,
    eval: impl Fn(&'a Expr) -> Result<Cell>,
) -> Result<Cell> {
    check_cancel(context.cancel)?;
    let mut args = Vec::with_capacity(values.len());
    for (expr, kind) in values.iter().zip(kinds) {
        let value = string_functions::expansion_value(expr, &eval)?;
        let value = string_functions::expansion_bytes(value, kind, context.time_zone)?;
        if value.as_ref().is_some_and(|value| value.len() > MAX_RESULT) {
            return Err(Error::resource("AES input, key or IV exceeds 4 MiB"));
        }
        args.push(value);
    }
    let Some(mut value) = args[0].take() else {
        return Ok(Cell::Null);
    };
    let Some(key) = args[1].take() else {
        return Ok(Cell::Null);
    };
    let mode = context.block_encryption_mode;
    let key_len = if mode.is_empty() || mode.eq_ignore_ascii_case(DEFAULT_MODE) {
        16
    } else if mode.eq_ignore_ascii_case("aes-256-cbc") {
        32
    } else {
        return Ok(Cell::Null);
    };
    let iv = if key_len == 32 {
        let Some(iv) = args
            .get(2)
            .and_then(Option::as_ref)
            .and_then(|v| v.get(..16))
        else {
            return Ok(Cell::Null);
        };
        Some(iv)
    } else {
        None
    };
    let mut folded = [0u8; 32];
    for (i, group) in key.chunks(65536).enumerate() {
        check_cancel(context.cancel)?;
        for (j, b) in group.iter().enumerate() {
            folded[(i * 65536 + j) % key_len] ^= b;
        }
    }
    let decrypt = name == "aes_decrypt";
    if decrypt {
        if value.is_empty() || !value.len().is_multiple_of(16) {
            return Ok(Cell::Null);
        }
    } else {
        let pad = 16 - value.len() % 16;
        if value.len() + pad > MAX_RESULT {
            return Err(Error::resource("AES output exceeds 4 MiB"));
        }
        value.resize(value.len() + pad, pad as u8);
    }
    match (decrypt, iv) {
        (false, None) => {
            let mut mode = ecb::Encryptor::<aes::Aes128>::new((&folded[..16]).into());
            blocks(&mut value, context.cancel, |b| {
                mode.encrypt_block_mut(b.into())
            })?;
        }
        (true, None) => {
            let mut mode = ecb::Decryptor::<aes::Aes128>::new((&folded[..16]).into());
            blocks(&mut value, context.cancel, |b| {
                mode.decrypt_block_mut(b.into())
            })?;
        }
        (false, Some(iv)) => {
            let mut mode = cbc::Encryptor::<aes::Aes256>::new((&folded).into(), iv.into());
            blocks(&mut value, context.cancel, |b| {
                mode.encrypt_block_mut(b.into())
            })?;
        }
        (true, Some(iv)) => {
            let mut mode = cbc::Decryptor::<aes::Aes256>::new((&folded).into(), iv.into());
            blocks(&mut value, context.cancel, |b| {
                mode.decrypt_block_mut(b.into())
            })?;
        }
    }
    if decrypt {
        // Fixed MO checks against the full message length, not the AES block size.
        let pad = *value.last().expect("nonempty ciphertext") as usize;
        if pad == 0
            || pad > value.len()
            || !value[value.len() - pad..]
                .iter()
                .all(|b| *b as usize == pad)
        {
            return Ok(Cell::Null);
        }
        value.truncate(value.len() - pad);
    }
    Ok(Cell::Binary(value))
}
