// Copyright 2022 Matrix Origin
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
// http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.
//
// Adapted from MatrixOne pkg/vectorize/format/format.go at
// f964de9bf3494da9afed7e001f0b44ba23b6f8eb. Rust's checked sizes replace
// unbounded Repeat allocations; malformed inputs never index empty strings.
//! MO's locale number formatting, independent of SQL binding and evaluation.
use crate::types::*;

fn separators(locale: &str) -> (&str, &str) {
    match locale {
        "ar_SA" | "sr_RS" => ("", "."),
        "be_BY" | "da_DK" | "de_BE" | "de_DE" | "de_LU" | "es_AR" | "es_BO" | "es_CL" | "es_CO"
        | "es_EC" | "es_ES" | "es_PY" | "es_UY" | "es_VE" | "fo_FO" | "hu_HU" | "id_ID"
        | "is_IS" | "lt_LT" | "mn_MN" | "nb_NO" | "no_NO" | "ru_UA" | "sq_AL" | "tr_TR"
        | "uk_UA" | "vi_VN" | "ro_RO" => (".", ","),
        "bg_BG" | "cs_CZ" | "es_CR" | "et_EE" | "fi_FI" | "lv_LV" | "mk_MK" | "ru_RU" | "sk_SK"
        | "sv_FI" | "sv_SE" => (" ", ","),
        "de_CH" => ("'", "."),
        "ca_ES" | "de_AT" | "el_GR" | "eu_ES" | "fr_BE" | "fr_CA" | "fr_CH" | "fr_FR" | "fr_LU"
        | "gl_ES" | "hr_HR" | "it_IT" | "nl_BE" | "nl_NL" | "pl_PL" | "pt_BR" | "pt_PT"
        | "sl_SI" => ("", ","),
        "it_CH" | "rm_CH" => ("'", ","),
        _ => (",", "."),
    }
}

fn assemble(
    sign: &str,
    integer: &str,
    fraction: &str,
    scale: usize,
    locale: &str,
) -> Result<String> {
    let (comma, point) = separators(locale);
    let extra = if comma.is_empty() {
        0
    } else {
        integer.len().saturating_sub(1) / 3
    };
    let size = sign
        .len()
        .saturating_add(integer.len())
        .saturating_add(extra)
        .saturating_add(scale)
        .saturating_add(usize::from(scale > 0));
    if size > MAX_RESULT {
        return Err(Error::resource("FORMAT result exceeds 4 MiB"));
    }
    let mut result = String::with_capacity(size);
    result.push_str(sign);
    for (i, digit) in integer.bytes().enumerate() {
        if i > 0 && (integer.len() - i).is_multiple_of(3) {
            result.push_str(comma);
        }
        result.push(char::from(digit));
    }
    if scale > 0 {
        result.push_str(point);
        result.push_str(&fraction[..fraction.len().min(scale)]);
        for _ in fraction.len()..scale {
            result.push('0');
        }
    }
    Ok(result)
}

pub(crate) fn format(number: &str, scale: &str, locale: &str) -> Result<String> {
    if number.is_empty() {
        return Ok(String::new());
    }
    if number
        .chars()
        .chain(scale.chars())
        .any(|c| !c.is_ascii() && c.is_numeric())
    {
        return Err(Error::unsupported(
            "non-ASCII FORMAT numerals are not implemented",
        ));
    }
    let digits = scale.bytes().take_while(u8::is_ascii_digit).count();
    let scale = if digits == 0 {
        0
    } else {
        scale[..digits]
            .parse::<usize>()
            .map_err(|_| Error::resource("FORMAT scale exceeds result budget"))?
    };
    if scale > MAX_RESULT {
        return Err(Error::resource("FORMAT result exceeds 4 MiB"));
    }
    let normalized;
    let mut number = if number.starts_with("-.") {
        normalized = number.replacen('-', "-0", 1);
        normalized.as_str()
    } else if number.starts_with('.') {
        normalized = format!("0{number}");
        normalized.as_str()
    } else {
        number
    };
    let mut sign = "";
    if let Some(rest) = number.strip_prefix('-') {
        sign = "-";
        number = rest;
    }
    if !number.as_bytes().first().is_some_and(u8::is_ascii_digit) {
        // The upstream invalid-prefix branch always uses '.' even for a
        // locale with decimal comma. Preserve it, without its '-' panic.
        return assemble("", "0", "", scale, "ar_SA");
    }
    let scientific;
    if number.contains(['e', 'E']) {
        let value = number
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
            .ok_or_else(|| bad("invalid FORMAT scientific number"))?;
        scientific = value.to_string();
        number = &scientific;
    }
    let end = number
        .bytes()
        .enumerate()
        .find(|(i, b)| {
            !b.is_ascii_digit()
                && !(*b == b'.' && (*i == 1 || number.as_bytes().get(1) != Some(&b'.')))
        })
        .map_or(number.len(), |(i, _)| i);
    let number = &number[..end];
    let mut parts = number.split('.');
    let integer = parts.next().unwrap();
    let mut fraction = parts.next().unwrap_or("");
    if parts.next().is_some() {
        fraction = "";
    }
    if scale > 0 && fraction.as_bytes().get(scale).is_some_and(|b| *b >= b'5') {
        let value = number
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
            .ok_or_else(|| bad("invalid FORMAT rounding input"))?;
        let rounded = format!("{value:.scale$}");
        let (integer, fraction) = rounded.split_once('.').unwrap();
        // Upstream resets its buffer here, including the leading minus.
        return assemble("", integer, fraction, scale, locale);
    }
    assemble(sign, integer, fraction, scale, locale)
}
