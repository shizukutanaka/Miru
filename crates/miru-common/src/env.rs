//! Environment-variable parsing shared by the Miru binaries.
//!
//! Boolean switches use one explicit syntax everywhere: empty, `0`, and
//! `false` are false; `1` and `true` are true. An unset variable uses the
//! caller-provided default. Case is ignored for ASCII letters in `true` and
//! `false`. Any other value is an error so a misspelled operator override
//! cannot silently change a safety-relevant switch.

use anyhow::Result;

/// Parse the value of a boolean environment variable.
///
/// `name` is included in the error message but otherwise does not affect
/// parsing. The accepted syntax is deliberately small: empty/`0`/`false` are
/// false, `1`/`true` are true, and every other string is rejected.
pub fn parse_boolean_env_value(name: &str, raw: &str) -> Result<bool> {
    if raw.is_empty() {
        return Ok(false);
    }
    if raw == "1" || raw.eq_ignore_ascii_case("true") {
        return Ok(true);
    }
    if raw == "0" || raw.eq_ignore_ascii_case("false") {
        return Ok(false);
    }
    Err(anyhow::anyhow!(
        "invalid boolean value for {name}={raw:?}; expected 1, true, 0, false, or empty"
    ))
}

/// Read a boolean environment variable, returning `default` only when it is
/// not present. Present malformed or non-Unicode values are explicit errors.
pub fn boolean_env_or_default(name: &str, default: bool) -> Result<bool> {
    match std::env::var(name) {
        Ok(raw) => parse_boolean_env_value(name, &raw),
        Err(std::env::VarError::NotPresent) => Ok(default),
        Err(std::env::VarError::NotUnicode(_)) => {
            Err(anyhow::anyhow!("invalid non-Unicode value for {name}"))
        }
    }
}
